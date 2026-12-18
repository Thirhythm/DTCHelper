//! 安装对话框：待安装状态与界面模型刷新。

use super::*;

/// 把待安装状态同步到界面属性与模型。
pub(in crate::state) fn refresh_dialog(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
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
    let scope = pending
        .scopes
        .get(pending.scope_index)
        .copied()
        .unwrap_or(InstallScope::User);
    let manager_choices = dialog_manager_choices(tool, scope);
    ui.set_dialog_manager_visible(manager_choices.len() > 1);
    ui.set_dialog_manager_labels(string_model(dialog_manager_labels(&manager_choices)));
    ui.set_dialog_manager_index(
        pending
            .manager_index
            .min(manager_choices.len().saturating_sub(1)) as i32,
    );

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
    ui.set_dialog_custom_version_source(SharedString::from(pending.custom_version_source.clone()));
    ui.set_dialog_custom_error(SharedString::from(pending.custom_error.clone()));
    ui.set_dialog_custom_probe(SharedString::from(pending.custom_probe.clone()));
    ui.set_dialog_custom_probe_error(pending.custom_probe_error);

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

/// 只刷新自定义镜像地址、错误与探测结果，避免整表刷新丢失输入焦点。
pub(in crate::state) fn sync_custom_probe(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };
    let (text, is_error, error) = match inner.pending.as_ref() {
        Some(pending) => (
            pending.custom_probe.clone(),
            pending.custom_probe_error,
            pending.custom_error.clone(),
        ),
        None => (String::new(), false, String::new()),
    };
    ui.set_dialog_custom_probe(SharedString::from(text));
    ui.set_dialog_custom_probe_error(is_error);
    ui.set_dialog_custom_error(SharedString::from(error));
}

pub(super) fn editor_display_label(option: &EditorOption, installed: &HashSet<String>) -> String {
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
