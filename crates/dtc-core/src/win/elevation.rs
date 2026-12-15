//! 通过 UAC 提权执行安装包或脚本。

use std::fmt;
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::win::paths::DataPaths;
use crate::win::process::{self, ps_quote};

#[derive(Debug)]
pub struct ElevationError {
    pub message: String,
}

impl fmt::Display for ElevationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ElevationError {}

/// 以管理员身份运行可执行文件，返回其退出码。
pub async fn run(
    file_path: &str,
    arguments: &str,
    timeout: Duration,
) -> Result<i32, ElevationError> {
    let temp = DataPaths::temp_dir();
    fs::create_dir_all(&temp)
        .map_err(|error| ElevationError { message: format!("创建临时目录失败：{error}") })?;
    let result_file = temp.join(format!("elevated_{}.txt", timestamp()));
    let result_path = result_file.display().to_string();

    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         try {{\n  \
           $p = Start-Process -FilePath {file} -ArgumentList {args} -Verb RunAs -Wait -PassThru\n  \
           $p.ExitCode | Out-File -LiteralPath {out} -Encoding utf8\n\
         }} catch {{\n  \
           \"ERROR: $($_.Exception.Message)\" | Out-File -LiteralPath {out} -Encoding utf8\n  \
           exit 1\n\
         }}",
        file = ps_quote(file_path),
        args = ps_quote(arguments),
        out = ps_quote(&result_path),
    );

    let output = process::powershell(&script, timeout).await;

    if !result_file.exists() {
        let detail = output.combined();
        let message = if detail.is_empty() {
            "未获得管理员授权，操作已取消".to_string()
        } else {
            format!("提权执行失败：{detail}")
        };
        return Err(ElevationError { message });
    }

    let content = fs::read_to_string(&result_file).unwrap_or_default();
    let content = content
        .trim_start_matches('\u{feff}')
        .trim()
        .to_string();
    let _ = fs::remove_file(&result_file);

    if let Some(detail) = content.strip_prefix("ERROR:") {
        return Err(ElevationError {
            message: format!("提权执行失败：{}", detail.trim()),
        });
    }

    Ok(content
        .lines()
        .next()
        .and_then(|line| line.trim().parse::<i32>().ok())
        .unwrap_or(-1))
}

/// 以管理员身份执行一段 PowerShell 脚本，返回退出码。
pub async fn run_powershell(script: &str, timeout: Duration) -> Result<i32, ElevationError> {
    let temp = DataPaths::temp_dir();
    fs::create_dir_all(&temp)
        .map_err(|error| ElevationError { message: format!("创建临时目录失败：{error}") })?;
    let script_file = temp.join(format!("elevated_{}.ps1", timestamp()));

    // 写入 UTF-8 BOM，确保 Windows PowerShell 5 正确读取中文路径。
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(script.as_bytes());
    fs::write(&script_file, bytes)
        .map_err(|error| ElevationError { message: format!("写入提权脚本失败：{error}") })?;

    let arguments = format!(
        "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"{}\"",
        script_file.display()
    );
    let result = run("powershell.exe", &arguments, timeout).await;
    let _ = fs::remove_file(&script_file);
    result
}

fn timestamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_micros())
        .unwrap_or_default()
}
