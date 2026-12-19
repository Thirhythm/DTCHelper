//! 单向数据流：后台业务结果与界面状态变更都产出 `AppEvent`，
//! 经 `dispatch_event` 统一更新 `Inner` 并刷新受影响的界面区域。
//!
//! 后台线程调用 `emit_event`（投递到界面线程），界面线程直接调用 `App::dispatch`。
//! 除这里与各 `refresh_*` 函数外，其他模块不再手工决定刷新哪些区域。

use super::*;

use dtc_core::detection::apply_latest_versions;

/// 需要刷新的界面区域集合。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Refresh(u16);

impl Refresh {
    pub(super) const NONE: Self = Self(0);
    pub(super) const ROWS: Self = Self(1 << 0);
    pub(super) const SETTINGS: Self = Self(1 << 1);
    pub(super) const TASKS: Self = Self(1 << 2);
    pub(super) const FLOWS: Self = Self(1 << 3);
    pub(super) const HEALTH: Self = Self(1 << 4);
    pub(super) const DIALOG: Self = Self(1 << 5);
    pub(super) const CUSTOM_PROBE: Self = Self(1 << 6);
    pub(super) const ISSUES: Self = Self(1 << 7);
    pub(super) const THEME: Self = Self(1 << 8);
    pub(super) const LOGS: Self = Self(1 << 9);
    pub(super) const FULL: Self = Self((1 << 10) - 1);

    pub(super) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(super) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub(super) const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// 应用事件：业务结果或界面意图。
pub(super) enum AppEvent {
    // —— 后台业务结果 ——
    /// 任务队列推送的任务快照。
    TaskUpdated(TaskSnapshot),
    /// 检测到单个工具链的状态。
    ToolDetected(ToolchainInfo),
    /// 一轮检测完成。
    DetectionFinished,
    /// 在线最新版本解析完成且缓存已写入。
    LatestVersion {
        tool_id: String,
        version: String,
    },
    /// 工具品牌图标下载完成。
    IconLoaded {
        id: String,
        bytes: Vec<u8>,
    },
    /// 主工具版本列表加载完成。
    MainVersionsLoaded {
        generation: u64,
        request: u64,
        entries: Vec<VersionEntry>,
        has_version_list: bool,
    },
    /// 依赖工具版本列表加载完成。
    DependencyVersionsLoaded {
        generation: u64,
        index: usize,
        entries: Vec<VersionEntry>,
        has_version_list: bool,
    },
    /// 自定义镜像可达性探测完成。
    CustomProbeFinished {
        generation: u64,
        request: u64,
        message: String,
        is_error: bool,
    },
    /// 环境体检或修复后的结果。
    HealthFinished {
        summary: String,
        issues: Vec<HealthIssue>,
        notice: Option<String>,
    },
    /// 工具安装完成：写入安装记录并更新检测结果。
    ToolInstalled {
        tool_id: String,
        scope: InstallScope,
        version: String,
        manager: Option<ManagerKind>,
        info: ToolchainInfo,
    },
    /// 工具卸载完成：移除安装记录并更新检测结果。
    ToolUninstalled {
        tool_id: String,
        info: ToolchainInfo,
    },
    /// 一次安装步骤结束。
    InstallStepFinished,
    /// 一批安装步骤全部结束。
    InstallBatchFinished {
        cache_size: u64,
    },

    // —— 界面线程状态变更 ——
    FullRefresh,
    RegistryReloaded,
    ViewportResized(f32),
    ToggleCategory {
        scope: i32,
        title: String,
    },
    SearchChanged(String),
    ToggleInstalledOnly(bool),
    ToggleSortByName(bool),
    ToggleFlows,
    SelectTask(String),
    TasksCleared,
    ClearCache,
    AutoClearChanged(bool),
    MirrorOrderChanged(Vec<String>),
    RetrySettingsChanged {
        retries: String,
        delay_ms: String,
    },
    SelectFlow(String),
    FlowNotice(String),
    FlowsChanged,
    FlowInputChanged,
    HealthStarted,
    OpenLogs,
    CloseLogs,
    RefreshLogs,
    LogsNotice(String),
    DialogChanged,
    DialogClosed,
    DialogSelectScope(usize),
    DialogSelectVersion(String),
    DialogCustomUrlEdited(String),
    DialogCustomVersionSourceEdited(String),
    DialogInstallConfirmed {
        scope: Option<InstallScope>,
        configure_sources: Option<bool>,
        custom_version_source: Option<(String, String)>,
    },
    CustomProbeChanged,
    RowsChanged,
}

/// 后台线程投递事件到界面线程，由事件循环统一归约。
pub(super) fn emit_event(ui: &Ui, inner: &Arc<Mutex<Inner>>, event: AppEvent) {
    let inner = inner.clone();
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || dispatch_event(&ui, &inner, event));
}

