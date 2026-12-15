//! 界面状态：注册表加载、检测、安装/卸载任务与模型刷新。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dtc_core::detection::{DetectCallback, ToolchainInfo, ToolDetector, ToolchainState};
use dtc_core::flow::{self, FlowConfig, FlowEngine};
use dtc_core::install::{InstallRequest, InstallService};
use dtc_core::models::{Category, InstallMode, InstallScope, PackageSource, ToolDefinition};
use dtc_core::registry::ToolRegistry;
use dtc_core::settings::Settings;
use dtc_core::tasks::{TaskError, TaskQueue, TaskSnapshot, TaskStatus};
use dtc_core::uninstall::{UninstallRequest, UninstallService};
use dtc_core::version::{VersionEntry, VersionResolver};
use dtc_core::win::download::DownloadClient;
use dtc_core::win::paths::DataPaths;
use dtc_core::win::path_utils;
use dtc_ui::{
    AppWindow, DependencyRow, FlowRow, FlowStepRow, ListRow, LogRowUI, TaskRowUI, ToolRow,
};
use slint::{ModelRc, SharedString, VecModel, Weak};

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
    custom_url: String,
    custom_error: String,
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

/// 一次确认产生的安装步骤：依赖 → 编辑器 → 主工具，按顺序执行。
struct InstallStep {
    tool: ToolDefinition,
    scope: InstallScope,
    mirror_id: String,
    version: Option<String>,
    download_url: Option<String>,
    package_source: Option<PackageSource>,
    extensions: Vec<String>,
    addons: Vec<String>,
    create_desktop_shortcut: bool,
    editor: Option<ToolDefinition>,
    editor_extensions: Vec<String>,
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
    flow_notice: String,
    flows_expanded: bool,
    home_collapsed: HashSet<String>,
    install_collapsed: HashSet<String>,
    /// 工具品牌图标 SVG 字节（磁盘缓存或网络下载结果）。
    icons: HashMap<String, Vec<u8>>,
    /// 安装对话框代次，避免上一次打开对话框的异步结果污染新对话框。
    dialog_generation: u64,
}


