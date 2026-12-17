//! 任务取消、失败重试与换源重试，以及任务中心模型刷新。

use super::*;

impl App {
    pub(super) fn cancel_task(&self, id: &str) {
        self.queue.cancel(id);
    }

    /// 重试失败/取消的任务；`mode == 1` 表示切换下载源后重试。
    pub(super) fn retry_task(&self, id: &str, mode: i32) {
        let action = {
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            let Some(task) = inner.tasks.iter().find(|task| task.id == id) else {
                return;
            };
            if !matches!(task.status, TaskStatus::Failed | TaskStatus::Canceled) {
                return;
            }
            let Some(action) = inner.retry.get(id).cloned() else {
                return;
            };
            action
        };

        match action {
            RetryAction::Install(step) => {
                let step = if mode == 1 {
                    match next_mirror_step(*step) {
                        Some(step) => step,
                        None => return,
                    }
                } else {
                    *step
                };
                self.spawn_install_steps(vec![step]);
            }
            RetryAction::Flow(flow_id) => {
                if let Ok(mut inner) = self.inner.lock() {
                    inner.selected_flow = Some(flow_id);
                }
                self.run_selected_flow();
            }
            RetryAction::Uninstall {
                tool_id,
                scope,
                version,
            } => self.run_uninstall(&tool_id, scope, version),
        }
    }
}

pub(super) fn refresh_tasks(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };

    let tasks: Vec<TaskRowUI> = inner
        .tasks
        .iter()
        .rev()
        .map(|task| TaskRowUI {
            id: SharedString::from(task.id.clone()),
            title: SharedString::from(task.title.clone()),
            status: status_code(task.status),
            progress: task.progress.unwrap_or(0.0) as f32,
            message: SharedString::from(task.message.clone()),
            active: matches!(task.status, TaskStatus::Queued | TaskStatus::Running),
        })
        .collect();

    // 底栏只展示进行中的任务；完成、失败或取消后立即恢复为“全部完成/空闲”。
    let current = inner
        .tasks
        .iter()
        .rev()
        .find(|task| matches!(task.status, TaskStatus::Running | TaskStatus::Queued));
    let active_count = inner
        .tasks
        .iter()
        .filter(|task| matches!(task.status, TaskStatus::Queued | TaskStatus::Running))
        .count();

    ui.set_tasks(ModelRc::new(VecModel::from(tasks)));
    ui.set_active_task_count(active_count as i32);
    ui.set_task_count(inner.tasks.len() as i32);
    match current {
        Some(task) => {
            ui.set_has_current_task(true);
            ui.set_current_task_title(SharedString::from(task.title.clone()));
            ui.set_current_task_message(SharedString::from(task.message.clone()));
            ui.set_current_task_progress(task.progress.unwrap_or(0.0) as f32);
            ui.set_current_task_has_progress(task.progress.is_some());
            ui.set_current_task_running(matches!(task.status, TaskStatus::Running));
        }
        None => {
            ui.set_has_current_task(false);
            ui.set_current_task_title(SharedString::default());
            ui.set_current_task_message(SharedString::default());
            ui.set_current_task_progress(0.0);
            ui.set_current_task_has_progress(false);
            ui.set_current_task_running(false);
        }
    }

    let selected_id = inner
        .selected_task
        .clone()
        .or_else(|| inner.tasks.last().map(|task| task.id.clone()));
    ui.set_selected_task_id(SharedString::from(selected_id.clone().unwrap_or_default()));

    let selected = selected_id
        .as_ref()
        .and_then(|id| inner.tasks.iter().find(|task| &task.id == id));

    let (retryable, can_switch_source) = match (
        selected,
        selected_id.as_ref().and_then(|id| inner.retry.get(id)),
    ) {
        (Some(task), Some(action))
            if matches!(task.status, TaskStatus::Failed | TaskStatus::Canceled) =>
        {
            let can_switch_source = match action {
                RetryAction::Install(step) => {
                    next_mirror_index(&step.tool, &step.mirror_id, step.mirror_url.as_deref())
                        .is_some()
                }
                _ => false,
            };
            (true, can_switch_source)
        }
        _ => (false, false),
    };
    ui.set_selected_task_retryable(retryable);
    ui.set_selected_task_can_switch_source(can_switch_source);

    match selected {
        Some(task) => {
            ui.set_selected_task_title(SharedString::from(task.title.clone()));
            ui.set_selected_task_message(SharedString::from(task.message.clone()));
            ui.set_selected_task_active(matches!(
                task.status,
                TaskStatus::Queued | TaskStatus::Running
            ));
            let logs: Vec<LogRowUI> = task
                .logs
                .iter()
                .rev()
                .map(|entry| LogRowUI {
                    time: SharedString::from(entry.time.clone()),
                    message: SharedString::from(entry.message.clone()),
                    level: match entry.level {
                        dtc_core::tasks::LogLevel::Info => 0,
                        dtc_core::tasks::LogLevel::Success => 1,
                        dtc_core::tasks::LogLevel::Warning => 2,
                        dtc_core::tasks::LogLevel::Error => 3,
                    },
                })
                .collect();
            ui.set_selected_task_logs(ModelRc::new(VecModel::from(logs)));
        }
        None => {
            ui.set_selected_task_title(SharedString::default());
            ui.set_selected_task_message(SharedString::default());
            ui.set_selected_task_active(false);
            ui.set_selected_task_logs(ModelRc::new(VecModel::from(Vec::<LogRowUI>::new())));
        }
    }
}

pub(super) fn status_code(status: TaskStatus) -> i32 {
    match status {
        TaskStatus::Queued => 0,
        TaskStatus::Running => 1,
        TaskStatus::Succeeded => 2,
        TaskStatus::Failed => 3,
        TaskStatus::Canceled => 4,
    }
}

/// 当前下载源之后的下一个镜像索引；没有可切换项时返回 None。
pub(super) fn next_mirror_index(
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_url: Option<&str>,
) -> Option<usize> {
    let current_base = if mirror_id == "custom" {
        mirror_url.unwrap_or_default().to_string()
    } else {
        tool.mirrors
            .iter()
            .find(|mirror| mirror.id == mirror_id)
            .map(|mirror| mirror.base_url.clone())
            .unwrap_or_default()
    };
    tool.mirrors
        .iter()
        .position(|mirror| !mirror.base_url.eq_ignore_ascii_case(&current_base))
}

/// 换源重试：切换到下一个镜像，并丢弃只对旧镜像有效的下载地址。
pub(super) fn next_mirror_step(mut step: InstallStep) -> Option<InstallStep> {
    let index = next_mirror_index(&step.tool, &step.mirror_id, step.mirror_url.as_deref())?;
    let next_id = step.tool.mirrors[index].id.clone();
    step.mirror_id = next_id;
    step.mirror_url = None;
    step.download_url = None;
    Some(step)
}
