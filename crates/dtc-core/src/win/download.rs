//! 下载客户端：跟随系统代理、支持断点续传、取消与进度、`.part` 落盘后原子改名。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;

const USER_AGENT: &str = "DTCHelper/0.1 (Windows)";

pub type ProgressHandler = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;
pub type CancelFlag = Arc<dyn Fn() -> bool + Send + Sync>;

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
        })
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

    /// HEAD 请求并返回状态码（跟随重定向），用于地址可达性校验。
    pub async fn probe(&self, url: &str, timeout: Duration) -> Result<u16, DownloadError> {
        let response = self.send(url, timeout, true, None).await?;
        Ok(response.status().as_u16())
    }

    /// 下载文件到 `destination`，先写入 `.part` 再重命名。
    ///
    /// 已存在同源 `.part` 时通过 `Range` 续传；取消或网络中断会保留 `.part`，
    /// 下次下载同一地址时从断点继续。
    pub async fn download(
        &self,
        url: &str,
        destination: &Path,
        on_progress: Option<ProgressHandler>,
        is_canceled: Option<CancelFlag>,
        timeout: Duration,
    ) -> Result<PathBuf, DownloadError> {
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let part = PathBuf::from(format!("{}.part", destination.display()));
        let marker = PathBuf::from(format!("{}.part.url", destination.display()));

        let mut start = resume_offset(&part, &marker, url).await;
        let mut response = self
            .send(url, timeout, false, (start > 0).then_some(start))
            .await?;
        if response.status().as_u16() == 416 && start > 0 {
            // `.part` 比服务器文件还长（换过版本或文件已变更），丢弃后从头下载。
            let _ = tokio::fs::remove_file(&part).await;
            let _ = tokio::fs::remove_file(&marker).await;
            start = 0;
            response = self.send(url, timeout, false, None).await?;
        }
        let status = response.status().as_u16();
        if status >= 400 {
            let _ = tokio::fs::remove_file(&part).await;
            let _ = tokio::fs::remove_file(&marker).await;
            return Err(DownloadError::Http(format!("下载失败 HTTP {status}")));
        }

        let resuming = status == 206 && start > 0;
        if !resuming {
            start = 0;
        }
        let total = if resuming {
            content_range_total(&response)
        } else {
            response.content_length().filter(|value| *value > 0)
        };
        let mut file = if resuming {
            tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&part)
                .await?
        } else {
            tokio::fs::File::create(&part).await?
        };
        let _ = tokio::fs::write(&marker, url).await;

        let mut received: u64 = start;
        if start > 0 {
            if let Some(handler) = &on_progress {
                handler(received, total);
            }
        }

        loop {
            let chunk = match tokio::time::timeout(timeout, response.chunk()).await {
                Ok(Ok(Some(chunk))) => chunk,
                Ok(Ok(None)) => break,
                Ok(Err(error)) => {
                    // 保留 `.part`，下次从断点续传。
                    return Err(self.map_request_error(error, url));
                }
                Err(_) => {
                    return Err(DownloadError::Network("下载超时".to_string()));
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

        if destination.exists() {
            tokio::fs::remove_file(destination).await?;
        }
        tokio::fs::rename(&part, destination).await?;
        let _ = tokio::fs::remove_file(&marker).await;
        Ok(destination.to_path_buf())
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