#[derive(Clone)]
pub struct App {
    ui: Ui,
    runtime: tokio::runtime::Handle,
    inner: Arc<Mutex<Inner>>,
    queue: Arc<TaskQueue>,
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
            flow_notice: String::new(),
            flows_expanded: false,
            home_collapsed: HashSet::new(),
            install_collapsed: HashSet::new(),
            icons: HashMap::new(),
            dialog_generation: 0,
        }));

        let sink_inner = inner.clone();
        let sink_ui = ui.clone();
        let sink: dtc_core::tasks::EventSink = Arc::new(move |snapshot: TaskSnapshot| {
            if let Ok(mut inner) = sink_inner.lock() {
                match inner
                    .tasks
                    .iter_mut()
                    .find(|item| item.id == snapshot.id)
                {
                    Some(item) => *item = snapshot.clone(),
                    None => inner.tasks.push(snapshot.clone()),
                }
            }
            let inner = sink_inner.clone();
            let ui = sink_ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    refresh_tasks(&ui, &inner);
                    refresh_rows(&ui, &inner);
                }
            });
        });

        Self {
            ui,
            runtime,
            inner,
            queue: Arc::new(TaskQueue::new(Some(sink))),
        }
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
            load_cached_icons(&mut inner);
        }
        self.bind_callbacks();
        if let Some(ui) = self.ui.upgrade() {
            let width = ui.get_viewport_width();
            if width > 0.0 {
                self.sync_columns(width);
            }
        }
        self.refresh_all_sync();
        self.begin_detection();
        self.load_icons();
    }

    /// 为还没有缓存的工具下载品牌图标，完成后增量刷新首页与安装页。
    fn load_icons(&self) {
        let jobs: Vec<(String, String, PathBuf)> = {
            let inner = match self.inner.lock() {
                Ok(inner) => inner,
                Err(_) => return,
            };
            inner
                .registry
                .tools()
                .iter()
                .filter(|tool| !inner.icons.contains_key(&tool.id))
                .filter(|tool| {
                    tool.icon_asset.starts_with("http://")
                        || tool.icon_asset.starts_with("https://")
                })
                .map(|tool| {
                    (
                        tool.id.clone(),
                        tool.icon_asset.clone(),
                        icon_cache_path(&tool.id),
                    )
                })
                .collect()
        };
        if jobs.is_empty() {
            return;
        }

        let client = match DownloadClient::new() {
            Ok(client) => Arc::new(client),
            Err(_) => return,
        };
        let app = self.clone();
        self.runtime.spawn(async move {
            // 分批下载，避免 56 个图标同时占用连接。
            let mut batch = Vec::new();
            for (id, url, path) in jobs {
                let client = client.clone();
                batch.push(tokio::spawn(async move {
                    let bytes = client.get_bytes(&url, Duration::from_secs(8)).await.ok()?;
                    if bytes.is_empty() {
                        return None;
                    }
                    if let Some(parent) = path.parent() {
                        let _ = tokio::fs::create_dir_all(parent).await;
                        let _ = tokio::fs::write(&path, &bytes).await;
                    }
                    Some((id, bytes))
                }));
                if batch.len() >= 4 {
                    for handle in batch.drain(..) {
                        if let Ok(Some((id, bytes))) = handle.await {
                            app.insert_icon(id, bytes);
                        }
                    }
                }
            }
            for handle in batch {
                if let Ok(Some((id, bytes))) = handle.await {
                    app.insert_icon(id, bytes);
                }
            }
        });
    }

    fn insert_icon(&self, id: String, bytes: Vec<u8>) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.icons.insert(id.clone(), bytes);
        }
        let inner = self.inner.clone();
        let ui = self.ui.clone();
        let _ = slint::invoke_from_event_loop(move || {
            ICON_CACHE.with(|cache| {
                cache.borrow_mut().remove(&id);
            });
            if let Some(ui) = ui.upgrade() {
                refresh_rows(&ui, &inner);
            }
        });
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
            app.sync_columns(ui.get_viewport_width());
        });

        let app = self.clone();
        ui.on_open_install_page(move || {
            if let Some(ui) = app.ui.upgrade() {
                ui.set_page(1);
            }
        });

        let app = self.clone();
        ui.on_install_requested(move |id| app.open_install_dialog(id.as_str()));

        let app = self.clone();
        ui.on_open_directory(move |id| app.open_directory(id.as_str()));

        let app = self.clone();
        ui.on_uninstall_requested(move |id| app.open_uninstall_confirm(id.as_str()));

        let app = self.clone();
        ui.on_dialog_cancel(move || {
            if let Some(ui) = app.ui.upgrade() {
                ui.set_dialog_visible(false);
            }
            if let Ok(mut inner) = app.inner.lock() {
                inner.pending = None;
            }
        });

        let app = self.clone();
        ui.on_dialog_confirm(move || app.confirm_install());

        let app = self.clone();
        ui.on_dialog_previous(move || app.change_dialog_step(-1));

        let app = self.clone();
        ui.on_dialog_next(move || app.change_dialog_step(1));

        let app = self.clone();
        ui.on_dialog_select_scope(move |index| {
            if let Ok(mut inner) = app.inner.lock() {
                if let Some(pending) = inner.pending.as_mut() {
                    pending.scope_index = index.max(0) as usize;
                }
            }
            app.refresh_dialog();
        });

        let app = self.clone();
        ui.on_dialog_select_version(move |label| {
            if let Ok(mut inner) = app.inner.lock() {
                if let Some(pending) = inner.pending.as_mut() {
                    pending.version_index = version_label_index(&label, &pending.versions);
                }
            }
            app.refresh_dialog();
        });

        let app = self.clone();
        ui.on_dialog_reload_versions(move || app.reload_dialog_versions());

        let app = self.clone();
        ui.on_dialog_select_mirror(move |label| app.select_dialog_mirror(label.as_str()));

        let app = self.clone();
        ui.on_dialog_select_package(move |label| app.select_dialog_package(label.as_str()));

        let app = self.clone();
        ui.on_dialog_custom_url_edited(move |value| {
            if let Ok(mut inner) = app.inner.lock() {
                if let Some(pending) = inner.pending.as_mut() {
                    pending.custom_url = value.to_string();
                }
            }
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
        ui.on_dialog_toggle_addon(move |index, checked| {
            app.set_dialog_flag(index, checked, true)
        });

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
            }
        });

        let app = self.clone();
        ui.on_confirm_accept(move || app.confirm_accept());

        let app = self.clone();
        ui.on_cancel_task(move |id| app.cancel_task(id.as_str()));

        let app = self.clone();
        ui.on_select_task(move |id| {
            if let Ok(mut inner) = app.inner.lock() {
                inner.selected_task = Some(id.to_string());
            }
            if let Some(ui) = app.ui.upgrade() {
                refresh_tasks(&ui, &app.inner);
            }
        });

        let app = self.clone();
        ui.on_clear_finished(move || {
            if let Ok(mut inner) = app.inner.lock() {
                inner.tasks.retain(|task| {
                    matches!(
                        task.status,
                        TaskStatus::Queued | TaskStatus::Running
                    )
                });
            }
            if let Some(ui) = app.ui.upgrade() {
                refresh_tasks(&ui, &app.inner);
            }
        });

        let app = self.clone();
        ui.on_set_auto_clear(move |enabled| {
            app.update_settings(|settings| settings.auto_clear_download_cache = enabled);
        });

        let app = self.clone();
        ui.on_clear_cache(move || {
            let _ = DataPaths::clear_downloads_cache();
            if let Ok(mut inner) = app.inner.lock() {
                inner.cache_size = 0;
            }
            if let Some(ui) = app.ui.upgrade() {
                refresh_settings(&ui, &app.inner);
            }
        });

        let app = self.clone();
        ui.on_open_path(move |path| app.open_directory_path(&path));

        let app = self.clone();
        ui.on_toggle_category(move |scope, title| app.toggle_category(scope, title.as_str()));

        let app = self.clone();
        ui.on_toggle_flows(move || {
            if let Ok(mut inner) = app.inner.lock() {
                inner.flows_expanded = !inner.flows_expanded;
            }
            if let Some(ui) = app.ui.upgrade() {
                refresh_rows(&ui, &app.inner);
            }
        });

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
    }

    fn update_settings(&self, change: impl FnOnce(&mut Settings)) {
        if let Ok(mut inner) = self.inner.lock() {
            change(&mut inner.settings);
            let _ = inner.settings.save(&DataPaths::settings_file());
        }
        if let Some(ui) = self.ui.upgrade() {
            refresh_settings(&ui, &self.inner);
            refresh_rows(&ui, &self.inner);
        }
    }

    fn refresh_all_sync(&self) {
        if let Some(ui) = self.ui.upgrade() {
            apply_theme(&ui);
            refresh_settings(&ui, &self.inner);
            refresh_rows(&ui, &self.inner);
            refresh_tasks(&ui, &self.inner);
            ui.set_issues_text(issues_text(&self.inner));
            refresh_flows(&ui, &self.inner);
        }
    }

    fn reload(&self) {
        {
            let mut inner = self.inner.lock().expect("状态锁");
            let builtin = assets_dir();
            inner.registry = ToolRegistry::load(&builtin, Some(&DataPaths::tool_configs_dir()));
            inner.infos.clear();
            load_cached_icons(&mut inner);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_issues_text(issues_text(&self.inner));
            refresh_rows(&ui, &self.inner);
        }
        self.begin_detection();
        self.load_icons();
    }

    fn begin_detection(&self) {
        let app = self.clone();
        let ui = self.ui.clone();
        {
            let mut inner = self.inner.lock().expect("状态锁");
            inner.infos.clear();
        }
        if let Some(ui) = ui.upgrade() {
            refresh_rows(&ui, &self.inner);
        }

        self.runtime.spawn(async move {
            let tools: Vec<ToolDefinition> = {
                let inner = app.inner.lock().expect("状态锁");
                inner.registry.tools().to_vec()
            };

            let callback_app = app.clone();
            let callback: DetectCallback = Arc::new(move |info: ToolchainInfo| {
                if let Ok(mut inner) = callback_app.inner.lock() {
                    match inner
                        .infos
                        .iter_mut()
                        .find(|item| item.tool.id == info.tool.id)
                    {
                        Some(item) => *item = info.clone(),
                        None => inner.infos.push(info.clone()),
                    }
                }
                let inner = callback_app.inner.clone();
                let ui = callback_app.ui.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui.upgrade() {
                        refresh_rows(&ui, &inner);
                    }
                });
            });

            let _ = ToolDetector::detect_all(&tools, Some(callback)).await;
            let inner = app.inner.clone();
            let ui = app.ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    refresh_rows(&ui, &inner);
                }
            });
        });
    }

    fn open_install_dialog(&self, tool_id: &str) {
        let (pending, desktop_visible) = {
            let inner = self.inner.lock().expect("状态锁");
            let Some(tool) = inner.registry.by_id(tool_id) else {
                return;
            };
            let scopes = tool.install_scopes();
            if scopes.is_empty() {
                return;
            }

            let mut mirrors: Vec<String> =
                tool.mirrors.iter().map(|item| item.id.clone()).collect();
            let mut mirror_labels: Vec<String> =
                tool.mirrors.iter().map(|item| item.name.clone()).collect();
            let mut mirror_urls: Vec<String> =
                tool.mirrors.iter().map(|item| item.base_url.clone()).collect();
            if tool.has_mirror_choice() {
                mirrors.push("custom".to_string());
                mirror_labels.push("自定义镜像".to_string());
                mirror_urls.push(String::new());
            }
            if mirrors.is_empty() {
                let mirror = tool.default_mirror();
                mirrors.push(mirror.id);
                mirror_labels.push(mirror.name);
                mirror_urls.push(mirror.base_url);
            }
            let default_mirror_id = tool.default_mirror().id;
            let mirror_index = mirrors
                .iter()
                .position(|id| *id == default_mirror_id)
                .unwrap_or(0);

            let mut package_ids: Vec<Option<String>> = Vec::new();
            if !tool.package_sources.is_empty() {
                package_ids.push(None);
                for source in &tool.package_sources {
                    package_ids.push(Some(source.id.clone()));
                }
            }
            let package_index = if inner.settings.configure_mirror_env {
                tool.default_package_source()
                    .and_then(|source| {
                        package_ids
                            .iter()
                            .position(|id| id.as_deref() == Some(source.id.as_str()))
                    })
                    .unwrap_or(0)
            } else {
                0
            };

            let installed: HashSet<String> = inner
                .infos
                .iter()
                .filter(|info| info.is_installed())
                .map(|info| info.tool.id.clone())
                .collect();

            // 未安装的依赖：随主工具一并安装，默认勾选。
            let mut dependencies: Vec<DependencyState> = Vec::new();
            for id in &tool.requires {
                if installed.contains(id) {
                    continue;
                }
                let Some(dependency) = inner.registry.by_id(id) else {
                    continue;
                };
                let extensions = dependency.install_extensions();
                dependencies.push(DependencyState {
                    tool: dependency.clone(),
                    enabled: true,
                    versions: Vec::new(),
                    version_index: 0,
                    loading: dependency.supports_version_input,
                    error: String::new(),
                    extension_ids: extensions.iter().map(|ext| ext.id.clone()).collect(),
                    extension_labels: extensions.iter().map(|ext| ext.name.clone()).collect(),
                    extension_checked: extensions
                        .iter()
                        .map(|ext| ext.default_enabled)
                        .collect(),
                });
            }

            // 可搭配的编辑器：为该工具声明了专属扩展的编辑器。
            let mut editor_options: Vec<EditorOption> = vec![EditorOption {
                tool_id: None,
                label: "不使用编辑器".to_string(),
                extensions: Vec::new(),
            }];
            let mut editor_checked: Vec<Vec<bool>> = vec![Vec::new()];
            for candidate in inner.registry.tools() {
                if !candidate.is_editor() {
                    continue;
                }
                let candidate_extensions = candidate.editor_extensions_for(tool_id);
                if candidate_extensions.is_empty() {
                    continue;
                }
                editor_checked.push(
                    candidate_extensions
                        .iter()
                        .map(|ext| ext.default_enabled)
                        .collect(),
                );
                editor_options.push(EditorOption {
                    tool_id: Some(candidate.id.clone()),
                    label: candidate.name.clone(),
                    extensions: candidate_extensions
                        .iter()
                        .map(|ext| (ext.id.clone(), ext.name.clone(), ext.default_enabled))
                        .collect(),
                });
            }
            // 默认选中第一个已安装的编辑器。
            let editor_index = editor_options
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, option)| {
                    option
                        .tool_id
                        .as_ref()
                        .map(|id| installed.contains(id))
                        .unwrap_or(false)
                })
                .map(|(index, _)| index)
                .unwrap_or(0);

            let extensions = tool.install_extensions();
            let mut steps = vec![DialogStep::Install];
            if tool.has_mirror_choice() || !tool.package_sources.is_empty() {
                steps.push(DialogStep::Mirror);
            }
            if !dependencies.is_empty()
                || editor_options.len() > 1
                || !tool.addons.is_empty()
                || !extensions.is_empty()
            {
                steps.push(DialogStep::Extras);
            }

            let scope_index = scopes
                .iter()
                .position(|scope| *scope == inner.settings.default_scope)
                .unwrap_or(0);
            let desktop_visible = tool
                .shortcut
                .as_ref()
                .map(|shortcut| shortcut.desktop)
                .unwrap_or(false);

            (
                PendingInstall {
                    tool_id: tool_id.to_string(),
                    generation: 0,
                    steps,
                    step_index: 0,
                    scopes,
                    scope_index,
                    mirrors,
                    mirror_labels,
                    mirror_urls,
                    has_mirror_choice: tool.has_mirror_choice(),
                    mirror_index,
                    custom_url: String::new(),
                    custom_error: String::new(),
                    package_ids,
                    package_index,
                    versions: Vec::new(),
                    version_index: 0,
                    versions_loading: tool.supports_version_input,
                    version_error: String::new(),
                    support_version: tool.supports_version_input,
                    addon_ids: tool.addons.iter().map(|addon| addon.id.clone()).collect(),
                    addon_checked: tool
                        .addons
                        .iter()
                        .map(|addon| addon.default_enabled)
                        .collect(),
                    extension_ids: extensions.iter().map(|ext| ext.id.clone()).collect(),
                    extension_checked: extensions
                        .iter()
                        .map(|ext| ext.default_enabled)
                        .collect(),
                    dependencies,
                    editor_options,
                    editor_checked,
                    editor_index,
                    version_request: 0,
                },
                desktop_visible,
            )
        };

        let dependency_count = pending.dependencies.len();
        {
            let mut inner = self.inner.lock().expect("状态锁");
            inner.dialog_generation += 1;
            let generation = inner.dialog_generation;
            let mut pending = pending;
            pending.generation = generation;
            inner.pending = Some(pending);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_dialog_desktop_checked(desktop_visible);
        }
        self.refresh_dialog();
        self.reload_dialog_versions();
        for index in 0..dependency_count {
            self.load_dependency_versions(index);
        }
    }

    /// 按窗口宽度计算每行卡片列数；列数变化时重排列数据。
    fn sync_columns(&self, width: f32) {
        let columns = column_count(width);
        let changed = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            if inner.columns == columns {
                false
            } else {
                inner.columns = columns;
                true
            }
        };
        if !changed {
            return;
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_columns(columns as i32);
            refresh_rows(&ui, &self.inner);
        }
    }

    /// 折叠/展开工具分类；首页与安装页各自记忆折叠状态。
    fn toggle_category(&self, scope: i32, title: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            let set = if scope == 0 {
                &mut inner.home_collapsed
            } else {
                &mut inner.install_collapsed
            };
            if !set.remove(title) {
                set.insert(title.to_string());
            }
        }
        if let Some(ui) = self.ui.upgrade() {
            refresh_rows(&ui, &self.inner);
        }
    }

    /// 切换安装向导步骤；镜像配置步骤会先校验自定义地址。
    fn change_dialog_step(&self, delta: i32) {
        let mut blocked = false;
        if let Ok(mut inner) = self.inner.lock() {
            let Some(pending) = inner.pending.as_mut() else {
                return;
            };
            if delta > 0 && pending.steps.get(pending.step_index) == Some(&DialogStep::Mirror) {
                if pending.is_custom_mirror() && !is_valid_http_url(&pending.custom_url) {
                    pending.custom_error = "请输入合法的 http(s) 镜像地址".to_string();
                    blocked = true;
                }
            } else {
                pending.custom_error.clear();
            }
            if !blocked {
                let next = pending.step_index as i32 + delta;
                let last = pending.steps.len().saturating_sub(1) as i32;
                pending.step_index = next.clamp(0, last) as usize;
            }
        }
        self.refresh_dialog();
    }

    /// 切换下载源；自定义源需要输入地址后再拉取版本列表。
    fn select_dialog_mirror(&self, label: &str) {
        let mut reload = false;
        let mut custom_empty = false;
        if let Ok(mut inner) = self.inner.lock() {
            let Some(pending) = inner.pending.as_mut() else {
                return;
            };
            let Some(index) = pending.mirror_labels.iter().position(|item| item == label) else {
                return;
            };
            pending.mirror_index = index;
            pending.custom_error.clear();
            pending.versions.clear();
            pending.version_index = 0;
            custom_empty = pending.is_custom_mirror() && pending.custom_url.trim().is_empty();
            pending.versions_loading = pending.support_version && !custom_empty;
            reload = true;
        }
        if reload && !custom_empty {
            self.reload_dialog_versions();
        } else {
            self.refresh_dialog();
        }
    }

    fn select_dialog_package(&self, label: &str) {
        let index = {
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            let Some(pending) = inner.pending.as_ref() else {
                return;
            };
            let Some(tool) = inner.registry.by_id(&pending.tool_id) else {
                return;
            };
            if label == "不配置" {
                0
            } else {
                tool.package_sources
                    .iter()
                    .position(|source| source.name == label)
                    .map(|index| index + 1)
                    .unwrap_or(0)
            }
        };
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                pending.package_index = index;
            }
        }
        self.refresh_dialog();
    }

    /// 重新拉取主工具的版本列表；请求序号丢弃过期结果。
    fn reload_dialog_versions(&self) {
        let plan = {
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            let Some(pending) = inner.pending.as_ref() else {
                return;
            };
            if !pending.support_version {
                return;
            }
            let Some(tool) = inner.registry.by_id(&pending.tool_id).cloned() else {
                return;
            };
            let (mirror_id, base_url) = dialog_mirror(pending);
            let custom_empty = pending.is_custom_mirror() && pending.custom_url.trim().is_empty();
            (tool, mirror_id, base_url, custom_empty, pending.generation)
        };
        let (tool, mirror_id, base_url, custom_empty, generation) = plan;

        let request_id = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            let Some(pending) = inner.pending.as_mut() else {
                return;
            };
            if custom_empty {
                pending.versions.clear();
                pending.version_index = 0;
                pending.versions_loading = false;
                pending.version_error.clear();
            } else {
                pending.version_request += 1;
                pending.versions_loading = true;
                pending.version_error.clear();
                pending.version_index = 0;
            }
            pending.version_request
        };
        self.refresh_dialog();
        if custom_empty {
            return;
        }

        let app = self.clone();
        let has_version_list = tool.has_version_list();
        self.runtime.spawn(async move {
            let entries = match DownloadClient::new() {
                Ok(downloads) => {
                    let resolver = VersionResolver::new(&downloads);
                    resolver
                        .list_versions(&tool, &mirror_id, &base_url)
                        .await
                }
                Err(_) => Vec::new(),
            };
            if let Ok(mut inner) = app.inner.lock() {
                if let Some(pending) = inner.pending.as_mut() {
                    if pending.generation == generation
                        && pending.version_request == request_id
                    {
                        pending.versions_loading = false;
                        pending.version_index = 0;
                        pending.version_error = if entries.is_empty() && has_version_list {
                            "无法获取版本列表".to_string()
                        } else {
                            String::new()
                        };
                        pending.versions = entries;
                    }
                }
            }
            let ui_app = app.clone();
            let _ = slint::invoke_from_event_loop(move || ui_app.refresh_dialog());
        });
    }

    /// 拉取依赖工具的版本列表；依赖使用各自的默认下载源。
    fn load_dependency_versions(&self, index: usize) {
        let (tool, generation) = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            let Some(pending) = inner.pending.as_mut() else {
                return;
            };
            let generation = pending.generation;
            let Some(dependency) = pending.dependencies.get_mut(index) else {
                return;
            };
            if !dependency.tool.supports_version_input {
                dependency.loading = false;
                return;
            }
            (dependency.tool.clone(), generation)
        };

        let app = self.clone();
        let has_version_list = tool.has_version_list();
        let mirror = tool.default_mirror();
        self.runtime.spawn(async move {
            let entries = match DownloadClient::new() {
                Ok(downloads) => {
                    let resolver = VersionResolver::new(&downloads);
                    resolver
                        .list_versions(&tool, &mirror.id, &mirror.base_url)
                        .await
                }
                Err(_) => Vec::new(),
            };
            if let Ok(mut inner) = app.inner.lock() {
                if let Some(pending) = inner.pending.as_mut() {
                    if pending.generation != generation {
                        return;
                    }
                    if let Some(dependency) = pending.dependencies.get_mut(index) {
                        dependency.loading = false;
                        dependency.version_index = 0;
                        dependency.error = if entries.is_empty() && has_version_list {
                            "无法获取版本列表".to_string()
                        } else {
                            String::new()
                        };
                        dependency.versions = entries;
                    }
                }
            }
            let ui_app = app.clone();
            let _ = slint::invoke_from_event_loop(move || ui_app.refresh_dialog());
        });
    }

    /// 把待安装状态同步到界面属性与模型。
    fn refresh_dialog(&self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let Ok(inner) = self.inner.lock() else {
            return;
        };
        let Some(pending) = inner.pending.as_ref() else {
            ui.set_dialog_visible(false);
            return;
        };
        let Some(tool) = inner.registry.by_id(&pending.tool_id) else {
            ui.set_dialog_visible(false);
            return;
        };
        let installed: HashSet<String> = inner
            .infos
            .iter()
            .filter(|info| info.is_installed())
            .map(|info| info.tool.id.clone())
            .collect();

        ui.set_dialog_visible(true);
        ui.set_dialog_tool_name(SharedString::from(tool.name.clone()));
        ui.set_dialog_step(pending.step_index as i32);
        ui.set_dialog_step_labels(string_model(
            pending
                .steps
                .iter()
                .map(|step| step.label().to_string())
                .collect(),
        ));

        ui.set_dialog_show_scope(pending.scopes.len() > 1);
        ui.set_dialog_scope_labels(string_model(
            pending
                .scopes
                .iter()
                .map(|scope| method_label(tool, *scope))
                .collect(),
        ));
        ui.set_dialog_scope_index(pending.scope_index as i32);

        ui.set_dialog_allow_version(pending.support_version);
        ui.set_dialog_version_labels(string_model(version_labels(&pending.versions)));
        ui.set_dialog_version_index(pending.version_index as i32);
        ui.set_dialog_versions_loading(pending.versions_loading);
        ui.set_dialog_version_error(SharedString::from(pending.version_error.clone()));
        ui.set_dialog_version_count(SharedString::from(if pending.versions.is_empty() {
            String::new()
        } else {
            format!("共 {} 个版本", pending.versions.len())
        }));

        ui.set_dialog_show_mirror(pending.has_mirror_choice);
        ui.set_dialog_mirror_labels(string_model(pending.mirror_labels.clone()));
        ui.set_dialog_mirror_index(pending.mirror_index as i32);
        ui.set_dialog_custom_visible(pending.is_custom_mirror());
        ui.set_dialog_custom_url(SharedString::from(pending.custom_url.clone()));
        ui.set_dialog_custom_error(SharedString::from(pending.custom_error.clone()));

        ui.set_dialog_package_visible(!tool.package_sources.is_empty());
        let mut package_labels: Vec<String> = Vec::new();
        if !tool.package_sources.is_empty() {
            package_labels.push("不配置".to_string());
            for source in &tool.package_sources {
                package_labels.push(source.name.clone());
            }
        }
        ui.set_dialog_package_labels(string_model(package_labels));
        ui.set_dialog_package_index(pending.package_index as i32);

        ui.set_dialog_dependencies(ModelRc::new(VecModel::from(dependency_rows(pending))));

        ui.set_dialog_addon_labels(string_model(
            tool.addons.iter().map(|addon| addon.name.clone()).collect(),
        ));
        ui.set_dialog_addon_checked(bool_model(pending.addon_checked.clone()));

        let editor_visible = pending.editor_options.len() > 1;
        ui.set_dialog_editor_visible(editor_visible);
        let editor_labels: Vec<String> = pending
            .editor_options
            .iter()
            .map(|option| editor_display_label(option, &installed))
            .collect();
        ui.set_dialog_editor_labels(string_model(editor_labels));
        ui.set_dialog_editor_index(pending.editor_index as i32);

        let editor = pending.editor_options.get(pending.editor_index);
        let editor_installed = editor
            .and_then(|option| option.tool_id.as_ref())
            .map(|id| installed.contains(id))
            .unwrap_or(false);
        let editor_warning = match editor {
            Some(option) if option.tool_id.is_some() && !editor_installed => {
                format!("{} 未安装，将同时安装", option.label)
            }
            _ => String::new(),
        };
        ui.set_dialog_editor_warning(SharedString::from(editor_warning));
        ui.set_dialog_editor_extension_title(SharedString::from(
            editor
                .map(|option| format!("{} 扩展", option.label))
                .unwrap_or_default(),
        ));
        let editor_extension_labels: Vec<String> = editor
            .map(|option| {
                option
                    .extensions
                    .iter()
                    .map(|(_, name, _)| name.clone())
                    .collect()
            })
            .unwrap_or_default();
        ui.set_dialog_editor_extension_labels(string_model(editor_extension_labels));
        let editor_extension_checked: Vec<bool> = pending
            .editor_checked
            .get(pending.editor_index)
            .cloned()
            .unwrap_or_default();
        ui.set_dialog_editor_extension_checked(bool_model(editor_extension_checked));

        ui.set_dialog_extension_title(SharedString::from(if tool.is_editor() {
            "语言包"
        } else {
            "扩展"
        }));
        let extensions = tool.install_extensions();
        ui.set_dialog_extension_labels(string_model(
            extensions.iter().map(|ext| ext.name.clone()).collect(),
        ));
        ui.set_dialog_extension_checked(bool_model(pending.extension_checked.clone()));

        ui.set_dialog_desktop_visible(
            tool.shortcut
                .as_ref()
                .map(|shortcut| shortcut.desktop)
                .unwrap_or(false),
        );
    }

    fn set_dialog_flag(&self, index: i32, checked: bool, addon: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                let values = if addon {
                    &mut pending.addon_checked
                } else {
                    &mut pending.extension_checked
                };
                if let Some(slot) = values.get_mut(index.max(0) as usize) {
                    *slot = checked;
                }
            }
        }
        self.refresh_dialog();
    }

    fn set_dependency_enabled(&self, index: i32, checked: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                if let Some(dependency) = pending.dependencies.get_mut(index.max(0) as usize) {
                    dependency.enabled = checked;
                }
            }
        }
        self.refresh_dialog();
    }

    fn set_dependency_version(&self, index: i32, label: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                if let Some(dependency) = pending.dependencies.get_mut(index.max(0) as usize) {
                    dependency.version_index = version_label_index(label, &dependency.versions);
                }
            }
        }
        self.refresh_dialog();
    }

    fn set_dependency_extension(&self, dependency: i32, extension: i32, checked: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                if let Some(dependency) = pending.dependencies.get_mut(dependency.max(0) as usize) {
                    if let Some(slot) = dependency
                        .extension_checked
                        .get_mut(extension.max(0) as usize)
                    {
                        *slot = checked;
                    }
                }
            }
        }
        self.refresh_dialog();
    }

    fn select_dialog_editor(&self, label: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            let installed: HashSet<String> = inner
                .infos
                .iter()
                .filter(|info| info.is_installed())
                .map(|info| info.tool.id.clone())
                .collect();
            if let Some(pending) = inner.pending.as_mut() {
                let index = pending
                    .editor_options
                    .iter()
                    .position(|option| editor_display_label(option, &installed) == label);
                if let Some(index) = index {
                    pending.editor_index = index;
                }
            }
        }
        self.refresh_dialog();
    }

    fn set_dialog_editor_extension(&self, index: i32, checked: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                let editor = pending.editor_index;
                if let Some(values) = pending.editor_checked.get_mut(editor) {
                    if let Some(slot) = values.get_mut(index.max(0) as usize) {
                        *slot = checked;
                    }
                }
            }
        }
        self.refresh_dialog();
    }
    fn confirm_install(&self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let custom_url = ui.get_dialog_custom_url().to_string();
        let desktop = ui.get_dialog_desktop_checked();

        // 同步自定义地址并做校验；无效时回到镜像配置步骤。
        let invalid_custom = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            let Some(pending) = inner.pending.as_mut() else {
                return;
            };
            pending.custom_url = custom_url;
            pending.is_custom_mirror() && !is_valid_http_url(&pending.custom_url)
        };
        if invalid_custom {
            if let Ok(mut inner) = self.inner.lock() {
                if let Some(pending) = inner.pending.as_mut() {
                    pending.custom_error = "请输入合法的 http(s) 镜像地址".to_string();
                    if let Some(index) = pending
                        .steps
                        .iter()
                        .position(|step| *step == DialogStep::Mirror)
                    {
                        pending.step_index = index;
                    }
                }
            }
            self.refresh_dialog();
            return;
        }

        let (steps, save_scope, save_sources) = {
            let inner = self.inner.lock().expect("状态锁");
            let Some(pending) = inner.pending.as_ref() else {
                return;
            };
            let Some(tool) = inner.registry.by_id(&pending.tool_id) else {
                return;
            };

            let scope = pending
                .scopes
                .get(pending.scope_index)
                .copied()
                .unwrap_or(InstallScope::User);
            let (mirror_id, _) = dialog_mirror(pending);
            let package_id = pending
                .package_ids
                .get(pending.package_index)
                .cloned()
                .flatten();
            let package_source: Option<PackageSource> = package_id.and_then(|id| {
                tool.package_sources
                    .iter()
                    .find(|source| source.id == id)
                    .cloned()
            });
            // 主工具无软件源时沿用全局开关，决定依赖与编辑器是否配置镜像。
            let configure_sources = package_source.is_some()
                || (tool.package_sources.is_empty() && inner.settings.configure_mirror_env);

            let mut steps: Vec<InstallStep> = Vec::new();

            // 1. 未安装的依赖先入队，保证主工具安装时依赖已就绪。
            for dependency in &pending.dependencies {
                if !dependency.enabled {
                    continue;
                }
                let version_entry = selected_version(&dependency.versions, dependency.version_index);
                let scopes = dependency.tool.install_scopes();
                let dependency_scope = if scopes.is_empty() || scopes.contains(&scope) {
                    scope
                } else {
                    scopes[0]
                };
                steps.push(InstallStep {
                    tool: dependency.tool.clone(),
                    scope: dependency_scope,
                    mirror_id: dependency.tool.default_mirror().id,
                    version: version_entry.map(|entry| entry.version.clone()),
                    download_url: version_entry.and_then(|entry| entry.download_url.clone()),
                    package_source: if configure_sources {
                        dependency.tool.default_package_source().cloned()
                    } else {
                        None
                    },
                    extensions: dependency
                        .extension_ids
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| {
                            dependency
                                .extension_checked
                                .get(*index)
                                .copied()
                                .unwrap_or(false)
                        })
                        .map(|(_, id)| id.clone())
                        .collect(),
                    addons: Vec::new(),
                    create_desktop_shortcut: false,
                    editor: None,
                    editor_extensions: Vec::new(),
                });
            }

            // 2. 选中的编辑器未安装时先安装，随后在主工具安装完成后装入语言扩展。
            let editor_index = pending
                .editor_index
                .min(pending.editor_options.len().saturating_sub(1));
            let editor_tool = pending
                .editor_options
                .get(editor_index)
                .and_then(|option| option.tool_id.as_ref())
                .and_then(|id| inner.registry.by_id(id))
                .cloned();
            let editor_extensions: Vec<String> = pending
                .editor_options
                .get(editor_index)
                .map(|option| {
                    option
                        .extensions
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| {
                            pending
                                .editor_checked
                                .get(editor_index)
                                .and_then(|flags| flags.get(*index))
                                .copied()
                                .unwrap_or(false)
                        })
                        .map(|(_, (id, _, _))| id.clone())
                        .collect()
                })
                .unwrap_or_default();
            if let Some(editor) = &editor_tool {
                let installed = inner
                    .infos
                    .iter()
                    .any(|info| info.tool.id == editor.id && info.is_installed());
                if !installed {
                    let scopes = editor.install_scopes();
                    let editor_scope = if scopes.is_empty() || scopes.contains(&scope) {
                        scope
                    } else {
                        scopes[0]
                    };
                    steps.push(InstallStep {
                        tool: editor.clone(),
                        scope: editor_scope,
                        mirror_id: editor.default_mirror().id,
                        version: None,
                        download_url: None,
                        package_source: if configure_sources {
                            editor.default_package_source().cloned()
                        } else {
                            None
                        },
                        extensions: editor.default_extension_ids(),
                        addons: Vec::new(),
                        create_desktop_shortcut: editor
                            .shortcut
                            .as_ref()
                            .map(|shortcut| shortcut.desktop)
                            .unwrap_or(false),
                        editor: None,
                        editor_extensions: Vec::new(),
                    });
                }
            }

            // 3. 主工具。
            let extensions: Vec<String> = pending
                .extension_ids
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    pending
                        .extension_checked
                        .get(*index)
                        .copied()
                        .unwrap_or(false)
                })
                .map(|(_, id)| id.clone())
                .collect();
            let addons: Vec<String> = pending
                .addon_ids
                .iter()
                .enumerate()
                .filter(|(index, _)| pending.addon_checked.get(*index).copied().unwrap_or(false))
                .map(|(_, id)| id.clone())
                .collect();
            let version_entry = selected_version(&pending.versions, pending.version_index);
            steps.push(InstallStep {
                tool: tool.clone(),
                scope,
                mirror_id,
                version: version_entry.map(|entry| entry.version.clone()),
                download_url: version_entry.and_then(|entry| entry.download_url.clone()),
                package_source: package_source.clone(),
                extensions,
                addons,
                create_desktop_shortcut: desktop,
                editor: editor_tool,
                editor_extensions,
            });

            // 仅多种安装范围的工具才覆盖用户默认范围。
            let save_scope = if pending.scopes.len() > 1 {
                Some(scope)
            } else {
                None
            };
            let save_sources = if !tool.package_sources.is_empty() {
                Some(package_source.is_some())
            } else {
                None
            };
            (steps, save_scope, save_sources)
        };

        ui.set_dialog_visible(false);
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(scope) = save_scope {
                inner.settings.default_scope = scope;
            }
            if let Some(value) = save_sources {
                inner.settings.configure_mirror_env = value;
            }
            let _ = inner.settings.save(&DataPaths::settings_file());
            inner.pending = None;
        }
        refresh_settings(&ui, &self.inner);

        self.spawn_install_steps(steps);
    }

    /// 按顺序执行一次确认产生的安装步骤（依赖 → 编辑器 → 主工具）。
    fn spawn_install_steps(&self, steps: Vec<InstallStep>) {
        if steps.is_empty() {
            return;
        }
        let app = self.clone();
        self.runtime.spawn(async move {
            let auto_clear = app
                .inner
                .lock()
                .map(|inner| inner.settings.auto_clear_download_cache)
                .unwrap_or(false);

            for step in steps {
                let InstallStep {
                    tool,
                    scope,
                    mirror_id,
                    version,
                    download_url,
                    package_source,
                    extensions,
                    addons,
                    create_desktop_shortcut,
                    editor,
                    editor_extensions,
                } = step;
                let inner = app.inner.clone();
                let title = format!("安装 {}（{}）", tool.name, scope_name(scope));
                let task_tool = tool.clone();

                let (_status, _snapshot) = app
                    .queue
                    .run(&tool.id, &title, move |context| async move {
                        let downloads = DownloadClient::new()
                            .map_err(|error| TaskError::failed(error.to_string()))?;
                        let request = InstallRequest {
                            tool: &task_tool,
                            scope,
                            mirror_id,
                            version,
                            download_url,
                            package_source,
                            extensions,
                            editor: editor.as_ref(),
                            editor_extensions,
                            addons,
                            create_desktop_shortcut,
                        };
                        let installed =
                            InstallService::install(&downloads, request, &context).await?;

                        if let Ok(mut inner) = inner.lock() {
                            inner.settings.record_install(
                                &task_tool.id,
                                scope,
                                Some(&installed),
                            );
                            let _ = inner.settings.save(&DataPaths::settings_file());
                        }

                        let info = ToolDetector::detect(&task_tool).await;
                        if let Ok(mut inner) = inner.lock() {
                            match inner
                                .infos
                                .iter_mut()
                                .find(|item| item.tool.id == task_tool.id)
                            {
                                Some(item) => *item = info,
                                None => inner.infos.push(info),
                            }
                        }
                        Ok(())
                    })
                    .await;

                // 每步结束即刷新，依赖安装结果先于主工具显示。
                let inner = app.inner.clone();
                let ui = app.ui.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = ui.upgrade() {
                        refresh_rows(&ui, &inner);
                        refresh_tasks(&ui, &inner);
                        refresh_settings(&ui, &inner);
                    }
                });
            }

            if auto_clear {
                let _ = DataPaths::clear_downloads_cache();
            }
            if let Ok(mut inner) = app.inner.lock() {
                inner.cache_size = DataPaths::downloads_cache_size();
            }

            let inner = app.inner.clone();
            let ui = app.ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    refresh_rows(&ui, &inner);
                    refresh_tasks(&ui, &inner);
                    refresh_settings(&ui, &inner);
                }
            });
        });
    }

    fn confirm_accept(&self) {
        let pending_flow = self
            .inner
            .lock()
            .ok()
            .and_then(|mut inner| inner.pending_flow_delete.take());
        if let Some(id) = pending_flow {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_confirm_visible(false);
            }
            self.delete_flow_by_id(&id);
            return;
        }
        self.confirm_uninstall();
    }

    fn select_flow(&self, id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.selected_flow = Some(id.to_string());
            inner.flow_notice.clear();
        }
        if let Some(ui) = self.ui.upgrade() {
            refresh_flows(&ui, &self.inner);
        }
    }

    fn selected_flow(&self) -> Option<FlowConfig> {
        let inner = self.inner.lock().ok()?;
        let id = inner
            .selected_flow
            .clone()
            .or_else(|| inner.flows.first().map(|flow| flow.id.clone()))?;
        inner.flows.iter().find(|flow| flow.id == id).cloned()
    }

    fn run_selected_flow(&self) {
        let Some(flow) = self.selected_flow() else {
            return;
        };
        if !flow.is_valid() {
            return;
        }
        let tools: Vec<ToolDefinition> = match self.inner.lock() {
            Ok(inner) => inner.registry.tools().to_vec(),
            Err(_) => return,
        };

        let app = self.clone();
        let flow_for_task = flow.clone();
        let title = format!("流程：{}", flow.name);
        let task_id = format!("flow:{}", flow.id);
        self.runtime.spawn(async move {
            let (_status, _snapshot) = app
                .queue
                .run(&task_id, &title, move |context| async move {
                    let downloads = DownloadClient::new()
                        .map_err(|error| TaskError::failed(error.to_string()))?;
                    let engine = FlowEngine::new(&downloads, &tools);
                    engine.run(&flow_for_task, &context).await
                })
                .await;

            let inner = app.inner.clone();
            let ui = app.ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    refresh_tasks(&ui, &inner);
                }
            });
        });
    }

    fn import_flow(&self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("YAML 流程文件", &["yaml", "yml"])
            .pick_file()
        else {
            return;
        };

        match flow::import_flow(&path, &DataPaths::flows_dir()) {
            Ok(flow) => {
                if let Ok(mut inner) = self.inner.lock() {
                    inner.flow_notice.clear();
                    inner.selected_flow = Some(flow.id);
                }
                self.reload_flows();
            }
            Err(error) => {
                if let Ok(mut inner) = self.inner.lock() {
                    inner.flow_notice = error;
                }
                if let Some(ui) = self.ui.upgrade() {
                    refresh_flows(&ui, &self.inner);
                }
            }
        }
    }

    fn request_delete_flow(&self) {
        let Some(flow) = self.selected_flow() else {
            return;
        };
        if flow.builtin {
            return;
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_flow_delete = Some(flow.id.clone());
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_confirm_title(SharedString::from(format!("删除「{}」？", flow.name)));
            ui.set_confirm_text(SharedString::from("流程文件将被删除。"));
            ui.set_confirm_visible(true);
        }
    }

    fn delete_flow_by_id(&self, id: &str) {
        let flow = match self.inner.lock() {
            Ok(inner) => inner.flows.iter().find(|flow| flow.id == id).cloned(),
            Err(_) => None,
        };
        if let Some(flow) = flow {
            if let Err(error) = flow::delete_flow(&flow) {
                if let Ok(mut inner) = self.inner.lock() {
                    inner.flow_notice = error;
                }
            }
        }
        if let Ok(mut inner) = self.inner.lock() {
            if inner.selected_flow.as_deref() == Some(id) {
                inner.selected_flow = None;
            }
        }
        self.reload_flows();
    }

    fn reload_flows(&self) {
        let flows = flow::load_flows(&DataPaths::flows_dir());
        if let Ok(mut inner) = self.inner.lock() {
            inner.flows = flows;
            let selected_exists = inner
                .selected_flow
                .as_ref()
                .map(|id| inner.flows.iter().any(|flow| &flow.id == id))
                .unwrap_or(false);
            if !selected_exists {
                inner.selected_flow = None;
            }
        }
        if let Some(ui) = self.ui.upgrade() {
            refresh_flows(&ui, &self.inner);
        }
    }

    fn open_uninstall_confirm(&self, tool_id: &str) {
        let (name, text, scope, version) = {
            let inner = self.inner.lock().expect("状态锁");
            let Some(record) = inner.settings.install_of(tool_id) else {
                return;
            };
            let Some(tool) = inner.registry.by_id(tool_id) else {
                return;
            };
            let version_text = record
                .version
                .as_deref()
                .map(|item| format!(" v{item}"))
                .unwrap_or_default();
            (
                tool.name.clone(),
                format!(
                    "将删除本应用安装的 {}{}（{}），并清理相关的 PATH 与环境变量。",
                    tool.name,
                    version_text,
                    record.scope.label()
                ),
                record.scope,
                record.version.clone(),
            )
        };

        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_uninstall = Some((tool_id.to_string(), scope, version));
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_confirm_title(SharedString::from(format!("卸载 {name}")));
            ui.set_confirm_text(SharedString::from(text));
            ui.set_confirm_visible(true);
        }
    }

    fn confirm_uninstall(&self) {
        let pending = {
            let inner = self.inner.lock().expect("状态锁");
            inner.pending_uninstall.clone()
        };
        let Some((tool_id, scope, version)) = pending else {
            return;
        };
        let tool = {
            let inner = self.inner.lock().expect("状态锁");
            match inner.registry.by_id(&tool_id) {
                Some(tool) => tool.clone(),
                None => return,
            }
        };

        if let Some(ui) = self.ui.upgrade() {
            ui.set_confirm_visible(false);
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_uninstall = None;
        }

        let app = self.clone();
        self.runtime.spawn(async move {
            let inner = app.inner.clone();
            let title = format!("卸载 {}（{}）", tool.name, scope_name(scope));
            let tool_for_task = tool.clone();

            let (_status, _snapshot) = app
                .queue
                .run(&format!("{}-uninstall", tool.id), &title, move |context| async move {
                    UninstallService::uninstall(
                        UninstallRequest {
                            tool: &tool_for_task,
                            scope,
                            version: version.clone(),
                        },
                        &context,
                    )
                    .await?;

                    let info = ToolDetector::detect(&tool_for_task).await;
                    if let Ok(mut inner) = inner.lock() {
                        inner.settings.remove_install(&tool_for_task.id);
                        let _ = inner.settings.save(&DataPaths::settings_file());
                        match inner
                            .infos
                            .iter_mut()
                            .find(|item| item.tool.id == tool_for_task.id)
                        {
                            Some(item) => *item = info,
                            None => inner.infos.push(info),
                        }
                    }
                    Ok(())
                })
                .await;

            let inner = app.inner.clone();
            let ui = app.ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    refresh_rows(&ui, &inner);
                    refresh_tasks(&ui, &inner);
                }
            });
        });
    }

    fn cancel_task(&self, id: &str) {
        self.queue.cancel(id);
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

fn apply_theme(ui: &AppWindow) {
    let dark = dtc_core::win::theme::is_dark_mode();
    ui.set_dark_mode(dark);
}

fn issues_text(inner: &Arc<Mutex<Inner>>) -> SharedString {
    let Ok(inner) = inner.lock() else {
        return SharedString::default();
    };
    if inner.registry.issues().is_empty() {
        return SharedString::default();
    }
    SharedString::from(format!(
        "{} 个工具链配置无效，已跳过",
        inner.registry.issues().len()
    ))
}

fn refresh_settings(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };
    ui.set_auto_clear_cache(inner.settings.auto_clear_download_cache);
    ui.set_cache_text(SharedString::from(cache_text(inner.cache_size)));
    ui.set_root_path(SharedString::from(path_text(DataPaths::root())));
    ui.set_config_path(SharedString::from(path_text(DataPaths::tool_configs_dir())));
    ui.set_flows_path(SharedString::from(path_text(DataPaths::flows_dir())));
    ui.set_downloads_path(SharedString::from(path_text(DataPaths::downloads_dir())));
    ui.set_toolchains_path(SharedString::from(path_text(DataPaths::toolchains_dir())));
}

