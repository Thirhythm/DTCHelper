//! 下载客户端：跟随系统代理、支持断点续传、取消与进度、`.part` 落盘后原子改名。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

const USER_AGENT: &str = "DTCHelper/0.1 (Windows)";

pub type ProgressHandler = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;
pub type CancelFlag = Arc<dyn Fn() -> bool + Send + Sync>;
/// 重试回调：参数为已重试次数与失败原因，用于任务日志提示。
pub type RetryHandler = Arc<dyn Fn(u32, &str) + Send + Sync>;

/// 通用 HTTP 请求结果：状态码与响应体。
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// 单次下载遇到网络中断时的最大重试次数。
const MAX_RETRIES: u32 = 3;
/// 重试基础退避时间，按次数指数增长。
const RETRY_BASE_DELAY_MS: u64 = 600;

/// 下载重试策略：最大重试次数与首次退避（毫秒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base_delay_ms: u64,
}

impl RetryPolicy {
    pub fn clamped(self) -> Self {
        Self {
            max_retries: self.max_retries.min(10),
            base_delay_ms: self.base_delay_ms.clamp(100, 10_000),
        }
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: MAX_RETRIES,
            base_delay_ms: RETRY_BASE_DELAY_MS,
        }
    }
}

#[derive(Debug)]
pub enum DownloadError {
    Canceled,
    Http(String),
    Network(String),
    Certificate(String),
    Io(String),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => formatter.write_str("下载已取消"),
            Self::Http(message) | Self::Network(message) | Self::Certificate(message) => {
                formatter.write_str(message)
            }
            Self::Io(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<std::io::Error> for DownloadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// Windows 系统代理（Internet 选项）设置。
#[derive(Debug, Clone, Default)]
pub struct SystemProxy {
    pub enabled: bool,
    /// 按协议区分的代理地址（如 http / https），值为 host:port。
    pub servers: Vec<(String, String)>,
    /// 代理例外列表，支持 `<local>`、`*` 通配。
    pub bypass: Vec<String>,
}

impl SystemProxy {
    /// 读取当前用户的系统代理配置；读取失败按直连处理。
    pub fn load() -> Self {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;

        const SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let Ok(key) = hkcu.open_subkey(SETTINGS) else {
            return Self::default();
        };
        let enabled: u32 = key.get_value("ProxyEnable").unwrap_or(0);
        if enabled == 0 {
            return Self::default();
        }
        let raw: String = key.get_value("ProxyServer").unwrap_or_default();
        if raw.trim().is_empty() {
            return Self::default();
        }
        let override_value: String = key.get_value("ProxyOverride").unwrap_or_default();

        Self {
            enabled: true,
            servers: parse_servers(&raw),
            bypass: override_value
                .split(';')
                .map(|item| item.trim().to_string())
                .filter(|item| !item.is_empty())
                .collect(),
        }
    }

    /// 用于错误提示的代理地址。
    pub fn label(&self) -> String {
        self.servers
            .iter()
            .map(|(scheme, server)| format!("{scheme}={server}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// 返回该主机应使用的代理地址；无需代理时返回 None。
    pub fn proxy_for(&self, host: &str) -> Option<String> {
        if !self.enabled || self.is_bypassed(host) {
            return None;
        }
        let find = |scheme: &str| {
            self.servers
                .iter()
                .find(|(item, _)| item == scheme)
                .map(|(_, server)| server.clone())
        };
        find("https")
            .or_else(|| find("http"))
            .or_else(|| self.servers.first().map(|(_, server)| server.clone()))
    }

    fn is_bypassed(&self, host: &str) -> bool {
        if host.is_empty() {
            return true;
        }
        let lower = host.to_lowercase();
        // 本机地址永远直连：代理无法转发回环请求，系统代理也不应拦截本地接口。
        if lower == "localhost" || lower == "::1" || lower == "[::1]" || lower.starts_with("127.") {
            return true;
        }
        for entry in &self.bypass {
            let pattern = entry.to_lowercase();
            if pattern == "<local>" {
                if !lower.contains('.') {
                    return true;
                }
                continue;
            }
            if pattern == "*" {
                return true;
            }
            if wildcard_match(&pattern, &lower) {
                return true;
            }
        }
        false
    }
}

fn parse_servers(raw: &str) -> Vec<(String, String)> {
    let mut servers = Vec::new();
    for part in raw.split(';') {
        let item = part.trim();
        if item.is_empty() {
            continue;
        }
        match item.split_once('=') {
            Some((scheme, server)) => {
                servers.push((scheme.trim().to_lowercase(), server.trim().to_string()))
            }
            None => servers.push(("http".to_string(), item.to_string())),
        }
    }
    servers
}

fn wildcard_match(pattern: &str, host: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let host: Vec<char> = host.chars().collect();
    let (mut pattern_index, mut host_index) = (0, 0);
    let (mut star, mut mark) = (None, 0);

    while host_index < host.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == host[host_index])
        {
            pattern_index += 1;
            host_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star = Some(pattern_index);
            pattern_index += 1;
            mark = host_index;
        } else if let Some(star_index) = star {
            pattern_index = star_index + 1;
            mark += 1;
            host_index = mark;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

/// 基于 reqwest 的下载器，按主机选择是否走系统代理。
pub struct DownloadClient {
    direct: reqwest::Client,
    proxied: Option<reqwest::Client>,
    proxy: SystemProxy,
    retry_policy: std::sync::Mutex<RetryPolicy>,
}

impl DownloadClient {
    pub fn new() -> Result<Self, DownloadError> {
        let proxy = SystemProxy::load();
        let direct = build_client(None)?;
        let proxied = if proxy.enabled {
            proxy
                .proxy_for("example.com")
                .and_then(|server| build_client(Some(&server)).ok())
        } else {
            None
        };
        Ok(Self {
            direct,
            proxied,
            proxy,
            retry_policy: std::sync::Mutex::new(RetryPolicy::default()),
        })
    }

    /// 更新此客户端默认的重试策略（供安装、流程、附加组件等下载共用）。
    pub fn set_retry_policy(&self, policy: RetryPolicy) {
        let mut slot = self
            .retry_policy
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *slot = policy.clamped();
    }

    pub fn retry_policy(&self) -> RetryPolicy {
        self.retry_policy
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clamped()
    }

    pub fn system_proxy(&self) -> &SystemProxy {
        &self.proxy
    }

    fn client_for(&self, url: &str) -> &reqwest::Client {
        if let Some(client) = &self.proxied {
            let host = reqwest::Url::parse(url)
                .ok()
                .and_then(|parsed| parsed.host_str().map(str::to_string))
                .unwrap_or_default();
            if self.proxy.proxy_for(&host).is_some() {
                return client;
            }
        }
        &self.direct
    }

    /// 获取文本内容（跟随重定向、去除 BOM）。
    pub async fn get_string(&self, url: &str, timeout: Duration) -> Result<String, DownloadError> {
        let response = self.send(url, timeout, false, None).await?;
        let status = response.status().as_u16();
        if status >= 400 {
            return Err(DownloadError::Http(format!("HTTP {status}")));
        }
        let bytes = tokio::time::timeout(Duration::from_secs(480), response.bytes())
            .await
            .map_err(|_| DownloadError::Network("读取响应超时".to_string()))?
            .map_err(|error| self.map_request_error(error, url))?;
        Ok(strip_bom(&String::from_utf8_lossy(&bytes)))
    }

    /// 获取二进制内容（跟随重定向），用于品牌图标等小文件。
    pub async fn get_bytes(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, DownloadError> {
        let response = self.send(url, timeout, false, None).await?;
        let status = response.status().as_u16();
        if status >= 400 {
            return Err(DownloadError::Http(format!("HTTP {status}")));
        }
        let bytes = tokio::time::timeout(Duration::from_secs(30), response.bytes())
            .await
            .map_err(|_| DownloadError::Network("读取响应超时".to_string()))?
            .map_err(|error| self.map_request_error(error, url))?;
        Ok(bytes.to_vec())
    }

    /// 判断远程文件是否存在（HEAD 请求，跟随重定向）。
    pub async fn exists(&self, url: &str, timeout: Duration) -> bool {
        self.probe(url, timeout)
            .await
            .map(|status| (200..400).contains(&status))
            .unwrap_or(false)
    }

    /// HEAD 请求并返回状态码（跟随重定向），用于地址可达性校验；
    /// 服务器不支持 HEAD（405 / 501）时退回 GET。
    pub async fn probe(&self, url: &str, timeout: Duration) -> Result<u16, DownloadError> {
        let response = self.send(url, timeout, true, None).await?;
        let status = response.status().as_u16();
        if matches!(status, 405 | 501) {
            let response = self.send(url, timeout, false, None).await?;
            return Ok(response.status().as_u16());
        }
        Ok(status)
    }

    /// 发送任意方法的 HTTP 请求，返回状态码与响应体。
    ///
    /// 用于流程中的 `http` 步骤：跟随重定向、按主机复用系统代理；
    /// 4xx / 5xx 不视为错误，由调用方按期望状态码判断。
    pub async fn request(
        &self,
        url: &str,
        method: &str,
        headers: &[(String, String)],
        body: Option<&str>,
        timeout: Duration,
    ) -> Result<HttpResponse, DownloadError> {
        let method = reqwest::Method::from_bytes(method.to_uppercase().as_bytes())
            .map_err(|_| DownloadError::Http(format!("不支持的 HTTP 方法：{method}")))?;
        let mut request = self.client_for(url).request(method, url).timeout(timeout);
        for (name, value) in headers {
            let header_name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| DownloadError::Http(format!("无效的请求头名称：{name}")))?;
            let header_value = reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| DownloadError::Http(format!("无效的请求头内容：{name}")))?;
            request = request.header(header_name, header_value);
        }
        if let Some(body) = body {
            request = request.body(body.to_string());
        }

        let response = request
            .send()
            .await
            .map_err(|error| self.map_request_error(error, url))?;
        let status = response.status().as_u16();
        let bytes = tokio::time::timeout(timeout.max(Duration::from_secs(30)), response.bytes())
            .await
            .map_err(|_| DownloadError::Network("读取响应超时".to_string()))?
            .map_err(|error| self.map_request_error(error, url))?;
        Ok(HttpResponse {
            status,
            body: bytes.to_vec(),
        })
    }

    /// 下载文件到 `destination`，先写入 `.part` 再重命名。
    ///
    /// 已存在同源 `.part` 时通过 `Range` 续传；取消或网络中断会保留 `.part`，
    /// 下次下载同一地址时从断点继续。网络中断会自动按指数退避重试。
    pub async fn download(
        &self,
        url: &str,
        destination: &Path,
        on_progress: Option<ProgressHandler>,
        is_canceled: Option<CancelFlag>,
        timeout: Duration,
    ) -> Result<PathBuf, DownloadError> {
        self.download_with_retry(url, destination, on_progress, is_canceled, timeout, None)
            .await
    }

    /// 与 [`Self::download`] 相同，但可通过 `on_retry` 记录每次重试。
    pub async fn download_with_retry(
        &self,
        url: &str,
        destination: &Path,
        on_progress: Option<ProgressHandler>,
        is_canceled: Option<CancelFlag>,
        timeout: Duration,
        on_retry: Option<RetryHandler>,
    ) -> Result<PathBuf, DownloadError> {
        self.download_with_policy(
            url,
            destination,
            on_progress,
            is_canceled,
            timeout,
            on_retry,
            self.retry_policy(),
        )
        .await
    }

    /// 按设置中的重试次数与基础退避执行下载（可带 `on_retry` 回调）。
    #[allow(clippy::too_many_arguments)]
    pub async fn download_with_policy(
        &self,
        url: &str,
        destination: &Path,
        on_progress: Option<ProgressHandler>,
        is_canceled: Option<CancelFlag>,
        timeout: Duration,
        on_retry: Option<RetryHandler>,
        policy: RetryPolicy,
    ) -> Result<PathBuf, DownloadError> {
        let policy = policy.clamped();
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let part = PathBuf::from(format!("{}.part", destination.display()));
        let marker = PathBuf::from(format!("{}.part.url", destination.display()));

        let mut received = resume_offset(&part, &marker, url).await;
        let mut retries: u32 = 0;

        loop {
            let response = self
                .send(url, timeout, false, (received > 0).then_some(received))
                .await;
            let mut response = match response {
                Ok(response) => response,
                Err(error) => {
                    if !is_retryable(&error)
                        || !schedule_retry(&mut retries, policy, &error, &on_retry, &is_canceled)
                            .await?
                    {
                        return Err(error);
                    }
                    continue;
                }
            };

            let status = response.status().as_u16();
            if status == 416 && received > 0 {
                // `.part` 比服务器文件还长（换过版本或文件已变更），丢弃后从头下载。
                let _ = tokio::fs::remove_file(&part).await;
                let _ = tokio::fs::remove_file(&marker).await;
                received = 0;
                continue;
            }
            if status >= 400 {
                let _ = tokio::fs::remove_file(&part).await;
                let _ = tokio::fs::remove_file(&marker).await;
                return Err(DownloadError::Http(format!("下载失败 HTTP {status}")));
            }

            let resuming = status == 206 && received > 0;
            if !resuming {
                received = 0;
            }
            let total = if resuming {
                content_range_total(&response)
            } else {
                response.content_length().filter(|value| *value > 0)
            };
            let mut file = if received > 0 {
                tokio::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&part)
                    .await?
            } else {
                tokio::fs::File::create(&part).await?
            };
            let _ = tokio::fs::write(&marker, url).await;

            if received > 0 {
                if let Some(handler) = &on_progress {
                    handler(received, total);
                }
            }

            let mut failure: Option<DownloadError> = None;
            loop {
                let chunk = match tokio::time::timeout(timeout, response.chunk()).await {
                    Ok(Ok(Some(chunk))) => chunk,
                    Ok(Ok(None)) => {
                        // 服务器提前关闭连接时按网络错误重试，避免留下截断文件。
                        if let Some(expected) = total.filter(|expected| received < *expected) {
                            failure = Some(DownloadError::Network(format!(
                                "下载提前结束（已接收 {received} / {expected} 字节）"
                            )));
                        }
                        break;
                    }
                    Ok(Err(error)) => {
                        failure = Some(self.map_request_error(error, url));
                        break;
                    }
                    Err(_) => {
                        failure = Some(DownloadError::Network("下载超时".to_string()));
                        break;
                    }
                };
                if is_canceled.as_ref().map(|flag| flag()).unwrap_or(false) {
                    return Err(DownloadError::Canceled);
                }
                if let Err(error) = file.write_all(&chunk).await {
                    let _ = tokio::fs::remove_file(&part).await;
                    let _ = tokio::fs::remove_file(&marker).await;
                    return Err(DownloadError::Io(error.to_string()));
                }
                received += chunk.len() as u64;
                if let Some(handler) = &on_progress {
                    handler(received, total);
                }
            }

            file.flush().await?;
            drop(file);

            match failure {
                None => {
                    if destination.exists() {
                        tokio::fs::remove_file(destination).await?;
                    }
                    tokio::fs::rename(&part, destination).await?;
                    let _ = tokio::fs::remove_file(&marker).await;
                    return Ok(destination.to_path_buf());
                }
                Some(error) => {
                    // 保留 `.part`，重试时从断点继续。
                    if is_canceled.as_ref().map(|flag| flag()).unwrap_or(false) {
                        return Err(DownloadError::Canceled);
                    }
                    if !is_retryable(&error)
                        || !schedule_retry(&mut retries, policy, &error, &on_retry, &is_canceled)
                            .await?
                    {
                        return Err(error);
                    }
                }
            }
        }
    }

    async fn send(
        &self,
        url: &str,
        timeout: Duration,
        head: bool,
        range_from: Option<u64>,
    ) -> Result<reqwest::Response, DownloadError> {
        let mut certificate_error = None;
        for attempt in 0..2 {
            let client = self.client_for(url);
            let mut request = if head {
                client.head(url)
            } else {
                client.get(url)
            };
            if let Some(offset) = range_from {
                request = request.header(reqwest::header::RANGE, format!("bytes={offset}-"));
            }
            match request.timeout(timeout).send().await {
                Ok(response) => return Ok(response),
                Err(error) => {
                    if is_certificate_error(&error) {
                        if attempt == 0 {
                            certificate_error = Some(error.to_string());
                            tokio::time::sleep(Duration::from_millis(400)).await;
                            continue;
                        }
                        let host = reqwest::Url::parse(url)
                            .ok()
                            .and_then(|parsed| parsed.host_str().map(str::to_string))
                            .unwrap_or_default();
                        let detail =
                            certificate_error.unwrap_or_else(|| "无法验证证书链".to_string());
                        return Err(DownloadError::Certificate(format!(
                            "与 {host} 建立 HTTPS 连接时证书校验失败（{detail}）。\
                             常见原因是代理、VPN 或安全软件扫描 HTTPS，请关闭后重试；\
                             也请确认系统时间准确"
                        )));
                    }
                    return Err(self.map_request_error(error, url));
                }
            }
        }
        Err(DownloadError::Network("下载请求失败".to_string()))
    }

    fn map_request_error(&self, error: reqwest::Error, url: &str) -> DownloadError {
        if is_certificate_error(&error) {
            return DownloadError::Certificate(format!("证书校验失败：{error}"));
        }
        if error.is_connect() && self.proxy.enabled {
            let host = reqwest::Url::parse(url)
                .ok()
                .and_then(|parsed| parsed.host_str().map(str::to_string))
                .unwrap_or_default();
            return DownloadError::Network(format!(
                "无法通过系统代理 {} 访问 {host}：{error}。请确认代理正在运行，或关闭系统代理后重试",
                self.proxy.label()
            ));
        }
        DownloadError::Network(error.to_string())
    }
}

/// 网络类错误可重试；证书、HTTP 状态与磁盘错误直接失败。
fn is_retryable(error: &DownloadError) -> bool {
    matches!(error, DownloadError::Network(_))
}

/// 第 `retry` 次重试的退避时长：基础退避 × 1、2、4、8，最长 8 倍基础值。
fn retry_delay(retry: u32, base_delay_ms: u64) -> Duration {
    let factor = 2_u64.saturating_pow(retry.saturating_sub(1).min(3));
    Duration::from_millis(base_delay_ms.saturating_mul(factor))
}

/// 记录一次重试并等待退避；达到上限时返回 false，由调用方返回原错误。
async fn schedule_retry(
    retries: &mut u32,
    policy: RetryPolicy,
    error: &DownloadError,
    on_retry: &Option<RetryHandler>,
    is_canceled: &Option<CancelFlag>,
) -> Result<bool, DownloadError> {
    if *retries >= policy.max_retries {
        return Ok(false);
    }
    *retries += 1;
    if let Some(handler) = on_retry {
        handler(*retries, &error.to_string());
    }
    wait_before_retry(retry_delay(*retries, policy.base_delay_ms), is_canceled).await?;
    Ok(true)
}

/// 分片等待退避时长，期间保持对取消操作的响应。
async fn wait_before_retry(
    delay: Duration,
    is_canceled: &Option<CancelFlag>,
) -> Result<(), DownloadError> {
    const STEP: Duration = Duration::from_millis(100);
    let mut waited = Duration::ZERO;
    while waited < delay {
        if is_canceled.as_ref().map(|flag| flag()).unwrap_or(false) {
            return Err(DownloadError::Canceled);
        }
        tokio::time::sleep(STEP).await;
        waited += STEP;
    }
    Ok(())
}

fn build_client(proxy_server: Option<&str>) -> Result<reqwest::Client, DownloadError> {
    let mut builder = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(30))
        .pool_idle_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(10));
    if let Some(server) = proxy_server {
        let proxy = reqwest::Proxy::all(format!("http://{server}"))
            .map_err(|error| DownloadError::Network(format!("系统代理配置无效：{error}")))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|error| DownloadError::Network(format!("初始化下载客户端失败：{error}")))
}

fn is_certificate_error(error: &reqwest::Error) -> bool {
    let message = error.to_string().to_lowercase();
    message.contains("certificate")
        || message.contains("tls")
        || message.contains("ssl")
        || message.contains("handshake")
}

fn strip_bom(value: &str) -> String {
    value.strip_prefix('\u{feff}').unwrap_or(value).to_string()
}

/// 已有 `.part` 且记录了同一下载地址时，返回已下载字节数；否则清理残留。
async fn resume_offset(part: &Path, marker: &Path, url: &str) -> u64 {
    if !part.exists() {
        let _ = tokio::fs::remove_file(marker).await;
        return 0;
    }
    let same_source = tokio::fs::read_to_string(marker)
        .await
        .map(|value| value.trim() == url)
        .unwrap_or(false);
    if same_source {
        return tokio::fs::metadata(part)
            .await
            .map(|metadata| metadata.len())
            .unwrap_or(0);
    }
    let _ = tokio::fs::remove_file(part).await;
    let _ = tokio::fs::remove_file(marker).await;
    0
}

/// 解析 `Content-Range: bytes 0-99/1234` 中的总长度。
fn content_range_total(response: &reqwest::Response) -> Option<u64> {
    let value = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)?
        .to_str()
        .ok()?;
    value.rsplit('/').next()?.trim().parse().ok()
}

/// 依据文件名推断本地缓存路径。
pub fn default_destination(url: &str, directory: &Path) -> PathBuf {
    let name = reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            parsed
                .path_segments()
                .and_then(|segments| segments.rev().find(|item| !item.is_empty()))
                .map(str::to_string)
        })
        .filter(|item| !item.is_empty())
        .unwrap_or_else(|| "download.bin".to_string());
    directory.join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_grows_and_caps() {
        assert_eq!(retry_delay(1, 600), Duration::from_millis(600));
        assert_eq!(retry_delay(2, 600), Duration::from_millis(1200));
        assert_eq!(retry_delay(3, 600), Duration::from_millis(2400));
        assert_eq!(retry_delay(9, 600), Duration::from_millis(4800));
        assert_eq!(retry_delay(1, 1000), Duration::from_millis(1000));
        assert_eq!(RetryPolicy::default().max_retries, MAX_RETRIES);
        assert_eq!(
            RetryPolicy {
                max_retries: 99,
                base_delay_ms: 1
            }
            .clamped(),
            RetryPolicy {
                max_retries: 10,
                base_delay_ms: 100
            }
        );

        assert!(is_retryable(&DownloadError::Network("连接被重置".into())));
        // HTTP 状态码、证书与磁盘错误不重试。
        assert!(!is_retryable(&DownloadError::Http("HTTP 404".into())));
        assert!(!is_retryable(&DownloadError::Certificate("tls".into())));
        assert!(!is_retryable(&DownloadError::Io("磁盘已满".into())));
    }

    #[test]
    fn bypasses_loopback_even_with_proxy() {
        let proxy = SystemProxy {
            enabled: true,
            servers: vec![("http".to_string(), "127.0.0.1:7890".to_string())],
            bypass: Vec::new(),
        };
        assert_eq!(proxy.proxy_for("127.0.0.1"), None);
        assert_eq!(proxy.proxy_for("localhost"), None);
        assert_eq!(proxy.proxy_for("[::1]"), None);
        assert_eq!(
            proxy.proxy_for("example.com"),
            Some("127.0.0.1:7890".to_string())
        );
    }

    #[tokio::test]
    async fn resumes_only_same_source() {
        let directory = std::env::temp_dir().join(format!("dtc-resume-{}", std::process::id()));
        tokio::fs::create_dir_all(&directory)
            .await
            .expect("创建目录失败");
        let part = directory.join("demo.zip.part");
        let marker = directory.join("demo.zip.part.url");

        tokio::fs::write(&part, vec![0_u8; 5])
            .await
            .expect("写入临时文件失败");
        tokio::fs::write(&marker, "https://a.example/demo.zip")
            .await
            .expect("写入来源标记失败");
        assert_eq!(
            resume_offset(&part, &marker, "https://a.example/demo.zip").await,
            5
        );
        // 地址变化时丢弃旧断点，避免把不同文件拼接到一起。
        assert_eq!(
            resume_offset(&part, &marker, "https://b.example/demo.zip").await,
            0
        );
        assert!(!part.exists());
        assert!(!marker.exists());

        let _ = tokio::fs::remove_dir_all(&directory).await;
    }
}
