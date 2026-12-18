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

impl LogLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// 按错误类型推荐的恢复动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecommendedAction {
    Retry,
    SwitchSource,
    Elevate,
    /// 一键运行环境体检（PATH、联接、残留目录等）。
    HealthCheck,
    /// 一键清理下载缓存，释放磁盘空间。
    ClearCache,
}

impl RecommendedAction {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Retry => "重试",
            Self::SwitchSource => "换源重试",
            Self::Elevate => "提权重试",
            Self::HealthCheck => "环境体检",
            Self::ClearCache => "清理下载缓存",
        }
    }
}

/// 任务失败的分类，用于给出针对性的处理建议。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Network,
    Certificate,
    Permission,
    DiskFull,
    NotFound,
    Integrity,
    Canceled,
    Other,
}

impl ErrorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Certificate => "certificate",
            Self::Permission => "permission",
            Self::DiskFull => "disk-full",
            Self::NotFound => "not-found",
            Self::Integrity => "integrity",
            Self::Canceled => "canceled",
            Self::Other => "other",
        }
    }

    /// 面向用户的一句话建议。
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Self::Network => Some("请检查网络连接与系统代理设置后重试，或切换其他下载源"),
            Self::Certificate => {
                Some("请关闭代理、VPN 或 HTTPS 扫描软件后重试，并确认系统时间准确")
            }
            Self::Permission => Some("请尝试以管理员身份运行，或改用用户级安装"),
            Self::DiskFull => Some("请清理下载缓存或磁盘空间后重试"),
            Self::NotFound => Some("请确认工具或依赖已安装，可运行环境体检检查 PATH 与联接"),
            Self::Integrity => Some("下载文件校验未通过，请切换下载源后重试"),
            Self::Canceled => None,
            Self::Other => None,
        }
    }

    /// 按错误类型推荐的恢复动作；实际是否可用由调用方结合任务能力判断。
    pub fn recommended_action(&self) -> RecommendedAction {
        match self {
            Self::Network | Self::Certificate | Self::Integrity => RecommendedAction::SwitchSource,
            Self::Permission => RecommendedAction::Elevate,
            Self::DiskFull => RecommendedAction::ClearCache,
            Self::NotFound => RecommendedAction::HealthCheck,
            Self::Canceled | Self::Other => RecommendedAction::Retry,
        }
    }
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
    pub kind: ErrorKind,
}

impl TaskError {
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            canceled: false,
            kind: ErrorKind::Other,
        }
    }

    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            canceled: kind == ErrorKind::Canceled,
            kind,
        }
    }

    pub fn canceled() -> Self {
        Self {
            message: "任务已取消".to_string(),
            canceled: true,
            kind: ErrorKind::Canceled,
        }
    }

    /// 对失败原因的处理建议；无可建议项时返回 None。
    pub fn hint(&self) -> Option<&'static str> {
        self.kind.hint()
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
        let message = error.to_string();
        Self::new(classify_message(&message), message)
    }
}

impl From<crate::win::download::DownloadError> for TaskError {
    fn from(error: crate::win::download::DownloadError) -> Self {
        use crate::win::download::DownloadError;
        let kind = match &error {
            DownloadError::Canceled => ErrorKind::Canceled,
            DownloadError::Certificate(_) => ErrorKind::Certificate,
            DownloadError::Http(_) | DownloadError::Network(_) => ErrorKind::Network,
            DownloadError::Io(message) => io_message_kind(message),
        };
        Self::new(kind, error.to_string())
    }
}

impl From<crate::win::env::EnvError> for TaskError {
    fn from(error: crate::win::env::EnvError) -> Self {
        let message = error.to_string();
        Self::new(classify_message(&message), message)
    }
}

impl From<crate::win::elevation::ElevationError> for TaskError {
    fn from(error: crate::win::elevation::ElevationError) -> Self {
        let message = error.to_string();
        Self::new(classify_message(&message), message)
    }
}