fn cache_text(size: u64) -> String {
    if size == 0 {
        "缓存为空".to_string()
    } else {
        format!("已占用 {}", dtc_core::install::format_bytes(size))
    }
}

fn path_text(path: PathBuf) -> String {
    path.to_string_lossy().to_string()
}

fn refresh_rows(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };
    let install_rows = build_rows(&inner, false);
    let home_rows = build_rows(&inner, true);
    ui.set_home_empty(home_rows.is_empty());
    ui.set_home_rows(ModelRc::new(VecModel::from(home_rows)));
    ui.set_install_rows(ModelRc::new(VecModel::from(install_rows)));
}

fn build_rows(inner: &Inner, only_installed: bool) -> Vec<ListRow> {
    let mut rows: Vec<ListRow> = Vec::new();
    let collapsed = if only_installed {
        &inner.home_collapsed
    } else {
        &inner.install_collapsed
    };

    // 按类别固定顺序聚合全部工具：配置文件里的 order 可能让同类工具分散在列表中。
    for category in Category::ALL {
        let tools: Vec<(&ToolDefinition, Option<&dtc_core::settings::InstallRecord>)> = inner
            .registry
            .tools()
            .iter()
            .filter(|tool| tool.category == category)
            .filter_map(|tool| {
                let record = inner.settings.install_of(&tool.id);
                if only_installed && record.is_none() {
                    None
                } else {
                    Some((tool, record))
                }
            })
            .collect();
        if tools.is_empty() {
            continue;
        }

        let label = category.label().to_string();
        let expanded = !collapsed.contains(&label);
        rows.push(ListRow {
            kind: 0,
            title: SharedString::from(label),
            count: tools.len() as i32,
            tools: no_tools(),
            expanded,
        });
        if !expanded {
            continue;
        }

        // 每行卡片数随窗口宽度变化，按当前列数切块。
        let columns = inner.columns.max(1);
        let tool_rows: Vec<ToolRow> = tools
            .into_iter()
            .map(|(tool, record)| tool_row(tool, inner, record))
            .collect();
        for chunk in tool_rows.chunks(columns) {
            rows.push(ListRow {
                kind: 1,
                title: SharedString::default(),
                count: 0,
                tools: ModelRc::new(VecModel::from(chunk.to_vec())),
                expanded: true,
            });
        }
    }

    // 安装页底部内嵌自定义流程区，与 Flutter 版安装页结构一致。
    if !only_installed {
        rows.push(ListRow {
            kind: 2,
            title: SharedString::from("自定义流程"),
            count: 0,
            tools: no_tools(),
            expanded: inner.flows_expanded,
        });
        if inner.flows_expanded {
            rows.push(ListRow {
                kind: 3,
                title: SharedString::default(),
                count: 0,
                tools: no_tools(),
                expanded: true,
            });
        }
    }

    rows
}

