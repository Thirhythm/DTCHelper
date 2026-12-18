//! 安装对话框：主工具与依赖的版本列表异步加载（带内存/磁盘 TTL 缓存）。

use super::*;

use dtc_core::version_cache::{list_cache_key, list_versions_cached, list_versions_refresh};

impl App {
    /// 加载主工具版本列表；命中缓存时立即显示，否则异步请求。
    pub(in crate::state) fn reload_dialog_versions(&self) {
        self.load_main_versions(false);
    }

    /// 忽略缓存重新拉取主工具版本列表。
    pub(in crate::state) fn refresh_dialog_versions(&self) {
        self.load_main_versions(true);
    }

    fn load_main_versions(&self, force: bool) {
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
        let cached = if custom_empty || force {
            None
        } else {
            self.version_list_cache
                .fresh(&list_cache_key(&tool.id, &mirror_id, &base_url))
        };
        let had_cache = cached.is_some();

        let request_id = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            let Some(pending) = inner.pending.as_mut() else {
                return;
            };
            pending.version_request += 1;
            if custom_empty {
                pending.versions.clear();
                pending.version_index = 0;
                pending.versions_loading = false;
                pending.version_error.clear();
            } else {
                pending.version_index = 0;
                pending.version_error.clear();
                if let Some(entries) = cached {
                    pending.versions = entries;
                    pending.versions_loading = false;
                } else {
                    pending.versions_loading = true;
                }
            }
            pending.version_request
        };
        self.refresh_dialog();
        if custom_empty || had_cache {
            return;
        }

        let app = self.clone();
        let has_version_list = tool.has_version_list();
        self.runtime.spawn(async move {
            let entries = match app.download_client() {
                Ok(downloads) => {
                    if force {
                        list_versions_refresh(
                            &downloads,
                            &app.version_list_cache,
                            &tool,
                            &mirror_id,
                            &base_url,
                        )
                        .await
                    } else {
                        list_versions_cached(
                            &downloads,
                            &app.version_list_cache,
                            &tool,
                            &mirror_id,
                            &base_url,
                        )
                        .await
                    }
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
        let job = {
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
            let mirror = dependency.tool.default_mirror();
            let cached = self.version_list_cache.fresh(&list_cache_key(
                &dependency.tool.id,
                &mirror.id,
                &mirror.base_url,
            ));
            if let Some(entries) = cached {
                dependency.versions = entries;
                dependency.version_index = 0;
                dependency.loading = false;
                dependency.error.clear();
                None
            } else {
                Some((dependency.tool.clone(), mirror, generation))
            }
        };
        let Some((tool, mirror, generation)) = job else {
            self.refresh_dialog();
            return;
        };

        let app = self.clone();
        let has_version_list = tool.has_version_list();
        self.runtime.spawn(async move {
            let entries = match app.download_client() {
                Ok(downloads) => {
                    list_versions_cached(
                        &downloads,
                        &app.version_list_cache,
                        &tool,
                        &mirror.id,
                        &mirror.base_url,
                    )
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
