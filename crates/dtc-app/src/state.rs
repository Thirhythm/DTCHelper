//! 界面状态：注册表加载、检测、安装/卸载任务与模型刷新。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dtc_core::detection::{DetectCallback, ToolDetector, ToolchainInfo, ToolchainState};
use dtc_core::flow::{self, FlowConfig, FlowEngine};
use dtc_core::health::{HealthIssue, HealthLevel};
use dtc_core::install::{InstallRequest, InstallService};
use dtc_core::models::{
    Category, InstallMode, InstallScope, ManagerKind, PackageSource, ToolDefinition,
};
use dtc_core::registry::ToolRegistry;
use dtc_core::settings::Settings;
use dtc_core::tasks::{RecommendedAction, TaskError, TaskQueue, TaskSnapshot, TaskStatus};
use dtc_core::uninstall::{UninstallRequest, UninstallService};
use dtc_core::version::VersionDigest;
use dtc_core::version::VersionEntry;
use dtc_core::version_cache::{LatestVersions, VersionCache, VersionListCache};
use dtc_core::win::download::{DownloadClient, DownloadError};
use dtc_core::win::path_utils;
use dtc_core::win::paths::DataPaths;
use dtc_ui::{
    AppWindow, DependencyRow, FlowRow, FlowStepRow, HealthRow, ListRow, LogRowUI, TaskRowUI,
    ToolRow,
};
use slint::{ModelRc, SharedString, VecModel, Weak};

mod dialog;
mod events;
mod flows;
mod health;
mod icons;
mod logs;
mod tasks;
mod uninstall;
mod versions;
mod view;

use dialog::*;
use events::*;
use flows::*;
use health::*;
use icons::*;
use logs::*;
use tasks::*;
use view::*;

type Ui = Weak<AppWindow>;

thread_local! {
    /// 界面线程内的品牌图标缓存；SVG 字节到达后按工具 id 惰性解码。
    static ICON_CACHE: RefCell<HashMap<String, Option<slint::Image>>> = RefCell::new(HashMap::new());
}

#[derive(Clone)]
struct EditorOption {
    /// 为空表示“不使用编辑器”。
    tool_id: Option<String>,
    label: String,
    /// 该编辑器针对当前工具的扩展：标识、展示名、默认勾选。
    extensions: Vec<(String, String, bool)>,
}

/// 随主工具一并安装的依赖：版本列表与扩展勾选。
struct DependencyState {
    tool: ToolDefinition,
    enabled: bool,
    versions: Vec<VersionEntry>,
    /// 0 表示最新版本。
    version_index: usize,
    loading: bool,
    error: String,
    extension_ids: Vec<String>,
    extension_labels: Vec<String>,
    extension_checked: Vec<bool>,
}

/// 安装对话框的步骤；无对应内容的步骤不会出现在向导里。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogStep {
    Install,
    Mirror,
    Extras,
}

impl DialogStep {
    fn label(self) -> &'static str {
        match self {
            Self::Install => "安装配置",
            Self::Mirror => "镜像配置",
            Self::Extras => "扩展选项",
        }
    }
}

struct PendingInstall {
    tool_id: String,
    /// 对话框代次：异步版本结果只回写到同一代次的计划。
    generation: u64,
    steps: Vec<DialogStep>,
    step_index: usize,
    scopes: Vec<InstallScope>,
    scope_index: usize,
    mirrors: Vec<String>,
    mirror_labels: Vec<String>,
    mirror_urls: Vec<String>,
    has_mirror_choice: bool,
    mirror_index: usize,
    /// 安装对话框中选择的包管理器下标（0 为 YAML 默认管理器）。
    manager_index: usize,
    custom_url: String,
    /// 自定义镜像单独使用的版本来源地址（为空沿用 `custom_url`）。
    custom_version_source: String,
    custom_error: String,
    custom_probe: String,
    custom_probe_error: bool,
    /// 自定义地址探测请求序号，用于丢弃过期结果。
    custom_probe_request: u64,
    package_ids: Vec<Option<String>>,
    package_index: usize,
    versions: Vec<VersionEntry>,
    version_index: usize,
    versions_loading: bool,
    version_error: String,
    support_version: bool,
    addon_ids: Vec<String>,
    addon_checked: Vec<bool>,
    extension_ids: Vec<String>,
    extension_checked: Vec<bool>,
    dependencies: Vec<DependencyState>,
    /// 可选编辑器；第一项恒为“不使用编辑器”。
    editor_options: Vec<EditorOption>,
    /// 每个编辑器选项的扩展勾选状态。
    editor_checked: Vec<Vec<bool>>,
    editor_index: usize,
    /// 版本列表请求序号，用于丢弃过期结果。
    version_request: u64,
}