fn no_tools() -> ModelRc<ToolRow> {
    ModelRc::new(VecModel::from(Vec::new()))
}

/// 侧边栏 176px + 内容区左右内边距 24px * 2；卡片最小宽度 320px，最多 4 列。
fn column_count(width: f32) -> usize {
    const CHROME_WIDTH: f32 = 176.0 + 48.0;
    const MIN_CARD_WIDTH: f32 = 320.0;
    let available = width - CHROME_WIDTH;
    if available < MIN_CARD_WIDTH {
        return 1;
    }
    ((available / MIN_CARD_WIDTH) as usize).clamp(1, 4)
}

fn tool_row(
    tool: &ToolDefinition,
    inner: &Inner,
    record: Option<&dtc_core::settings::InstallRecord>,
) -> ToolRow {
    let info = inner.infos.iter().find(|item| item.tool.id == tool.id);
    let checking = info.is_none();
    let installed = info.map(|item| item.is_installed()).unwrap_or(false);
    let outdated = info
        .map(|item| item.state == ToolchainState::Outdated)
        .unwrap_or(false);
    let state = if checking {
        3
    } else if outdated {
        2
    } else if installed {
        1
    } else {
        0
    };
    let version = info
        .and_then(|item| item.version.clone())
        .or_else(|| record.and_then(|item| item.version.clone()))
        .unwrap_or_default();
    let path = info
        .and_then(|item| item.executable_path.clone())
        .unwrap_or_default();
    let source = info
        .and_then(|item| item.source.clone())
        .unwrap_or_default();
    let message = info
        .and_then(|item| item.message.clone())
        .unwrap_or_default();

    let icon = inner
        .icons
        .get(&tool.id)
        .and_then(|bytes| icon_image(&tool.id, bytes));
    let has_icon = icon.is_some();

    let active_task = inner.tasks.iter().find(|task| {
        task.id == tool.id
            && matches!(task.status, TaskStatus::Queued | TaskStatus::Running)
    });

    ToolRow {
        id: SharedString::from(tool.id.clone()),
        name: SharedString::from(tool.name.clone()),
        state,
        version: SharedString::from(version),
        source: SharedString::from(source),
        path: SharedString::from(path),
        message: SharedString::from(message),
        installed,
        outdated,
        can_uninstall: record.is_some(),
        checking,
        active: active_task.is_some(),
        progress: active_task
            .and_then(|task| task.progress)
            .unwrap_or(0.0) as f32,
        task_message: active_task
            .map(|task| SharedString::from(task.message.clone()))
            .unwrap_or_default(),
        icon: icon.unwrap_or_default(),
        has_icon,
    }
}

