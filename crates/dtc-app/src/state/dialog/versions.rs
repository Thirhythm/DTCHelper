//! 安装对话框：主工具与依赖的版本列表异步加载。

use super::*;

impl App {
    /// 重新拉取主工具的版本列表；请求序号丢弃过期结果。
    pub(in crate::state) fn reload_dialog_versions(&self) {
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
}