/// 等待用户填写的流程交互变量。
#[derive(Clone)]
struct PendingFlowInput {
    flow_id: String,
    names: Vec<String>,
    labels: Vec<String>,
    values: Vec<String>,
    placeholders: Vec<String>,
    required: Vec<bool>,
    notice: String,
}

/// 一次确认产生的安装步骤：依赖 → 编辑器 → 主工具，按顺序执行。
#[derive(Clone)]
struct InstallStep {
    tool: ToolDefinition,
    scope: InstallScope,
    mirror_id: String,
    mirror_url: Option<String>,
    version_base_url: Option<String>,
    manager: Option<ManagerKind>,
    version: Option<String>,
    download_url: Option<String>,
    download_digests: Vec<VersionDigest>,
    package_source: Option<PackageSource>,
    extensions: Vec<String>,
    addons: Vec<String>,
    create_desktop_shortcut: bool,
    editor: Option<ToolDefinition>,
    editor_extensions: Vec<String>,
}

/// 失败任务的再次执行方式，保留在内存中供任务中心重试。
#[derive(Clone)]
enum RetryAction {
    Install(Box<InstallStep>),
    Flow(String, Vec<(String, String)>),
    Uninstall {
        tool_id: String,
        scope: InstallScope,
        version: Option<String>,
    },
}

struct Inner {
    registry: ToolRegistry,
    settings: Settings,
    infos: Vec<ToolchainInfo>,
    tasks: Vec<TaskSnapshot>,
    selected_task: Option<String>,
    pending: Option<PendingInstall>,
    pending_uninstall: Option<(String, InstallScope, Option<String>)>,
    cache_size: u64,
    /// 工具卡片每行列数，随窗口宽度变化。
    columns: usize,
    flows: Vec<FlowConfig>,
    selected_flow: Option<String>,
    pending_flow_delete: Option<String>,
    /// 等待确认后运行的流程 id（运行前预览）。
    pending_flow_run: Option<(String, Vec<(String, String)>)>,
    /// 等待用户填写的流程交互变量。
    pending_flow_input: Option<PendingFlowInput>,
    /// 等待确认后导入的流程文件。
    pending_flow_import: Option<PathBuf>,
    flow_notice: String,
    flows_expanded: bool,
    home_collapsed: HashSet<String>,
    install_collapsed: HashSet<String>,
    /// 工具列表搜索关键词（名称 / 标识 / 描述 / 分类）。
    search_text: String,
    /// 安装页只显示本机已安装的工具。
    installed_only: bool,
    /// 工具按名称排序；关闭时保持配置顺序。
    sort_by_name: bool,
    /// 工具品牌图标 SVG 字节（磁盘缓存或网络下载结果）。
    icons: HashMap<String, Vec<u8>>,
    /// 已排队或尝试过下载图标的工具 id，避免重复请求。
    icons_requested: HashSet<String>,
    /// 在线最新版本（工具 id → 版本号），缺失时检测回退静态 fallback。
    latest_versions: LatestVersions,
    /// 安装对话框代次，避免上一次打开对话框的异步结果污染新对话框。
    dialog_generation: u64,
    /// 任务 id → 重试方式。
    retry: HashMap<String, RetryAction>,
    /// 环境体检结果与状态。
    health_issues: Vec<HealthIssue>,
    health_summary: String,
    health_notice: String,
    health_running: bool,
    /// 应用内日志查看器是否显示。
    logs_visible: bool,
    log_lines: Vec<String>,
    logs_notice: String,
}