/// 界面线程内按工具 id 惰性解码 SVG 图标。
fn icon_image(id: &str, bytes: &[u8]) -> Option<slint::Image> {
    ICON_CACHE.with(|cache| {
        if let Some(cached) = cache.borrow().get(id) {
            return cached.clone();
        }
        let image = slint::Image::load_from_svg_data(bytes).ok();
        cache.borrow_mut().insert(id.to_string(), image.clone());
        image
    })
}

fn refresh_tasks(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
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

fn status_code(status: TaskStatus) -> i32 {
    match status {
        TaskStatus::Queued => 0,
        TaskStatus::Running => 1,
        TaskStatus::Succeeded => 2,
        TaskStatus::Failed => 3,
        TaskStatus::Canceled => 4,
    }
}

fn string_model(values: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        values
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

fn bool_model(values: Vec<bool>) -> ModelRc<bool> {
    ModelRc::new(VecModel::from(values))
}

fn empty_string_model() -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(Vec::<SharedString>::new()))
}

impl PendingInstall {
    /// 当前下载源是否为“自定义镜像”（下拉最后一项）。
    fn is_custom_mirror(&self) -> bool {
        self.has_mirror_choice && self.mirror_index + 1 == self.mirrors.len()
    }
}

fn dialog_mirror(pending: &PendingInstall) -> (String, String) {
    if pending.is_custom_mirror() {
        ("custom".to_string(), pending.custom_url.trim().to_string())
    } else {
        (
            pending
                .mirrors
                .get(pending.mirror_index)
                .cloned()
                .unwrap_or_default(),
            pending
                .mirror_urls
                .get(pending.mirror_index)
                .cloned()
                .unwrap_or_default(),
        )
    }
}

