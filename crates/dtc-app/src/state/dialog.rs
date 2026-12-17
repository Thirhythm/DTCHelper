//! 安装对话框：版本、镜像、依赖与扩展的选择与提交。

use super::*;

impl App {
    pub(super) fn open_install_dialog(&self, tool_id: &str) {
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
            let mut mirror_urls: Vec<String> = tool
                .mirrors
                .iter()
                .map(|item| item.base_url.clone())
                .collect();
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
                    extension_checked: extensions.iter().map(|ext| ext.default_enabled).collect(),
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
                    extension_checked: extensions.iter().map(|ext| ext.default_enabled).collect(),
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

    /// 切换安装向导步骤；镜像配置步骤会先校验自定义地址。
    pub(super) fn change_dialog_step(&self, delta: i32) {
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
    pub(super) fn select_dialog_mirror(&self, label: &str) {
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

    pub(super) fn select_dialog_package(&self, label: &str) {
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
    pub(super) fn reload_dialog_versions(&self) {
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
                    resolver.list_versions(&tool, &mirror_id, &base_url).await
                }
                Err(_) => Vec::new(),
            };
            if let Ok(mut inner) = app.inner.lock() {
                if let Some(pending) = inner.pending.as_mut() {
                    if pending.generation == generation && pending.version_request == request_id {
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
    pub(super) fn load_dependency_versions(&self, index: usize) {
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
    pub(super) fn refresh_dialog(&self) {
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

    pub(super) fn set_dialog_flag(&self, index: i32, checked: bool, addon: bool) {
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

    pub(super) fn set_dependency_enabled(&self, index: i32, checked: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                if let Some(dependency) = pending.dependencies.get_mut(index.max(0) as usize) {
                    dependency.enabled = checked;
                }
            }
        }
        self.refresh_dialog();
    }

    pub(super) fn set_dependency_version(&self, index: i32, label: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                if let Some(dependency) = pending.dependencies.get_mut(index.max(0) as usize) {
                    dependency.version_index = version_label_index(label, &dependency.versions);
                }
            }
        }
        self.refresh_dialog();
    }

    pub(super) fn set_dependency_extension(&self, dependency: i32, extension: i32, checked: bool) {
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

    pub(super) fn select_dialog_editor(&self, label: &str) {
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

    pub(super) fn set_dialog_editor_extension(&self, index: i32, checked: bool) {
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
    pub(super) fn confirm_install(&self) {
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
            let (mirror_id, mirror_base) = dialog_mirror(pending);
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
                let version_entry =
                    selected_version(&dependency.versions, dependency.version_index);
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
                    mirror_url: None,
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
                        mirror_url: None,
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
            let custom_mirror_url = if mirror_id == "custom" {
                Some(mirror_base)
            } else {
                None
            };
            steps.push(InstallStep {
                tool: tool.clone(),
                scope,
                mirror_id,
                mirror_url: custom_mirror_url,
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
    pub(super) fn spawn_install_steps(&self, steps: Vec<InstallStep>) {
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
                if let Ok(mut inner) = app.inner.lock() {
                    inner.retry.insert(
                        step.tool.id.clone(),
                        RetryAction::Install(Box::new(step.clone())),
                    );
                }
                let InstallStep {
                    tool,
                    scope,
                    mirror_id,
                    mirror_url,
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
                        let mirror_order = inner
                            .lock()
                            .map(|inner| inner.settings.mirror_fallback_order.clone())
                            .unwrap_or_default();
                        let request = InstallRequest {
                            tool: &task_tool,
                            scope,
                            mirror_id,
                            mirror_url,
                            mirror_order,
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
                            inner
                                .settings
                                .record_install(&task_tool.id, scope, Some(&installed));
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
}

impl PendingInstall {
    /// 当前下载源是否为“自定义镜像”（下拉最后一项）。
    pub(super) fn is_custom_mirror(&self) -> bool {
        self.has_mirror_choice && self.mirror_index + 1 == self.mirrors.len()
    }
}

pub(super) fn dialog_mirror(pending: &PendingInstall) -> (String, String) {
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
pub(super) fn selected_version(versions: &[VersionEntry], index: usize) -> Option<&VersionEntry> {
    index.checked_sub(1).and_then(|value| versions.get(value))
}

pub(super) fn version_labels(versions: &[VersionEntry]) -> Vec<String> {
    let mut labels = vec!["最新版本".to_string()];
    labels.extend(versions.iter().map(|entry| entry.version.clone()));
    labels
}

pub(super) fn version_label_index(label: &str, versions: &[VersionEntry]) -> usize {
    versions
        .iter()
        .position(|entry| entry.version == label)
        .map(|index| index + 1)
        .unwrap_or(0)
}

pub(super) fn scope_name(scope: InstallScope) -> &'static str {
    match scope {
        InstallScope::User => "User",
        InstallScope::System => "System",
    }
}

/// 安装方式展示名：按实际安装模式命名，多种范围同模式时追加范围以便区分。
pub(super) fn method_label(tool: &ToolDefinition, scope: InstallScope) -> String {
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

pub(super) fn editor_display_label(option: &EditorOption, installed: &HashSet<String>) -> String {
    match &option.tool_id {
        Some(id) if !installed.contains(id) => format!("{}（未安装）", option.label),
        _ => option.label.clone(),
    }
}

/// 依赖区展平为扁平行，避免 Slint 嵌套模型。
pub(super) fn dependency_rows(pending: &PendingInstall) -> Vec<DependencyRow> {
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

pub(super) fn is_valid_http_url(url: &str) -> bool {
    let value = url.trim();
    value.starts_with("http://") || value.starts_with("https://")
}
