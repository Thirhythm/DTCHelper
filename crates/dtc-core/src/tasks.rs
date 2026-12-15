//! 后台任务：日志、进度、取消与节流推送。

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Canceled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Canceled => "canceled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    /// 本地时间 `HH:mm:ss`，与现版展示一致。
    pub time: String,
    pub message: String,
    pub level: LogLevel,
}

/// 任务失败原因：取消或错误。
#[derive(Debug, Clone)]
pub struct TaskError {
    pub message: String,
    pub canceled: bool,
}

impl TaskError {
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            canceled: false,
        }
    }

    pub fn canceled() -> Self {
        Self {
            message: "任务已取消".to_string(),
            canceled: true,
        }
    }
}

impl std::fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TaskError {}

impl From<crate::win::archive::ArchiveError> for TaskError {
    fn from(error: crate::win::archive::ArchiveError) -> Self {
        Self::failed(error.to_string())
    }
}

impl From<crate::win::download::DownloadError> for TaskError {
    fn from(error: crate::win::download::DownloadError) -> Self {
        Self::failed(error.to_string())
    }
}

impl From<crate::win::env::EnvError> for TaskError {
    fn from(error: crate::win::env::EnvError) -> Self {
        Self::failed(error.to_string())
    }
}

impl From<crate::win::elevation::ElevationError> for TaskError {
    fn from(error: crate::win::elevation::ElevationError) -> Self {
        Self::failed(error.to_string())
    }
}

impl From<std::io::Error> for TaskError {
    fn from(error: std::io::Error) -> Self {
        Self::failed(error.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct TaskSnapshot {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    pub progress: Option<f64>,
    pub message: String,
    pub logs: Vec<LogEntry>,
}

struct TaskState {
    id: String,
    title: String,
    status: TaskStatus,
    progress: Option<f64>,
    message: String,
    logs: Vec<LogEntry>,
}

pub type EventSink = Arc<dyn Fn(TaskSnapshot) + Send + Sync>;
pub type CancelFlag = Arc<dyn Fn() -> bool + Send + Sync>;

/// 任务上下文：业务代码通过它写日志、报进度、检查取消。
#[derive(Clone)]
pub struct TaskContext {
    state: Arc<Mutex<TaskState>>,
    sink: Option<EventSink>,
    canceled: Arc<AtomicBool>,
    last_emit: Arc<Mutex<Instant>>,
}

impl TaskContext {
    fn new(id: &str, title: &str, sink: Option<EventSink>) -> Self {
        Self {
            state: Arc::new(Mutex::new(TaskState {
                id: id.to_string(),
                title: title.to_string(),
                status: TaskStatus::Running,
                progress: None,
                message: "执行中".to_string(),
                logs: Vec::new(),
            })),
            sink,
            canceled: Arc::new(AtomicBool::new(false)),
            last_emit: Arc::new(Mutex::new(
                Instant::now() - Duration::from_secs(1),
            )),
        }
    }

    pub fn id(&self) -> String {
        self.state
            .lock()
            .map(|state| state.id.clone())
            .unwrap_or_default()
    }

    pub fn is_canceled(&self) -> bool {
        self.canceled.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.canceled.store(true, Ordering::Relaxed);
        self.set_message("正在取消…");
        self.emit(true);
    }

    pub fn check_canceled(&self) -> Result<(), TaskError> {
        if self.is_canceled() {
            return Err(TaskError::canceled());
        }
        Ok(())
    }

    /// 供下载等回调使用的取消判断。
    pub fn cancel_flag(&self) -> CancelFlag {
        let canceled = self.canceled.clone();
        Arc::new(move || canceled.load(Ordering::Relaxed))
    }

    pub fn log(&self, message: impl Into<String>) {
        self.add_log(message.into(), LogLevel::Info);
    }

    pub fn success(&self, message: impl Into<String>) {
        self.add_log(message.into(), LogLevel::Success);
    }

    pub fn warning(&self, message: impl Into<String>) {
        self.add_log(message.into(), LogLevel::Warning);
    }

    pub fn error(&self, message: impl Into<String>) {
        self.add_log(message.into(), LogLevel::Error);
    }

    fn add_log(&self, message: String, level: LogLevel) {
        if let Ok(mut state) = self.state.lock() {
            state.logs.push(LogEntry {
                time: local_time(),
                message: message.clone(),
                level,
            });
            if state.logs.len() > 800 {
                let remove = state.logs.len() - 800;
                state.logs.drain(0..remove);
            }
            state.message = message;
        }
        self.emit(true);
    }

    pub fn progress(&self, value: Option<f64>, message: Option<&str>) {
        if let Ok(mut state) = self.state.lock() {
            state.progress = value.map(|item| item.clamp(0.0, 1.0));
            if let Some(message) = message {
                state.message = message.to_string();
            }
        }
        self.emit(false);
    }

    fn set_message(&self, message: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.message = message.to_string();
        }
    }

    fn set_status(&self, status: TaskStatus, message: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.status = status;
            state.message = message.to_string();
        }
        self.emit(true);
    }

    pub fn snapshot(&self) -> TaskSnapshot {
        match self.state.lock() {
            Ok(state) => TaskSnapshot {
                id: state.id.clone(),
                title: state.title.clone(),
                status: state.status,
                progress: state.progress,
                message: state.message.clone(),
                logs: state.logs.clone(),
            },
            Err(_) => TaskSnapshot {
                id: String::new(),
                title: String::new(),
                status: TaskStatus::Failed,
                progress: None,
                message: "任务状态不可用".to_string(),
                logs: Vec::new(),
            },
        }
    }

    /// 与现版一致：非强制更新最多每 120 ms 推送一次，避免 UI 抖动。
    fn emit(&self, force: bool) {
        let Some(sink) = &self.sink else {
            return;
        };
        if !force {
            let Ok(mut last) = self.last_emit.lock() else {
                return;
            };
            if last.elapsed() < Duration::from_millis(120) {
                return;
            }
            *last = Instant::now();
        } else if let Ok(mut last) = self.last_emit.lock() {
            *last = Instant::now();
        }
        sink(self.snapshot());
    }
}

/// 顺序执行后台任务：业务层只需提供闭包。
#[derive(Default)]
pub struct TaskQueue {
    tasks: Mutex<Vec<TaskContext>>,
    sink: Option<EventSink>,
}

impl TaskQueue {
    pub fn new(sink: Option<EventSink>) -> Self {
        Self {
            tasks: Mutex::new(Vec::new()),
            sink,
        }
    }