/// 版本下标 0 表示最新版本。
fn selected_version(versions: &[VersionEntry], index: usize) -> Option<&VersionEntry> {
    index.checked_sub(1).and_then(|value| versions.get(value))
}

fn version_labels(versions: &[VersionEntry]) -> Vec<String> {
    let mut labels = vec!["最新版本".to_string()];
    labels.extend(versions.iter().map(|entry| entry.version.clone()));
    labels
}

fn version_label_index(label: &str, versions: &[VersionEntry]) -> usize {
    versions
        .iter()
        .position(|entry| entry.version == label)
        .map(|index| index + 1)
        .unwrap_or(0)
}

fn scope_name(scope: InstallScope) -> &'static str {
    match scope {
        InstallScope::User => "User",
        InstallScope::System => "System",
    }
}

/// 安装方式展示名：按实际安装模式命名，多种范围同模式时追加范围以便区分。
fn method_label(tool: &ToolDefinition, scope: InstallScope) -> String {
    let mode = tool.install_for(scope).map(|action| action.mode);
    let base = match mode {
        Some(InstallMode::Portable) => "便携式",
        Some(InstallMode::Installer) => "安装器",
        Some(InstallMode::Manager) => "包管理器",
        None => scope_name(scope),
    };
    let same_mode = tool
        .install_scopes()
        .iter()
        .filter(|item| tool.install_for(**item).map(|action| action.mode) == mode)
        .count();
    if same_mode > 1 {
        format!("{base}（{}）", scope_name(scope))
    } else {
        base.to_string()
    }
}