/// 界面线程内的唯一归约入口：先更新状态，再按事件需要集中刷新界面。
pub(super) fn dispatch_event(ui: &Ui, inner: &Arc<Mutex<Inner>>, event: AppEvent) {
    // 任务进度高频到达，记下工具 id 以定向更新单张卡片。
    let task_tool = match &event {
        AppEvent::TaskUpdated(snapshot) => Some(snapshot.id.clone()),
        _ => None,
    };
    let refresh = apply_event(inner, event);
    if refresh.is_empty() && task_tool.is_none() {
        return;
    }
    if let Some(ui) = ui.upgrade() {
        if let Some(tool_id) = task_tool {
            refresh_tool_row(inner, &tool_id);
        }
        if !refresh.is_empty() {
            refresh_ui(&ui, inner, refresh);
        }
    }
}

impl App {
    /// 界面线程内同步分发事件。
    pub(super) fn dispatch(&self, event: AppEvent) {
        dispatch_event(&self.ui, &self.inner, event);
    }

    /// 后台线程向界面线程投递事件。
    pub(super) fn emit(&self, event: AppEvent) {
        emit_event(&self.ui, &self.inner, event);
    }
}

/// 业务结果与界面意图到状态模型的归约；返回需要刷新的界面区域。
fn apply_event(inner: &Arc<Mutex<Inner>>, event: AppEvent) -> Refresh {
    match event {
        AppEvent::TaskUpdated(snapshot) => {
            if let Ok(mut state) = inner.lock() {
                match state.tasks.iter_mut().find(|item| item.id == snapshot.id) {
                    Some(item) => *item = snapshot,
                    None => state.tasks.push(snapshot),
                }
            }
            // 卡片由 dispatch_event 定向刷新，这里不再重建整页行模型。
            Refresh::TASKS
        }
        AppEvent::ToolDetected(info) => {
            if let Ok(mut state) = inner.lock() {
                match state
                    .infos
                    .iter_mut()
                    .find(|item| item.tool.id == info.tool.id)
                {
                    Some(item) => *item = info,
                    None => state.infos.push(info),
                }
            }
            Refresh::ROWS
        }
        AppEvent::DetectionFinished => Refresh::ROWS,
        AppEvent::LatestVersion { tool_id, version } => {
            let Ok(mut state) = inner.lock() else {
                return Refresh::NONE;
            };
            if state.latest_versions.get(&tool_id) == Some(&version) {
                return Refresh::NONE;
            }
            let Inner {
                infos,
                latest_versions,
                ..
            } = &mut *state;
            latest_versions.insert(tool_id, version);
            apply_latest_versions(infos, latest_versions);
            Refresh::ROWS
        }
        AppEvent::IconLoaded { id, bytes } => {
            ICON_CACHE.with(|cache| {
                cache.borrow_mut().remove(&id);
            });
            if let Ok(mut state) = inner.lock() {
                state.icons.insert(id, bytes);
            }
            Refresh::ROWS
        }
        AppEvent::MainVersionsLoaded {
            generation,
            request,
            entries,
            has_version_list,
        } => {
            let Ok(mut state) = inner.lock() else {
                return Refresh::NONE;
            };
            let Some(pending) = state.pending.as_mut() else {
                return Refresh::NONE;
            };
            if pending.generation != generation || pending.version_request != request {
                return Refresh::NONE;
            }
            pending.versions_loading = false;
            pending.version_index = 0;
            pending.version_error = if entries.is_empty() && has_version_list {
                "无法获取版本列表".to_string()
            } else {
                String::new()
            };
            pending.versions = entries;
            Refresh::DIALOG
        }
        AppEvent::DependencyVersionsLoaded {
            generation,
            index,
            entries,
            has_version_list,
        } => {
            let Ok(mut state) = inner.lock() else {
                return Refresh::NONE;
            };
            let Some(pending) = state.pending.as_mut() else {
                return Refresh::NONE;
            };
            if pending.generation != generation {
                return Refresh::NONE;
            }
            let Some(dependency) = pending.dependencies.get_mut(index) else {
                return Refresh::NONE;
            };
            dependency.loading = false;
            dependency.version_index = 0;
            dependency.error = if entries.is_empty() && has_version_list {
                "无法获取版本列表".to_string()
            } else {
                String::new()
            };
            dependency.versions = entries;
            Refresh::DIALOG
        }
        AppEvent::CustomProbeFinished {
            generation,
            request,
            message,
            is_error,
        } => {
            let Ok(mut state) = inner.lock() else {
                return Refresh::NONE;
            };
            let Some(pending) = state.pending.as_mut() else {
                return Refresh::NONE;
            };
            if pending.generation != generation || pending.custom_probe_request != request {
                return Refresh::NONE;
            }
            pending.custom_probe = message;
            pending.custom_probe_error = is_error;
            Refresh::CUSTOM_PROBE
        }
        AppEvent::HealthFinished {
            summary,
            issues,
            notice,
        } => {
            if let Ok(mut state) = inner.lock() {
                state.health_summary = summary;
                state.health_issues = issues;
                state.health_running = false;
                if let Some(notice) = notice {
                    state.health_notice = notice;
                }
            }
            Refresh::HEALTH
        }
        AppEvent::ToolInstalled {
            tool_id,
            scope,
            version,
            manager,
            info,
        } => {
            if let Ok(mut state) = inner.lock() {
                state.settings.record_install_with_manager(
                    &tool_id,
                    scope,
                    Some(&version),
                    manager.map(|kind| kind.as_str()),
                );
                let _ = state.settings.save(&DataPaths::settings_file());
                match state
                    .infos
                    .iter_mut()
                    .find(|item| item.tool.id == info.tool.id)
                {
                    Some(item) => *item = info,
                    None => state.infos.push(info),
                }
            }
            Refresh::ROWS
        }
        AppEvent::ToolUninstalled { tool_id, info } => {
            if let Ok(mut state) = inner.lock() {
                state.settings.remove_install(&tool_id);
                let _ = state.settings.save(&DataPaths::settings_file());
                match state
                    .infos
                    .iter_mut()
                    .find(|item| item.tool.id == info.tool.id)
                {
                    Some(item) => *item = info,
                    None => state.infos.push(info),
                }
            }
            Refresh::ROWS
        }
        AppEvent::InstallStepFinished => {
            Refresh::ROWS.union(Refresh::TASKS).union(Refresh::SETTINGS)
        }
        AppEvent::InstallBatchFinished { cache_size } => {
            if let Ok(mut state) = inner.lock() {
                state.cache_size = cache_size;
            }
            Refresh::ROWS.union(Refresh::TASKS).union(Refresh::SETTINGS)
        }
        AppEvent::FullRefresh => Refresh::FULL,
        AppEvent::RegistryReloaded => Refresh::ISSUES.union(Refresh::ROWS),
        AppEvent::ViewportResized(width) => {
            let columns = column_count(width);
            let Ok(mut state) = inner.lock() else {
                return Refresh::NONE;
            };
            if state.columns == columns {
                return Refresh::NONE;
            }
            state.columns = columns;
            Refresh::ROWS
        }
        AppEvent::ToggleCategory { scope, title } => {
            if let Ok(mut state) = inner.lock() {
                let set = if scope == 0 {
                    &mut state.home_collapsed
                } else {
                    &mut state.install_collapsed
                };
                if !set.remove(&title) {
                    set.insert(title);
                }
            }
            Refresh::ROWS
        }
        AppEvent::SearchChanged(value) => {
            if let Ok(mut state) = inner.lock() {
                state.search_text = value.trim().to_string();
            }
            Refresh::ROWS
        }
        AppEvent::ToggleInstalledOnly(checked) => {
            if let Ok(mut state) = inner.lock() {
                state.installed_only = checked;
            }
            Refresh::ROWS
        }
        AppEvent::ToggleSortByName(checked) => {
            if let Ok(mut state) = inner.lock() {
                state.sort_by_name = checked;
            }
            Refresh::ROWS
        }
        AppEvent::ToggleFlows => {
            if let Ok(mut state) = inner.lock() {
                state.flows_expanded = !state.flows_expanded;
            }
            Refresh::ROWS
        }
        AppEvent::SelectTask(id) => {
            if let Ok(mut state) = inner.lock() {
                state.selected_task = Some(id);
            }
            Refresh::TASKS
        }
        AppEvent::TasksCleared => {
            if let Ok(mut state) = inner.lock() {
                let removed: Vec<String> = state
                    .tasks
                    .iter()
                    .filter(|task| !matches!(task.status, TaskStatus::Queued | TaskStatus::Running))
                    .map(|task| task.id.clone())
                    .collect();
                state
                    .tasks
                    .retain(|task| matches!(task.status, TaskStatus::Queued | TaskStatus::Running));
                for id in removed {
                    state.retry.remove(&id);
                }
            }
            Refresh::TASKS
        }
        AppEvent::ClearCache => {
            let _ = DataPaths::clear_downloads_cache();
            if let Ok(mut state) = inner.lock() {
                state.cache_size = 0;
            }
            Refresh::SETTINGS
        }
        AppEvent::AutoClearChanged(enabled) => {
            if let Ok(mut state) = inner.lock() {
                state.settings.auto_clear_download_cache = enabled;
                let _ = state.settings.save(&DataPaths::settings_file());
            }
            Refresh::SETTINGS.union(Refresh::ROWS)
        }
        AppEvent::MirrorOrderChanged(order) => {
            if let Ok(mut state) = inner.lock() {
                state.settings.mirror_fallback_order = order;
                let _ = state.settings.save(&DataPaths::settings_file());
            }
            Refresh::SETTINGS.union(Refresh::ROWS)
        }
        AppEvent::RetrySettingsChanged { retries, delay_ms } => {
            let (retries, delay_ms) = parse_retry_settings(&retries, &delay_ms);
            if let Ok(mut state) = inner.lock() {
                state.settings.set_download_retry(retries, delay_ms);
                let _ = state.settings.save(&DataPaths::settings_file());
            }
            Refresh::SETTINGS
        }
        AppEvent::SelectFlow(id) => {
            if let Ok(mut state) = inner.lock() {
                state.selected_flow = Some(id);
                state.flow_notice.clear();
            }
            Refresh::FLOWS
        }
        AppEvent::FlowNotice(message) => {
            if let Ok(mut state) = inner.lock() {
                state.flow_notice = message;
            }
            Refresh::FLOWS
        }
        AppEvent::FlowsChanged => Refresh::FLOWS,
        AppEvent::FlowInputChanged => Refresh::FLOWS,
        AppEvent::HealthStarted => {
            let Ok(mut state) = inner.lock() else {
                return Refresh::NONE;
            };
            if state.health_running {
                return Refresh::NONE;
            }
            state.health_running = true;
            state.health_notice.clear();
            Refresh::HEALTH
        }
        AppEvent::OpenLogs => {
            if let Ok(mut state) = inner.lock() {
                state.logs_visible = true;
                state.log_lines = dtc_core::logging::recent_lines(500);
                state.logs_notice.clear();
            }
            Refresh::LOGS
        }
        AppEvent::CloseLogs => {
            if let Ok(mut state) = inner.lock() {
                state.logs_visible = false;
            }
            Refresh::LOGS
        }
        AppEvent::RefreshLogs => {
            if let Ok(mut state) = inner.lock() {
                state.log_lines = dtc_core::logging::recent_lines(500);
            }
            Refresh::LOGS
        }
        AppEvent::LogsNotice(message) => {
            if let Ok(mut state) = inner.lock() {
                state.logs_notice = message;
            }
            Refresh::LOGS
        }
        AppEvent::DialogChanged => Refresh::DIALOG,
        AppEvent::DialogClosed => {
            if let Ok(mut state) = inner.lock() {
                state.pending = None;
            }
            Refresh::DIALOG
        }
        AppEvent::DialogSelectScope(index) => {
            if let Ok(mut state) = inner.lock() {
                if let Some(pending) = state.pending.as_mut() {
                    if pending.scope_index != index {
                        pending.scope_index = index;
                        pending.manager_index = 0;
                    }
                }
            }
            Refresh::DIALOG
        }
        AppEvent::DialogSelectVersion(label) => {
            if let Ok(mut state) = inner.lock() {
                if let Some(pending) = state.pending.as_mut() {
                    pending.version_index = version_label_index(&label, &pending.versions);
                }
            }
            Refresh::DIALOG
        }
        AppEvent::DialogCustomUrlEdited(value) => {
            if let Ok(mut state) = inner.lock() {
                if let Some(pending) = state.pending.as_mut() {
                    pending.custom_url = value;
                    pending.custom_error.clear();
                }
            }
            Refresh::CUSTOM_PROBE
        }
        AppEvent::DialogCustomVersionSourceEdited(value) => {
            if let Ok(mut state) = inner.lock() {
                if let Some(pending) = state.pending.as_mut() {
                    pending.custom_version_source = value.trim().to_string();
                }
            }
            Refresh::DIALOG
        }
        AppEvent::DialogInstallConfirmed {
            scope,
            configure_sources,
            custom_version_source,
        } => {
            if let Ok(mut state) = inner.lock() {
                if let Some(scope) = scope {
                    state.settings.default_scope = scope;
                }
                if let Some(value) = configure_sources {
                    state.settings.configure_mirror_env = value;
                }
                if let Some((tool_id, value)) = custom_version_source {
                    state.settings.set_custom_version_source(&tool_id, &value);
                }
                let _ = state.settings.save(&DataPaths::settings_file());
                state.pending = None;
            }
            Refresh::SETTINGS.union(Refresh::DIALOG)
        }
        AppEvent::CustomProbeChanged => Refresh::CUSTOM_PROBE,
        AppEvent::RowsChanged => Refresh::ROWS,
    }
}

