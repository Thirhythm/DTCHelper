//! 应用日志：写入 `%APPDATA%\DTCHelper\logs\app.log`，按大小轮转。
//!
//! 日志写入失败不会影响业务流程；未初始化时所有写入静默丢弃。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::settings::iso8601_utc;
use crate::win::paths::DataPaths;

/// 单个日志文件的上限。
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// 保留的日志文件数量（`app.log` + `app.1.log` + `app.2.log`）。
const KEEP_FILES: usize = 3;

struct Logger {
    file: File,
    path: PathBuf,
    size: u64,
}

static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();

/// 初始化日志（重复调用无副作用）。
pub fn init() -> io::Result<()> {
    if LOGGER.get().is_some() {
        return Ok(());
    }
    let directory = DataPaths::logs_dir();
    fs::create_dir_all(&directory)?;
    let logger = open(&directory.join("app.log"))?;
    let _ = LOGGER.set(Mutex::new(logger));
    Ok(())
}

/// 当前日志文件路径。
pub fn log_path() -> PathBuf {
    DataPaths::logs_dir().join("app.log")
}

/// 写入一条应用日志。
pub fn write(level: &str, message: &str) {
    write_line(&format!("[{level}] {message}"));
}

/// 写入一条任务日志，附带任务 id 与标题，便于和界面日志对照。
pub fn write_task(task_id: &str, title: &str, level: &str, message: &str) {
    write_line(&format!("[{level}] [task:{task_id}] [{title}] {message}"));
}

fn write_line(text: &str) {
    let Some(lock) = LOGGER.get() else {
        return;
    };
    let Ok(mut logger) = lock.lock() else {
        return;
    };
    append(&mut logger, &format!("[{}] {text}", timestamp()));
}

fn open(path: &Path) -> io::Result<Logger> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let size = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    Ok(Logger {
        file,
        path: path.to_path_buf(),
        size,
    })
}

fn append(logger: &mut Logger, text: &str) {
    if logger.size >= MAX_BYTES {
        rotate(logger);
    }
    let mut line = text.replace('\r', "");
    line.push('\n');
    if logger.file.write_all(line.as_bytes()).is_ok() {
        logger.size += line.len() as u64;
        let _ = logger.file.flush();
    }
}

/// `app.log` → `app.1.log` → `app.2.log`，最旧的文件被丢弃。
fn rotate(logger: &mut Logger) {
    let Some(directory) = logger.path.parent().map(Path::to_path_buf) else {
        return;
    };
    let _ = logger.file.flush();

    let files: Vec<PathBuf> = (1..KEEP_FILES)
        .map(|index| directory.join(format!("app.{index}.log")))
        .collect();
    if let Some(oldest) = files.last() {
        let _ = fs::remove_file(oldest);
    }
    for index in (1..files.len()).rev() {
        let _ = fs::rename(&files[index - 1], &files[index]);
    }
    let _ = fs::rename(&logger.path, &files[0]);

    logger.size = 0;
    if let Ok(file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&logger.path)
    {
        logger.file = file;
    }
}

fn timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default();
    iso8601_utc(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_when_file_exceeds_limit() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_micros())
            .unwrap_or_default();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("test-tmp")
            .join(format!("logging-{stamp}"));
        fs::create_dir_all(&directory).expect("创建日志目录失败");
        let path = directory.join("app.log");

        let mut logger = open(&path).expect("打开日志失败");
        append(&mut logger, &"x".repeat(MAX_BYTES as usize + 10));
        append(&mut logger, "after rotation");

        assert!(directory.join("app.1.log").is_file(), "应生成轮转文件");
        let content = fs::read_to_string(&path).unwrap_or_default();
        assert!(content.contains("after rotation"));

        let _ = fs::remove_dir_all(&directory);
    }
}