fn editor_display_label(option: &EditorOption, installed: &HashSet<String>) -> String {
    match &option.tool_id {
        Some(id) if !installed.contains(id) => format!("{}（未安装）", option.label),
        _ => option.label.clone(),
    }
}

/// 依赖区展平为扁平行，避免 Slint 嵌套模型。
fn dependency_rows(pending: &PendingInstall) -> Vec<DependencyRow> {
    let mut rows: Vec<DependencyRow> = Vec::new();
    for (index, dependency) in pending.dependencies.iter().enumerate() {
        rows.push(DependencyRow {
            kind: 0,
            dep_index: index as i32,
            ext_index: -1,
            label: SharedString::from(dependency.tool.name.clone()),
            checked: dependency.enabled,
            version_labels: empty_string_model(),
            version_index: 0,
            loading: false,
        });
        if !dependency.enabled {
            continue;
        }

        rows.push(DependencyRow {
            kind: 1,
            dep_index: index as i32,
            ext_index: -1,
            label: SharedString::from(format!("{} 版本", dependency.tool.name)),
            checked: false,
            version_labels: empty_string_model(),
            version_index: 0,
            loading: dependency.loading,
        });

        if dependency.tool.supports_version_input {
            rows.push(DependencyRow {
                kind: 2,
                dep_index: index as i32,
                ext_index: -1,
                label: SharedString::default(),
                checked: false,
                version_labels: string_model(version_labels(&dependency.versions)),
                version_index: dependency.version_index as i32,
                loading: false,
            });
            if !dependency.loading && !dependency.error.is_empty() {
                rows.push(DependencyRow {
                    kind: 3,
                    dep_index: index as i32,
                    ext_index: -1,
                    label: SharedString::from(dependency.error.clone()),
                    checked: false,
                    version_labels: empty_string_model(),
                    version_index: 0,
                    loading: false,
                });
            }
        }

        if !dependency.extension_labels.is_empty() {
            rows.push(DependencyRow {
                kind: 4,
                dep_index: index as i32,
                ext_index: -1,
                label: SharedString::from(format!("{} 扩展", dependency.tool.name)),
                checked: false,
                version_labels: empty_string_model(),
                version_index: 0,
                loading: false,
            });
            for (ext_index, label) in dependency.extension_labels.iter().enumerate() {
                rows.push(DependencyRow {
                    kind: 5,
                    dep_index: index as i32,
                    ext_index: ext_index as i32,
                    label: SharedString::from(label.clone()),
                    checked: dependency
                        .extension_checked
                        .get(ext_index)
                        .copied()
                        .unwrap_or(false),
                    version_labels: empty_string_model(),
                    version_index: 0,
                    loading: false,
                });
            }
        }
    }
    rows
}

