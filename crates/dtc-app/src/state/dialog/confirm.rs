//! 安装对话框：确认提交与安装步骤编排。

use super::*;

impl App {
    pub(in crate::state) fn confirm_install(&self) {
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
            self.dispatch(AppEvent::DialogChanged);
            return;
        }

        let (steps, save_scope, save_sources, custom_version_source) = {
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
                    version_base_url: None,
                    manager: None,
                    version: version_entry.map(|entry| entry.version.clone()),
                    download_url: version_entry.and_then(|entry| entry.download_url.clone()),
                    download_digests: version_entry
                        .map(|entry| entry.digests.clone())
                        .unwrap_or_default(),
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
                        version_base_url: None,
                        manager: None,
                        version: None,
                        download_url: None,
                        download_digests: Vec::new(),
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
            let version_base_url = if mirror_id == "custom" {
                let value = pending.custom_version_source.trim();
                (!value.is_empty()).then(|| value.to_string())
            } else {
                None
            };
            let manager = dialog_manager_choices(tool, scope)
                .get(pending.manager_index)
                .copied()
                .filter(|kind| {
                    tool.install_for(scope)
                        .and_then(|action| action.manager_kind())
                        != Some(*kind)
                });
            steps.push(InstallStep {
                tool: tool.clone(),
                scope,
                mirror_id,
                mirror_url: custom_mirror_url,
                version_base_url,
                manager,
                version: version_entry.map(|entry| entry.version.clone()),
                download_url: version_entry.and_then(|entry| entry.download_url.clone()),
                download_digests: version_entry
                    .map(|entry| entry.digests.clone())
                    .unwrap_or_default(),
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
            (
                steps,
                save_scope,
                save_sources,
                Some((
                    pending.tool_id.clone(),
                    pending.custom_version_source.clone(),
                )),
            )
        };

        self.dispatch(AppEvent::DialogInstallConfirmed {
            scope: save_scope,
            configure_sources: save_sources,
            custom_version_source,
        });

        self.spawn_install_steps(steps);
    }

    /// 按顺序执行一次确认产生的安装步骤（依赖 → 编辑器 → 主工具）。
    pub(in crate::state) fn spawn_install_steps(&self, steps: Vec<InstallStep>) {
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
                    version_base_url,
                    manager,
                    version,
                    download_url,
                    download_digests,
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
                let client_app = app.clone();

                let (_status, _snapshot) = app
                    .queue
                    .run(&tool.id, &title, move |context| async move {
                        let downloads = client_app
                            .download_client()
                            .map_err(|error| TaskError::failed(error.to_string()))?;
                        let mirror_order = inner
                            .lock()
                            .map(|inner| inner.settings.mirror_fallback_order.clone())
                            .unwrap_or_default();
                        let retry_policy = inner
                            .lock()
                            .map(|inner| inner.settings.download_retry_policy())
                            .unwrap_or_default();
                        let request = InstallRequest {
                            tool: &task_tool,
                            scope,
                            mirror_id,
                            mirror_url,
                            version_base_url,
                            manager,
                            mirror_order,
                            version,
                            download_url,
                            download_digests,
                            retry_policy,
                            package_source,
                            extensions,
                            editor: editor.as_ref(),
                            editor_extensions,
                            addons,
                            create_desktop_shortcut,
                        };
                        let installed =
                            InstallService::install(&downloads, request, &context).await?;

                        let latest = inner
                            .lock()
                            .map(|guard| guard.latest_versions.clone())
                            .unwrap_or_default();
                        let info = ToolDetector::detect_with_latest(&task_tool, &latest).await;
                        client_app.emit(AppEvent::ToolInstalled {
                            tool_id: task_tool.id.clone(),
                            scope,
                            version: installed,
                            manager,
                            info,
                        });
                        Ok(())
                    })
                    .await;

                // 每步结束即刷新，依赖安装结果先于主工具显示。
                app.emit(AppEvent::InstallStepFinished);
            }

            if auto_clear {
                let _ = DataPaths::clear_downloads_cache();
            }
            let cache_size = DataPaths::downloads_cache_size();
            app.emit(AppEvent::InstallBatchFinished { cache_size });
            app.refresh_latest_versions();
        });
    }
}

/// 版本下标 0 表示最新版本。
fn selected_version(versions: &[VersionEntry], index: usize) -> Option<&VersionEntry> {
    index.checked_sub(1).and_then(|value| versions.get(value))
}