impl From<std::io::Error> for TaskError {
    fn from(error: std::io::Error) -> Self {
        let kind = match error.kind() {
            std::io::ErrorKind::PermissionDenied => ErrorKind::Permission,
            std::io::ErrorKind::NotFound => ErrorKind::NotFound,
            _ => io_message_kind(&error.to_string()),
        };
        Self::new(kind, error.to_string())
    }
}

/// 根据错误文本推断分类；兜底为 `Other`。
fn classify_message(message: &str) -> ErrorKind {
    let lower = message.to_lowercase();
    let has = |keywords: &[&str]| keywords.iter().any(|keyword| lower.contains(keyword));

    if has(&[
        "拒绝访问",
        "无权限",
        "权限不足",
        "管理员",
        "access is denied",
        "permission denied",
        "administrator",
        "elevation",
    ]) {
        return ErrorKind::Permission;
    }
    if has(&[
        "磁盘空间不足",
        "磁盘已满",
        "空间不足",
        "no space left",
        "not enough space",
        "disk full",
    ]) {
        return ErrorKind::DiskFull;
    }
    if has(&[
        "未找到",
        "找不到",
        "not found",
        "cannot find",
        "no such file",
    ]) {
        return ErrorKind::NotFound;
    }
    if has(&["证书", "certificate", "tls", "ssl", "handshake"]) {
        return ErrorKind::Certificate;
    }
    ErrorKind::Other
}

fn io_message_kind(message: &str) -> ErrorKind {
    if message.contains("os error 112") || message.contains("os error 39") {
        return ErrorKind::DiskFull;
    }
    classify_message(message)
}

#[derive(Debug, Clone)]
pub struct TaskSnapshot {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    pub progress: Option<f64>,
    pub message: String,
    pub logs: Vec<LogEntry>,
    /// 失败时的错误分类；成功或取消时为 None。
    pub error_kind: Option<ErrorKind>,
}

struct TaskState {
    id: String,
    title: String,
    status: TaskStatus,
    progress: Option<f64>,
    message: String,
    logs: Vec<LogEntry>,
    error_kind: Option<ErrorKind>,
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
                error_kind: None,
            })),
            sink,
            canceled: Arc::new(AtomicBool::new(false)),
            last_emit: Arc::new(Mutex::new(Instant::now() - Duration::from_secs(1))),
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
        let mut task_id = String::new();
        let mut title = String::new();
        if let Ok(mut state) = self.state.lock() {
            task_id = state.id.clone();
            title = state.title.clone();
            state.logs.push(LogEntry {
                time: local_time(),
                message: message.clone(),
                level,
            });
            if state.logs.len() > 800 {
                let remove = state.logs.len() - 800;
                state.logs.drain(0..remove);
            }
            state.message = message.clone();
        }
        crate::logging::write_task(&task_id, &title, level.as_str(), &message);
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
            state.error_kind = None;
        }
        self.emit(true);
    }

    fn set_failed(&self, kind: ErrorKind) {
        if let Ok(mut state) = self.state.lock() {
            state.status = TaskStatus::Failed;
            state.message = "执行失败".to_string();
            state.error_kind = Some(kind);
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
                error_kind: state.error_kind,
            },
            Err(_) => TaskSnapshot {
                id: String::new(),
                title: String::new(),
                status: TaskStatus::Failed,
                progress: None,
                message: "任务状态不可用".to_string(),
                logs: Vec::new(),
                error_kind: Some(ErrorKind::Other),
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
    pub async fn run<F, Fut>(&self, id: &str, title: &str, action: F) -> (TaskStatus, TaskSnapshot)
    where
        F: FnOnce(TaskContext) -> Fut,
        Fut: Future<Output = Result<(), TaskError>>,
    {
        let context = TaskContext::new(id, title, self.sink.clone());
        if let Ok(mut tasks) = self.tasks.lock() {
            // 重试会复用任务 id，先清理旧记录，保证取消与快照都指向本次执行。
            tasks.retain(|task| task.id() != id);
            tasks.push(context.clone());
        }
        crate::logging::write("info", &format!("[task:{id}] 开始：{title}"));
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
                if let Some(hint) = error.hint() {
                    context.warning(format!("建议：{hint}"));
                }
                context.set_failed(error.kind);
                TaskStatus::Failed
            }
        };
        crate::logging::write(
            "info",
            &format!("[task:{id}] 结束：{}（{title}）", status.as_str()),
        );
        (status, context.snapshot())
    }
}