fn is_valid_http_url(url: &str) -> bool {
    let value = url.trim();
    value.starts_with("http://") || value.starts_with("https://")
}

fn icon_cache_path(tool_id: &str) -> PathBuf {
    DataPaths::icons_dir().join(format!("{tool_id}.svg"))
}

/// 启动时读取磁盘上的图标缓存，避免首屏等待网络。
fn load_cached_icons(inner: &mut Inner) {
    inner.icons.clear();
    let ids: Vec<String> = inner
        .registry
        .tools()
        .iter()
        .map(|tool| tool.id.clone())
        .collect();
    for id in ids {
        if let Ok(bytes) = std::fs::read(icon_cache_path(&id)) {
            if !bytes.is_empty() {
                inner.icons.insert(id, bytes);
            }
        }
    }
}

fn refresh_flows(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };

    let rows: Vec<FlowRow> = inner
        .flows
        .iter()
        .map(|flow| FlowRow {
            id: SharedString::from(flow.id.clone()),
            name: SharedString::from(flow.name.clone()),
            steps: flow.steps.len() as i32,
            has_error: flow.has_errors(),
            builtin: flow.builtin,
        })
        .collect();
    ui.set_flows(ModelRc::new(VecModel::from(rows)));
    ui.set_flow_notice(SharedString::from(inner.flow_notice.clone()));

    let selected = inner
        .selected_flow
        .clone()
        .or_else(|| inner.flows.first().map(|flow| flow.id.clone()));
    ui.set_selected_flow_id(SharedString::from(selected.clone().unwrap_or_default()));

    let flow = selected.and_then(|id| inner.flows.iter().find(|flow| flow.id == id));
    match flow {
        Some(flow) => {
            ui.set_selected_flow_name(SharedString::from(flow.name.clone()));
            ui.set_flow_runnable(flow.is_valid());
            ui.set_flow_deletable(!flow.builtin);
            let issues: Vec<&str> = flow
                .issues
                .iter()
                .filter(|issue| issue.is_error)
                .map(|issue| issue.message.as_str())
                .collect();
            ui.set_flow_issues(SharedString::from(issues.join("\n")));
            let steps: Vec<FlowStepRow> = flow
                .steps
                .iter()
                .enumerate()
                .map(|(index, step)| FlowStepRow {
                    index: index as i32,
                    name: SharedString::from(step.name.clone()),
                    summary: SharedString::from(step.summary()),
                    kind: SharedString::from(step.kind.to_uppercase()),
                })
                .collect();
            ui.set_flow_steps(ModelRc::new(VecModel::from(steps)));
        }
        None => {
            ui.set_selected_flow_name(SharedString::default());
            ui.set_flow_runnable(false);
            ui.set_flow_deletable(false);
            ui.set_flow_issues(SharedString::default());
            ui.set_flow_steps(ModelRc::new(VecModel::from(Vec::<FlowStepRow>::new())));
        }
    }
}