#[derive(Clone)]
pub struct App {
    ui: Ui,
    runtime: tokio::runtime::Handle,
    inner: Arc<Mutex<Inner>>,
    queue: Arc<TaskQueue>,
    version_cache: VersionCache,
    version_list_cache: VersionListCache,
    /// 共享的下载客户端，避免每次版本列表/探测请求都新建连接池。
    downloads: Arc<Mutex<Option<Arc<DownloadClient>>>>,
    /// 安装页版本列表预取是否正在运行。
    prefetch_running: Arc<AtomicBool>,
}

impl App {
    pub fn new(ui: Ui, runtime: tokio::runtime::Handle) -> Self {
        let inner = Arc::new(Mutex::new(Inner {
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
        }));

        let sink_inner = inner.clone();
        let sink_ui = ui.clone();
        let sink: dtc_core::tasks::EventSink = Arc::new(move |snapshot: TaskSnapshot| {
            emit_event(&sink_ui, &sink_inner, AppEvent::TaskUpdated(snapshot));
        });

        Self {
            ui,
            runtime,
            inner,
            queue: Arc::new(TaskQueue::new(Some(sink))),
            version_cache: VersionCache::default_cache(),
            version_list_cache: VersionListCache::default_cache(),
            downloads: Arc::new(Mutex::new(None)),
            prefetch_running: Arc::new(AtomicBool::new(false)),
        }
    }

    fn download_client(&self) -> Result<Arc<DownloadClient>, DownloadError> {
        let policy = self
            .inner
            .lock()
            .map(|inner| inner.settings.download_retry_policy())
            .unwrap_or_default();
        let mut slot = self
            .downloads
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(client) = slot.as_ref() {
            client.set_retry_policy(policy);
            return Ok(client.clone());
        }
        let client = Arc::new(DownloadClient::new()?);
        client.set_retry_policy(policy);
        *slot = Some(client.clone());
        Ok(client)
    }

    /// 加载配置与设置，绑定回调，然后开始检测。
    pub fn start(&self) {
        {
            let mut inner = self.inner.lock().expect("状态锁");
            let builtin = assets_dir();
            inner.registry = ToolRegistry::load(&builtin, Some(&DataPaths::tool_configs_dir()));
            inner.settings = Settings::load_default();
            inner.cache_size = DataPaths::downloads_cache_size();
            inner.infos.clear();
            inner.flows = flow::load_flows(&DataPaths::flows_dir());
            inner.latest_versions = self.version_cache.fresh_latest_map(inner.registry.tools());
            load_cached_icons(&mut inner);
        }
        self.bind_callbacks();
        if let Some(ui) = self.ui.upgrade() {
            let width = ui.get_viewport_width();
            if width > 0.0 {
                self.dispatch(AppEvent::ViewportResized(width));
            }
        }
        self.dispatch(AppEvent::FullRefresh);
        self.begin_health_check();
        self.begin_detection();
    }

    fn bind_callbacks(&self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };

        let app = self.clone();
        ui.on_reload(move || app.reload());

        let app = self.clone();
        ui.on_viewport_resized(move || {
            let Some(ui) = app.ui.upgrade() else {
                return;
            };
            app.dispatch(AppEvent::ViewportResized(ui.get_viewport_width()));
        });

        let app = self.clone();
        ui.on_open_install_page(move || {
            if let Some(ui) = app.ui.upgrade() {
                ui.set_page(1);
            }
            app.prefetch_version_lists();
            app.load_icons(IconScope::All);
        });

        let app = self.clone();
        ui.on_install_page_opened(move || {
            app.prefetch_version_lists();
            app.load_icons(IconScope::All);
        });

        let app = self.clone();
        ui.on_install_requested(move |id| app.open_install_dialog(id.as_str()));

        let app = self.clone();
        ui.on_open_directory(move |id| app.open_directory(id.as_str()));