/// 按统一顺序把状态模型写入界面属性与模型。
fn refresh_ui(ui: &AppWindow, inner: &Arc<Mutex<Inner>>, refresh: Refresh) {
    if refresh.contains(Refresh::THEME) {
        apply_theme(ui);
    }
    if refresh.contains(Refresh::ISSUES) {
        ui.set_issues_text(issues_text(inner));
    }
    if refresh.contains(Refresh::SETTINGS) {
        refresh_settings(ui, inner);
    }
    if refresh.contains(Refresh::ROWS) {
        refresh_rows(ui, inner);
    }
    if refresh.contains(Refresh::TASKS) {
        refresh_tasks(ui, inner);
    }
    if refresh.contains(Refresh::FLOWS) {
        refresh_flows(ui, inner);
    }
    if refresh.contains(Refresh::HEALTH) {
        refresh_health(ui, inner);
    }
    if refresh.contains(Refresh::DIALOG) {
        refresh_dialog(ui, inner);
    }
    if refresh.contains(Refresh::CUSTOM_PROBE) {
        sync_custom_probe(ui, inner);
    }
    if refresh.contains(Refresh::LOGS) {
        refresh_logs(ui, inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::{HashMap, HashSet};

    use dtc_core::registry::ToolRegistry;
    use dtc_core::settings::Settings;
    use dtc_core::tasks::{TaskSnapshot, TaskStatus};
    use dtc_core::version_cache::LatestVersions;

    use crate::state::Inner;

    fn empty_inner() -> Arc<Mutex<Inner>> {
        Arc::new(Mutex::new(Inner {
            registry: ToolRegistry::default(),
            settings: Settings::default(),
            infos: Vec::new(),
            tasks: Vec::new(),
            selected_task: None,
            pending: None,
            pending_uninstall: None,
            cache_size: 0,
            columns: 2,
            flows: Vec::new(),
            selected_flow: None,
            pending_flow_delete: None,
            pending_flow_run: None,
            pending_flow_input: None,
            pending_flow_import: None,
            flow_notice: String::new(),
            flows_expanded: false,
            home_collapsed: HashSet::new(),
            install_collapsed: HashSet::new(),
            search_text: String::new(),
            installed_only: false,
            sort_by_name: false,
            icons: HashMap::new(),
            icons_requested: HashSet::new(),
            latest_versions: LatestVersions::new(),
            dialog_generation: 0,
            retry: HashMap::new(),
            health_issues: Vec::new(),
            health_summary: String::new(),
            health_notice: String::new(),
            health_running: false,
            logs_visible: false,
            log_lines: Vec::new(),
            logs_notice: String::new(),
        }))
    }

    fn task_snapshot(id: &str, status: TaskStatus) -> TaskSnapshot {
        TaskSnapshot {
            id: id.to_string(),
            title: id.to_string(),
            status,
            progress: None,
            message: String::new(),
            logs: Vec::new(),
            error_kind: None,
        }
    }

    #[test]
    fn refresh_mask_reports_selected_regions() {
        let combined = Refresh::ROWS.union(Refresh::TASKS);
        assert!(combined.contains(Refresh::ROWS));
        assert!(combined.contains(Refresh::TASKS));
        assert!(!combined.contains(Refresh::SETTINGS));
        assert!(Refresh::FULL.contains(Refresh::DIALOG));
        assert!(Refresh::FULL.contains(Refresh::THEME));
        assert!(Refresh::NONE.is_empty());
    }

    #[test]
    fn reduces_list_state_events() {
        let inner = empty_inner();

        let refresh = apply_event(&inner, AppEvent::SearchChanged("  node ".to_string()));
        assert!(refresh.contains(Refresh::ROWS));
        assert_eq!(inner.lock().unwrap().search_text, "node");

        apply_event(&inner, AppEvent::ToggleFlows);
        apply_event(&inner, AppEvent::ToggleInstalledOnly(true));
        apply_event(&inner, AppEvent::ToggleSortByName(true));
        {
            let state = inner.lock().unwrap();
            assert!(state.flows_expanded);
            assert!(state.installed_only);
            assert!(state.sort_by_name);
        }

        // 列数不变时无需刷新界面。
        let narrow = apply_event(&inner, AppEvent::ViewportResized(360.0));
        assert!(narrow.contains(Refresh::ROWS));
        assert_eq!(inner.lock().unwrap().columns, 1);
        assert!(apply_event(&inner, AppEvent::ViewportResized(360.0)).is_empty());
    }

    #[test]
    fn reduces_health_events() {
        let inner = empty_inner();

        let refresh = apply_event(&inner, AppEvent::HealthStarted);
        assert!(refresh.contains(Refresh::HEALTH));
        assert!(inner.lock().unwrap().health_running);
        // 体检进行中重复触发不会再次下发刷新。
        assert!(apply_event(&inner, AppEvent::HealthStarted).is_empty());

        let refresh = apply_event(
            &inner,
            AppEvent::HealthFinished {
                summary: "发现 1 个问题".to_string(),
                issues: Vec::new(),
                notice: Some("已修复".to_string()),
            },
        );
        assert!(refresh.contains(Refresh::HEALTH));
        let state = inner.lock().unwrap();
        assert!(!state.health_running);
        assert_eq!(state.health_summary, "发现 1 个问题");
        assert_eq!(state.health_notice, "已修复");
    }

    #[test]
    fn reduces_task_events_and_clears_finished() {
        let inner = empty_inner();

        let refresh = apply_event(
            &inner,
            AppEvent::TaskUpdated(task_snapshot("node", TaskStatus::Running)),
        );
        assert!(!refresh.contains(Refresh::ROWS));
        assert!(refresh.contains(Refresh::TASKS));
        apply_event(
            &inner,
            AppEvent::TaskUpdated(task_snapshot("python", TaskStatus::Succeeded)),
        );
        assert_eq!(inner.lock().unwrap().tasks.len(), 2);

        apply_event(&inner, AppEvent::TasksCleared);
        let state = inner.lock().unwrap();
        assert_eq!(state.tasks.len(), 1);
        assert_eq!(state.tasks[0].id, "node");
    }
}