    pub fn snapshots(&self) -> Vec<TaskSnapshot> {
        self.tasks
            .lock()
            .map(|tasks| tasks.iter().map(|task| task.snapshot()).collect())
            .unwrap_or_default()
    }

    /// 取消指定任务。
    pub fn cancel(&self, id: &str) -> bool {
        let Ok(tasks) = self.tasks.lock() else {
            return false;
        };
        let Some(task) = tasks.iter().find(|task| task.id() == id) else {
            return false;
        };
        task.cancel();
        true
    }

    /// 执行单个任务并返回最终状态。
    pub async fn run<F, Fut>(
        &self,
        id: &str,
        title: &str,
        action: F,
    ) -> (TaskStatus, TaskSnapshot)
    where
        F: FnOnce(TaskContext) -> Fut,
        Fut: Future<Output = Result<(), TaskError>>,
    {
        let context = TaskContext::new(id, title, self.sink.clone());
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.push(context.clone());
        }
        context.emit(true);

        let outcome = action(context.clone()).await;
        let status = match outcome {
            Ok(()) => {
                context.success("任务完成");
                context.set_status(TaskStatus::Succeeded, "已完成");
                TaskStatus::Succeeded
            }
            Err(error) if error.canceled || context.is_canceled() => {
                context.set_status(TaskStatus::Canceled, "已取消");
                TaskStatus::Canceled
            }
            Err(error) => {
                context.error(format!("失败：{error}"));
                context.set_status(TaskStatus::Failed, "执行失败");
                TaskStatus::Failed
            }
        };
        (status, context.snapshot())
    }
}

/// 本地时间 `HH:mm:ss`。
pub fn local_time() -> String {
    let (hour, minute, second) = crate::win::clock::local_hms();
    format!("{hour:02}:{minute:02}:{second:02}")
}