        let app = self.clone();
        ui.on_uninstall_requested(move |id| app.open_uninstall_confirm(id.as_str()));

        let app = self.clone();
        ui.on_dialog_cancel(move || app.dispatch(AppEvent::DialogClosed));

        let app = self.clone();
        ui.on_dialog_confirm(move || app.confirm_install());

        let app = self.clone();
        ui.on_dialog_previous(move || app.change_dialog_step(-1));

        let app = self.clone();
        ui.on_dialog_next(move || app.change_dialog_step(1));

        let app = self.clone();
        ui.on_dialog_select_scope(move |index| {
            app.dispatch(AppEvent::DialogSelectScope(index.max(0) as usize));
        });

        let app = self.clone();
        ui.on_dialog_select_version(move |label| {
            app.dispatch(AppEvent::DialogSelectVersion(label.to_string()));
        });

        let app = self.clone();
        ui.on_dialog_reload_versions(move || app.refresh_dialog_versions());

        let app = self.clone();
        ui.on_dialog_select_mirror(move |label| app.select_dialog_mirror(label.as_str()));

        let app = self.clone();
        ui.on_dialog_select_manager(move |label| app.select_dialog_manager(label.as_str()));

        let app = self.clone();
        ui.on_dialog_select_package(move |label| app.select_dialog_package(label.as_str()));

        let app = self.clone();
        ui.on_dialog_custom_url_edited(move |value| {
            app.dispatch(AppEvent::DialogCustomUrlEdited(value.to_string()));
            app.probe_custom_mirror(Duration::from_millis(450));
        });

        let app = self.clone();
        ui.on_dialog_custom_version_source_edited(move |value| {
            app.dispatch(AppEvent::DialogCustomVersionSourceEdited(value.to_string()));
            app.reload_dialog_versions();
        });

        let app = self.clone();
        ui.on_dialog_toggle_dependency(move |index, checked| {
            app.set_dependency_enabled(index, checked)
        });

        let app = self.clone();
        ui.on_dialog_select_dependency_version(move |index, label| {
            app.set_dependency_version(index, label.as_str())
        });

        let app = self.clone();
        ui.on_dialog_toggle_dependency_extension(move |dep, ext, checked| {
            app.set_dependency_extension(dep, ext, checked)
        });

        let app = self.clone();
        ui.on_dialog_toggle_addon(move |index, checked| app.set_dialog_flag(index, checked, true));

        let app = self.clone();
        ui.on_dialog_toggle_extension(move |index, checked| {
            app.set_dialog_flag(index, checked, false)
        });

        let app = self.clone();
        ui.on_dialog_select_editor(move |label| app.select_dialog_editor(label.as_str()));

        let app = self.clone();
        ui.on_dialog_toggle_editor_extension(move |index, checked| {
            app.set_dialog_editor_extension(index, checked)
        });

        let app = self.clone();
        ui.on_confirm_cancel(move || {
            if let Some(ui) = app.ui.upgrade() {
                ui.set_confirm_visible(false);
            }
            if let Ok(mut inner) = app.inner.lock() {
                inner.pending_uninstall = None;
                inner.pending_flow_delete = None;
                inner.pending_flow_run = None;
                inner.pending_flow_import = None;
            }
        });

        let app = self.clone();
        ui.on_confirm_accept(move || app.confirm_accept());

        let app = self.clone();
        ui.on_cancel_task(move |id| app.cancel_task(id.as_str()));

        let app = self.clone();
        ui.on_select_task(move |id| app.dispatch(AppEvent::SelectTask(id.to_string())));

        let app = self.clone();
        ui.on_retry_task(move |id, mode| app.retry_task(id.as_str(), mode));

        let app = self.clone();
        ui.on_clear_finished(move || app.dispatch(AppEvent::TasksCleared));

        let app = self.clone();
        ui.on_set_auto_clear(move |enabled| app.dispatch(AppEvent::AutoClearChanged(enabled)));

        let app = self.clone();
        ui.on_set_mirror_order(move |value| {
            let order = parse_mirror_order(value.as_str());
            app.dispatch(AppEvent::MirrorOrderChanged(order));
        });

