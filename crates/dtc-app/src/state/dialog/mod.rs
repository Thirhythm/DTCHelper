//! 安装对话框：打开、镜像/包源/选项交互与共享辅助。

mod confirm;
mod form;
mod versions;

use super::*;
pub(super) use form::*;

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
                    manager_index: 0,
                    custom_url: String::new(),
                    custom_version_source: inner
                        .settings
                        .custom_version_source(tool_id)
                        .unwrap_or_default()
                        .to_string(),
                    custom_error: String::new(),
                    custom_probe: String::new(),
                    custom_probe_error: false,
                    custom_probe_request: 0,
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
        self.dispatch(AppEvent::DialogChanged);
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
        self.dispatch(AppEvent::DialogChanged);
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
            self.dispatch(AppEvent::DialogChanged);
        }
        self.probe_custom_mirror(Duration::ZERO);
    }

    /// 安装对话框选择包管理器（默认 npm / pnpm / uv / pipx 等可选）。
    pub(super) fn select_dialog_manager(&self, label: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            let (tool_id, scope_index) = match inner.pending.as_ref() {
                Some(pending) => (pending.tool_id.clone(), pending.scope_index),
                None => return,
            };
            let Some(tool) = inner.registry.by_id(&tool_id).cloned() else {
                return;
            };
            let scope = inner
                .pending
                .as_ref()
                .and_then(|pending| pending.scopes.get(scope_index).copied())
                .unwrap_or(InstallScope::User);
            let labels = dialog_manager_labels(&dialog_manager_choices(&tool, scope));
            if let Some(index) = labels.iter().position(|item| item == label) {
                if let Some(pending) = inner.pending.as_mut() {
                    pending.manager_index = index;
                }
            }
        }
        self.dispatch(AppEvent::DialogChanged);
    }

    /// 异步探测自定义镜像地址是否可达；`delay` 用于输入防抖。
    pub(super) fn probe_custom_mirror(&self, delay: Duration) {
        let plan = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            let Some(pending) = inner.pending.as_mut() else {
                return;
            };
            pending.custom_probe_request = pending.custom_probe_request.wrapping_add(1);
            let request = pending.custom_probe_request;
            if !pending.is_custom_mirror() || !is_valid_http_url(&pending.custom_url) {
                pending.custom_probe.clear();
                pending.custom_probe_error = false;
                None
            } else {
                let tool_id = pending.tool_id.clone();
                let base_url = pending.custom_url.trim().to_string();
                let generation = pending.generation;
                pending.custom_probe = "检测中…".to_string();
                pending.custom_probe_error = false;
                Some((tool_id, base_url, generation, request))
            }
        };
        self.dispatch(AppEvent::CustomProbeChanged);
        let Some((tool_id, base_url, generation, request)) = plan else {
            return;
        };
        let target = {
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            let Some(tool) = inner.registry.by_id(&tool_id) else {
                return;
            };
            dtc_core::version::mirror_probe_url(tool, &base_url).unwrap_or(base_url)
        };

        let app = self.clone();
        self.runtime.spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            {
                let Ok(inner) = app.inner.lock() else {
                    return;
                };
                let Some(pending) = inner.pending.as_ref() else {
                    return;
                };
                if pending.generation != generation || pending.custom_probe_request != request {
                    return;
                }
            }
            let result = match app.download_client() {
                Ok(downloads) => downloads.probe(&target, Duration::from_secs(6)).await,
                Err(error) => Err(error),
            };
            let (message, is_error) = match result {
                Ok(status) if (200..400).contains(&status) => {
                    (format!("地址可达（HTTP {status}）"), false)
                }
                Ok(status) => (format!("地址不可用（HTTP {status}）"), true),
                Err(error) => (format!("无法连接：{error}"), true),
            };
            app.emit(AppEvent::CustomProbeFinished {
                generation,
                request,
                message,
                is_error,
            });
        });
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
        self.dispatch(AppEvent::DialogChanged);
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
        self.dispatch(AppEvent::DialogChanged);
    }

    pub(super) fn set_dependency_enabled(&self, index: i32, checked: bool) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                if let Some(dependency) = pending.dependencies.get_mut(index.max(0) as usize) {
                    dependency.enabled = checked;
                }
            }
        }
        self.dispatch(AppEvent::DialogChanged);
    }

    pub(super) fn set_dependency_version(&self, index: i32, label: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                if let Some(dependency) = pending.dependencies.get_mut(index.max(0) as usize) {
                    dependency.version_index = version_label_index(label, &dependency.versions);
                }
            }
        }
        self.dispatch(AppEvent::DialogChanged);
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
        self.dispatch(AppEvent::DialogChanged);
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
        self.dispatch(AppEvent::DialogChanged);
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
        self.dispatch(AppEvent::DialogChanged);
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

/// 指定范围内可由安装对话框切换的包管理器列表（默认管理器在首位）。
pub(super) fn dialog_manager_choices(
    tool: &ToolDefinition,
    scope: InstallScope,
) -> Vec<ManagerKind> {
    let Some(action) = tool.install_for(scope) else {
        return Vec::new();
    };
    if action.mode != InstallMode::Manager {
        return Vec::new();
    }
    let Some(base) = action.manager_kind() else {
        return Vec::new();
    };
    if !base.is_package_manager() {
        return Vec::new();
    }
    dtc_core::package_manager::manager_choices(base)
}

pub(super) fn dialog_manager_labels(choices: &[ManagerKind]) -> Vec<String> {
    choices
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            if index == 0 {
                format!("{}（默认）", kind.as_str())
            } else {
                format!("{}（可选）", kind.as_str())
            }
        })
        .collect()
}

pub(super) fn is_valid_http_url(url: &str) -> bool {
    let value = url.trim();
    value.starts_with("http://") || value.starts_with("https://")
}
