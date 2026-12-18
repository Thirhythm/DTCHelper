//! 任务取消、失败重试、换源重试与提权重试，以及任务中心模型刷新。

use super::*;

impl App {
    pub(super) fn cancel_task(&self, id: &str) {
        self.queue.cancel(id);
    }

    /// 重试失败/取消的任务；`mode`：0 直接重试，1 换源重试，2 提权重试。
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
                let step = match mode {
                    1 => next_mirror_step(*step),
                    2 => elevated_step(*step),
                    _ => Some(*step),
                };
                if let Some(step) = step {
                    self.spawn_install_steps(vec![step]);
                }
            }
            RetryAction::Flow(flow_id, values) => {
                self.dispatch(AppEvent::SelectFlow(flow_id.clone()));
                self.start_flow_by_id(&flow_id, values);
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

    let (retryable, can_switch_source, can_elevate_retry, preferred_action) = {
        let retryable = matches!(
            selected,
            Some(task) if matches!(task.status, TaskStatus::Failed | TaskStatus::Canceled)
        ) && selected_id
            .as_ref()
            .is_some_and(|id| inner.retry.contains_key(id));
        let action = selected_id.as_ref().and_then(|id| inner.retry.get(id));
        let can_switch_source = retryable
            && matches!(
                action,
                Some(RetryAction::Install(step))
                    if next_mirror_index(&step.tool, &step.mirror_id, step.mirror_url.as_deref())
                        .is_some()
            );
        let failed = selected.is_some_and(|task| task.status == TaskStatus::Failed);
        let can_elevate_retry = retryable
            && failed
            && matches!(
                action,
                Some(RetryAction::Install(step)) if supports_elevated_retry(step)
            );
        let preferred_action = match selected.filter(|_| failed) {
            Some(task) => task
                .error_kind
                .map(|kind| kind.recommended_action())
                .unwrap_or(RecommendedAction::Retry),
            None => RecommendedAction::Retry,
        };
        (
            retryable,
            can_switch_source,
            can_elevate_retry,
            preferred_action,
        )
    };
    let recommended = resolve_recommended_action(
        preferred_action,
        can_switch_source,
        can_elevate_retry,
        retryable,
    );
    ui.set_selected_task_retryable(retryable);
    ui.set_selected_task_can_switch_source(can_switch_source);
    ui.set_selected_task_can_elevate_retry(can_elevate_retry);
    ui.set_selected_task_recommended_action(recommended_code(recommended));
    let recommendation = match recommended {
        Some(
            action @ (RecommendedAction::SwitchSource
            | RecommendedAction::Elevate
            | RecommendedAction::HealthCheck
            | RecommendedAction::ClearCache),
        ) => format!("建议：{}", action.label()),
        _ => String::new(),
    };
    ui.set_selected_task_recommendation(SharedString::from(recommendation));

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
    step.version_base_url = None;
    step.download_url = None;
    Some(step)
}

/// 用户级安装步骤是否可以通过切换系统级（UAC 提权）重试。
fn supports_elevated_retry(step: &InstallStep) -> bool {
    if step.scope != InstallScope::User {
        return false;
    }
    let Some(action) = step.tool.install_for(InstallScope::System) else {
        return false;
    };
    match action.mode {
        InstallMode::Installer => {
            step.tool.artifact_for(InstallScope::System).is_some()
                || step.tool.mirrors.iter().any(|mirror| {
                    mirror
                        .artifacts
                        .iter()
                        .any(|(scope, _)| *scope == InstallScope::System)
                })
        }
        // 仅 rustup 系统级安装会通过提权脚本执行；其余包管理器沿用用户环境，提权无效。
        InstallMode::Manager => action.manager_kind() == Some(ManagerKind::Rustup),
        InstallMode::Portable => false,
    }
}

/// 提权重试：把用户级安装步骤升级为系统级（由安装编排请求 UAC）。
pub(super) fn elevated_step(mut step: InstallStep) -> Option<InstallStep> {
    if !supports_elevated_retry(&step) {
        return None;
    }
    step.scope = InstallScope::System;
    // 版本列表给出的精确地址对应原范围产物，切换后按系统级模板重建。
    step.download_url = None;
    Some(step)
}

/// 依据错误类型偏好与当前任务可用的操作确定推荐动作。
pub(super) fn resolve_recommended_action(
    preferred: RecommendedAction,
    can_switch_source: bool,
    can_elevate_retry: bool,
    retryable: bool,
) -> Option<RecommendedAction> {
    match preferred {
        RecommendedAction::SwitchSource if can_switch_source => Some(preferred),
        RecommendedAction::Elevate if can_elevate_retry => Some(preferred),
        RecommendedAction::HealthCheck | RecommendedAction::ClearCache => Some(preferred),
        _ if retryable => Some(RecommendedAction::Retry),
        _ => None,
    }
}

/// 推荐动作对应的界面编码：0 无，1 重试，2 换源重试，3 提权重试，4 环境体检，5 清理下载缓存。
fn recommended_code(action: Option<RecommendedAction>) -> i32 {
    match action {
        Some(RecommendedAction::Retry) => 1,
        Some(RecommendedAction::SwitchSource) => 2,
        Some(RecommendedAction::Elevate) => 3,
        Some(RecommendedAction::HealthCheck) => 4,
        Some(RecommendedAction::ClearCache) => 5,
        None => 0,
    }
}