/// 本地时间 `HH:mm:ss`。
pub fn local_time() -> String {
    let (hour, minute, second) = crate::win::clock::local_hms();
    format!("{hour:02}:{minute:02}:{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_io_errors_and_hints() {
        let error: TaskError =
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied").into();
        assert_eq!(error.kind, ErrorKind::Permission);
        assert!(error.hint().is_some());

        let missing: TaskError =
            std::io::Error::new(std::io::ErrorKind::NotFound, "missing").into();
        assert_eq!(missing.kind, ErrorKind::NotFound);
    }

    #[test]
    fn classifies_download_errors() {
        use crate::win::download::DownloadError;

        let certificate: TaskError = DownloadError::Certificate("tls".into()).into();
        assert_eq!(certificate.kind, ErrorKind::Certificate);
        assert!(certificate.hint().is_some());

        let canceled: TaskError = DownloadError::Canceled.into();
        assert_eq!(canceled.kind, ErrorKind::Canceled);
        assert!(canceled.canceled);
        assert!(canceled.hint().is_none());
    }

    #[test]
    fn default_failure_has_no_hint() {
        let error = TaskError::failed("未知错误");
        assert_eq!(error.kind, ErrorKind::Other);
        assert!(error.hint().is_none());
    }

    #[test]
    fn recommends_action_by_error_kind() {
        assert_eq!(
            ErrorKind::Network.recommended_action(),
            RecommendedAction::SwitchSource
        );
        assert_eq!(
            ErrorKind::Certificate.recommended_action(),
            RecommendedAction::SwitchSource
        );
        assert_eq!(
            ErrorKind::Integrity.recommended_action(),
            RecommendedAction::SwitchSource
        );
        assert_eq!(
            ErrorKind::Permission.recommended_action(),
            RecommendedAction::Elevate
        );
        assert_eq!(
            ErrorKind::DiskFull.recommended_action(),
            RecommendedAction::ClearCache
        );
        assert_eq!(
            ErrorKind::NotFound.recommended_action(),
            RecommendedAction::HealthCheck
        );
        assert_eq!(
            ErrorKind::Canceled.recommended_action(),
            RecommendedAction::Retry
        );
        assert_eq!(RecommendedAction::Elevate.label(), "提权重试");
        assert_eq!(RecommendedAction::HealthCheck.label(), "环境体检");
        assert_eq!(RecommendedAction::ClearCache.label(), "清理下载缓存");
    }

    #[tokio::test]
    async fn failed_task_records_error_kind() {
        let queue = TaskQueue::new(None);
        let (status, snapshot) = queue
            .run("deny", "权限失败", |_| async {
                Err::<(), TaskError>(TaskError::new(ErrorKind::Permission, "拒绝访问"))
            })
            .await;
        assert_eq!(status, TaskStatus::Failed);
        assert_eq!(snapshot.error_kind, Some(ErrorKind::Permission));

        let (status, snapshot) = queue
            .run("deny", "重试成功", |_| async {
                Ok::<(), TaskError>(())
            })
            .await;
        assert_eq!(status, TaskStatus::Succeeded);
        assert_eq!(snapshot.error_kind, None);
    }

    #[tokio::test]
    async fn rerun_same_id_replaces_previous_task() {
        let queue = TaskQueue::new(None);
        queue
            .run("demo", "第一次", |_| async { Ok::<(), TaskError>(()) })
            .await;
        queue
            .run("demo", "重试", |_| async { Ok::<(), TaskError>(()) })
            .await;

        let snapshots = queue.snapshots();
        assert_eq!(snapshots.len(), 1, "同一 id 只应保留最新任务");
        assert_eq!(snapshots[0].title, "重试");
    }
}