        let app = self.clone();
        ui.on_set_download_retry(move |retries, delay| {
            app.dispatch(AppEvent::RetrySettingsChanged {
                retries: retries.to_string(),
                delay_ms: delay.to_string(),
            });
        });

        let app = self.clone();
        ui.on_clear_cache(move || app.dispatch(AppEvent::ClearCache));

        let app = self.clone();
        ui.on_open_path(move |path| app.open_directory_path(&path));

        let app = self.clone();
        ui.on_health_check(move || app.begin_health_check());

        let app = self.clone();
        ui.on_health_fix(move |index| app.apply_health_fix(index));

        let app = self.clone();
        ui.on_task_health_check(move || {
            if let Some(ui) = app.ui.upgrade() {
                ui.set_page(2);
            }
            app.begin_health_check();
        });

        let app = self.clone();
        ui.on_task_clear_cache(move || app.dispatch(AppEvent::ClearCache));

        let app = self.clone();
        ui.on_open_logs(move || app.open_logs());

        let app = self.clone();
        ui.on_close_logs(move || app.close_logs());

        let app = self.clone();
        ui.on_refresh_logs(move || app.refresh_logs());

        let app = self.clone();
        ui.on_pack_feedback(move || app.pack_feedback());

        let app = self.clone();
        ui.on_toggle_category(move |scope, title| {
            app.dispatch(AppEvent::ToggleCategory {
                scope,
                title: title.to_string(),
            })
        });

        let app = self.clone();
        ui.on_search_edited(move |value| app.dispatch(AppEvent::SearchChanged(value.to_string())));

        let app = self.clone();
        ui.on_search_cleared(move || {
            if let Some(ui) = app.ui.upgrade() {
                ui.set_search_text(SharedString::default());
            }
            app.dispatch(AppEvent::SearchChanged(String::new()));
        });

        let app = self.clone();
        ui.on_toggle_installed_only(move |checked| {
            app.dispatch(AppEvent::ToggleInstalledOnly(checked))
        });

        let app = self.clone();
        ui.on_toggle_sort_by_name(move |checked| app.dispatch(AppEvent::ToggleSortByName(checked)));

        let app = self.clone();
        ui.on_toggle_flows(move || app.dispatch(AppEvent::ToggleFlows));

        let app = self.clone();
        ui.on_select_flow(move |id| app.select_flow(id.as_str()));

        let app = self.clone();
        ui.on_run_flow(move || app.run_selected_flow());

        let app = self.clone();
        ui.on_import_flow(move || app.import_flow());

        let app = self.clone();
        ui.on_delete_flow(move || app.request_delete_flow());

        let app = self.clone();
        ui.on_open_flows_dir(move || {
            let directory = DataPaths::flows_dir();
            let _ = std::fs::create_dir_all(&directory);
            app.open_directory_path(&directory.display().to_string());
        });

        let app = self.clone();
        ui.on_flow_input_edited(move |index, value| {
            app.set_flow_input_value(index, value.as_str())
        });

        let app = self.clone();
        ui.on_flow_input_confirm(move || app.confirm_flow_inputs());

