//! 子进程执行封装：超时终止进程树、输出解码、隐藏控制台窗口。

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;

/// 隐藏控制台窗口，避免 PowerShell、taskkill 等闪窗。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ProcessOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ProcessOutput {
    pub fn ok(&self) -> bool {
        self.exit_code == 0
    }

    pub fn combined(&self) -> String {
        [self.stdout.as_str(), self.stderr.as_str()]
            .into_iter()
            .filter(|item| !item.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string()
    }
}

/// 逐行输出回调：(行内容, 是否来自 stderr)。
pub type LineHandler = Arc<dyn Fn(&str, bool) + Send + Sync>;
pub type CancelFlag = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct ProcessRequest {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// 追加到父进程环境变量之上的键值。
    pub extra_env: Vec<(String, String)>,
    pub timeout: Duration,
    pub on_line: Option<LineHandler>,
    pub is_canceled: Option<CancelFlag>,
    /// 通过 `cmd /C` 执行，用于 .cmd/.bat 包装脚本。
    pub run_in_shell: bool,
}

impl ProcessRequest {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            extra_env: Vec::new(),
            timeout: Duration::from_secs(30),
            on_line: None,
            is_canceled: None,
            run_in_shell: false,
        }
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }
}

/// 执行子进程；启动失败不返回 Err，而是给出退出码 -1 与错误信息。
pub async fn run(request: ProcessRequest) -> ProcessOutput {
    let mut command = if request.run_in_shell {
        let mut command = Command::new("cmd.exe");
        command.arg("/C").arg(&request.program).args(&request.args);
        command
    } else {
        let mut command = Command::new(&request.program);
        command.args(&request.args);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    if let Some(cwd) = &request.cwd {
        command.current_dir(cwd);
    }
    for (key, value) in &request.extra_env {
        command.env(key, value);
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return ProcessOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: format!("启动进程失败：{error}"),
            };
        }
    };
    let pid = child.id();

    let stdout_sink = Arc::new(Mutex::new(String::new()));
    let stderr_sink = Arc::new(Mutex::new(String::new()));

    let mut stdout_task = None;
    if let Some(reader) = child.stdout.take() {
        stdout_task = Some(tokio::spawn(pump(
            reader,
            stdout_sink.clone(),
            request.on_line.clone(),
            false,
        )));
    }
    let mut stderr_task = None;
    if let Some(reader) = child.stderr.take() {
        stderr_task = Some(tokio::spawn(pump(
            reader,
            stderr_sink.clone(),
            request.on_line.clone(),
            true,
        )));
    }

    let started = Instant::now();
    let mut timed_out = false;
    let mut exit_status = None;

    {
        let waiter = child.wait();
        tokio::pin!(waiter);
        loop {
            tokio::select! {
                result = &mut waiter => {
                    exit_status = result.ok();
                    break;
                }
                _ = tokio::time::sleep(Duration::from_millis(150)) => {
                    let canceled = request
                        .is_canceled
                        .as_ref()
                        .map(|is_canceled| is_canceled())
                        .unwrap_or(false);
                    if canceled || started.elapsed() > request.timeout {
                        timed_out = true;
                        break;
                    }
                }
            }
        }
    }

    if timed_out {
        kill_tree(pid).await;
        let _ = child.wait().await;
    }

    if timed_out {
        let collect = async {
            if let Some(task) = stdout_task {
                let _ = task.await;
            }
            if let Some(task) = stderr_task {
                let _ = task.await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(1), collect).await;
    } else {
        if let Some(task) = stdout_task {
            let _ = task.await;
        }
        if let Some(task) = stderr_task {
            let _ = task.await;
        }
    }

    let stdout = stdout_sink
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let stderr = stderr_sink
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let exit_code = if timed_out {
        -1
    } else {
        exit_status.and_then(|status| status.code()).unwrap_or(-1)
    };

    ProcessOutput {
        exit_code,
        stdout,
        stderr,
    }
}

async fn pump<R>(reader: R, sink: Arc<Mutex<String>>, handler: Option<LineHandler>, is_stderr: bool)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = decode_bytes(&buffer);
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(handler) = &handler {
            handler(line, is_stderr);
        }
        if let Ok(mut guard) = sink.lock() {
            guard.push_str(line);
            guard.push('\n');
        }
    }
}

/// 优先按 UTF-8 解码，失败后回退到系统 ANSI 代码页（中文 Windows 多为 GBK）。
fn decode_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    if let Some(text) = decode_ansi(bytes) {
        return text;
    }
    String::from_utf8_lossy(bytes).to_string()
}

#[cfg(windows)]
fn decode_ansi(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{CP_ACP, MultiByteToWideChar};

    let length = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            std::ptr::null_mut(),
            0,
        )
    };
    if length <= 0 {
        return None;
    }
    let mut buffer = vec![0u16; length as usize];
    let written = unsafe {
        MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            buffer.as_mut_ptr(),
            length,
        )
    };
    if written <= 0 {
        return None;
    }
    String::from_utf16(&buffer[..written as usize]).ok()
}

#[cfg(not(windows))]
fn decode_ansi(_bytes: &[u8]) -> Option<String> {
    None
}

/// 超时或取消后终止进程及其子进程。
async fn kill_tree(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    let mut command = Command::new("taskkill.exe");
    command
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    if let Ok(mut killer) = command.spawn() {
        let _ = tokio::time::timeout(Duration::from_secs(2), killer.wait()).await;
    }
}

/// 执行 PowerShell 脚本，统一 UTF-8 输出，避免中文乱码。
pub async fn powershell(script: &str, timeout: Duration) -> ProcessOutput {
    let full = format!(
        "$ProgressPreference = \"SilentlyContinue\"; \
         [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         $OutputEncoding = [System.Text.Encoding]::UTF8; {script}"
    );
    run(ProcessRequest::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            full.as_str(),
        ])
        .timeout(timeout))
    .await
}

/// PowerShell 单引号字符串转义。
pub fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}