        let app = self.clone();
        ui.on_flow_input_cancel(move || app.cancel_flow_inputs());
    }

    fn reload(&self) {
        {
            let mut inner = self.inner.lock().expect("状态锁");
            let builtin = assets_dir();
            inner.registry = ToolRegistry::load(&builtin, Some(&DataPaths::tool_configs_dir()));
            inner.infos.clear();
            inner.latest_versions = self.version_cache.fresh_latest_map(inner.registry.tools());
            load_cached_icons(&mut inner);
        }
        self.dispatch(AppEvent::RegistryReloaded);
        self.begin_detection();
    }

    fn begin_detection(&self) {
        let app = self.clone();
        if let Ok(mut inner) = self.inner.lock() {
            inner.infos.clear();
        }
        self.dispatch(AppEvent::RowsChanged);

        self.runtime.spawn(async move {
            let (tools, latest): (Vec<ToolDefinition>, LatestVersions) = {
                let inner = app.inner.lock().expect("状态锁");
                (
                    inner.registry.tools().to_vec(),
                    inner.latest_versions.clone(),
                )
            };

            let callback_app = app.clone();
            let callback: DetectCallback = Arc::new(move |info: ToolchainInfo| {
                callback_app.emit(AppEvent::ToolDetected(info));
            });

            let _ = ToolDetector::detect_all_with_latest(&tools, &latest, Some(callback)).await;
            app.emit(AppEvent::DetectionFinished);
            // 首页只展示已安装工具，先补齐它们的图标；其余图标等进入安装页再下载。
            app.load_icons(IconScope::Installed);
            app.refresh_latest_versions();
        });
    }

    fn open_directory(&self, tool_id: &str) {
        let path = {
            let inner = self.inner.lock().expect("状态锁");
            let info = inner.infos.iter().find(|item| item.tool.id == tool_id);
            match info.and_then(|item| item.executable_path.clone()) {
                Some(executable) => {
                    let toolchains = DataPaths::toolchains_dir();
                    let toolchains_text = toolchains.to_string_lossy().to_string();
                    if path_utils::is_inside(&executable, &toolchains_text) {
                        DataPaths::tool_current_dir(tool_id)
                    } else {
                        PathBuf::from(&executable)
                            .parent()
                            .map(|item| item.to_path_buf())
                            .unwrap_or(toolchains)
                    }
                }
                None => DataPaths::toolchains_dir(),
            }
        };
        self.open_directory_path(&path.to_string_lossy());
    }

    fn open_directory_path(&self, path: &str) {
        let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
    }
}

fn assets_dir() -> PathBuf {
    if let Some(directory) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|item| item.to_path_buf()))
    {
        let candidate = directory.join("assets").join("toolchains");
        if candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("toolchains")
}

/// 解析设置页输入的回退顺序：逗号/分号/空白分隔，忽略大小写去重。
fn parse_mirror_order(value: &str) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    for item in value.split([',', '，', ';', '；', ' ', '\t', '\n']) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if order
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(item))
        {
            continue;
        }
        order.push(item.to_string());
    }
    order
}

/// 解析设置页输入的下载重试设置并规整到合法范围。
fn parse_retry_settings(retries: &str, delay_ms: &str) -> (u32, u64) {
    let retries = retries.trim().parse::<u32>().unwrap_or(3).min(10);
    let delay_ms = delay_ms
        .trim()
        .parse::<u64>()
        .unwrap_or(600)
        .clamp(100, 10_000);
    (retries, delay_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mirror_fallback_order() {
        assert_eq!(
            parse_mirror_order(" official, tuna，tuna ; npmmirror "),
            vec![
                "official".to_string(),
                "tuna".to_string(),
                "npmmirror".to_string()
            ]
        );
        assert!(parse_mirror_order("  ").is_empty());
    }

    #[test]
    fn parses_and_clamps_download_retry_settings() {
        assert_eq!(parse_retry_settings(" 5 ", " 1200 "), (5, 1200));
        assert_eq!(parse_retry_settings("99", "1"), (10, 100));
        assert_eq!(parse_retry_settings("not-a-number", ""), (3, 600));
        assert_eq!(parse_retry_settings("0", "999999"), (0, 10_000));
    }

    #[test]
    fn switches_to_next_mirror() {
        let registry = ToolRegistry::load(&assets_dir(), None);
        let node = registry.by_id("node").expect("应存在 node 配置");

        let index = next_mirror_index(node, "npmmirror", None).expect("应存在下一个镜像");
        assert_eq!(node.mirrors[index].id, "tuna");

        // 自定义镜像没有内置 id，换源时回到第一个内置镜像。
        assert_eq!(
            next_mirror_index(node, "custom", Some("https://example.com/node")),
            Some(0)
        );
    }

    #[test]
    fn search_matches_name_description_and_category() {
        let registry = ToolRegistry::load(&assets_dir(), None);
        let node = registry.by_id("node").expect("应存在 node 配置");

        assert!(tool_matches(node, "node"));
        assert!(tool_matches(node, "javascript"));
        assert!(tool_matches(node, "语言运行时"));
        assert!(!tool_matches(node, "cobol"));
    }

    #[test]
    fn single_mirror_has_no_switch_target() {
        let registry = ToolRegistry::load(&assets_dir(), None);
        let tool = registry
            .tools()
            .iter()
            .find(|tool| tool.mirrors.len() == 1)
            .expect("应存在单镜像工具");
        assert_eq!(next_mirror_index(tool, &tool.mirrors[0].id, None), None);
    }

    fn install_step(tool: &ToolDefinition, scope: InstallScope) -> InstallStep {
        InstallStep {
            tool: tool.clone(),
            scope,
            mirror_id: tool.default_mirror().id,
            mirror_url: None,
            version_base_url: None,
            manager: None,
            version: None,
            download_url: Some("https://example.com/artifact".to_string()),
            download_digests: Vec::new(),
            package_source: None,
            extensions: Vec::new(),
            addons: Vec::new(),
            create_desktop_shortcut: false,
            editor: None,
            editor_extensions: Vec::new(),
        }
    }

    #[test]
    fn elevates_user_install_step_to_system() {
        let registry = ToolRegistry::load(&assets_dir(), None);

        let node = registry.by_id("node").expect("应存在 node 配置");
        let elevated =
            elevated_step(install_step(node, InstallScope::User)).expect("node 应支持提权重试");
        assert_eq!(elevated.scope, InstallScope::System);
        assert!(
            elevated.download_url.is_none(),
            "切换系统级后应丢弃用户级下载地址"
        );
        assert!(
            elevated_step(install_step(node, InstallScope::System)).is_none(),
            "已是系统级时不再提供提权重试"
        );

        let rust = registry.by_id("rust").expect("应存在 rust 配置");
        assert!(
            elevated_step(install_step(rust, InstallScope::User)).is_some(),
            "rustup 管理器支持系统级提权安装"
        );

        let bun = registry.by_id("bun").expect("应存在 bun 配置");
        assert!(
            elevated_step(install_step(bun, InstallScope::User)).is_none(),
            "仅便携式安装的工具不支持提权重试"
        );

        let claude = registry
            .by_id("claude-code")
            .expect("应存在 claude-code 配置");
        assert!(
            elevated_step(install_step(claude, InstallScope::User)).is_none(),
            "npm 全局安装不通过 UAC 提权"
        );
    }

    #[test]
    fn picks_recommended_action_by_error_and_capability() {
        use dtc_core::tasks::ErrorKind;

        assert_eq!(
            resolve_recommended_action(
                ErrorKind::Permission.recommended_action(),
                false,
                true,
                true
            ),
            Some(RecommendedAction::Elevate)
        );
        assert_eq!(
            resolve_recommended_action(
                ErrorKind::Permission.recommended_action(),
                true,
                false,
                true
            ),
            Some(RecommendedAction::Retry),
            "无法提权时应回退为重试"
        );
        assert_eq!(
            resolve_recommended_action(ErrorKind::Network.recommended_action(), true, true, true),
            Some(RecommendedAction::SwitchSource)
        );
        assert_eq!(
            resolve_recommended_action(ErrorKind::Network.recommended_action(), false, true, true),
            Some(RecommendedAction::Retry),
            "没有其他镜像时应回退为重试"
        );
        assert_eq!(
            resolve_recommended_action(RecommendedAction::Retry, true, true, false),
            None,
            "不可重试的任务不应给出推荐操作"
        );
        assert_eq!(
            resolve_recommended_action(RecommendedAction::HealthCheck, false, false, false),
            Some(RecommendedAction::HealthCheck),
            "无重试能力的任务仍应推荐环境体检"
        );
        assert_eq!(
            resolve_recommended_action(RecommendedAction::ClearCache, false, false, false),
            Some(RecommendedAction::ClearCache),
            "无重试能力的任务仍应推荐清理下载缓存"
        );
    }
}
