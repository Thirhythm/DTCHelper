//! 在线最新版本：TTL 缓存预加载与后台刷新。

use super::*;

use dtc_core::detection::apply_latest_versions;
use dtc_core::version_cache::{cache_key, list_cache_key, list_versions_cached, resolve_cached};

/// 并发解析的批大小，避免同时向版本源发起过多请求。
const LATEST_BATCH: usize = 4;
/// 版本列表预取的并发批大小。
const VERSION_LIST_PREFETCH_BATCH: usize = 4;

impl App {
    /// 为已安装且缓存缺失/过期的工具在线解析最新版本；
    /// 解析失败不写入缓存，检测继续回退到静态 `version.fallback`。
    pub(super) fn refresh_latest_versions(&self) {
        let jobs: Vec<(ToolDefinition, String, String)> = {
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            inner
                .infos
                .iter()
                .filter(|info| info.is_installed() && info.version.is_some())
                .filter_map(|info| {
                    let tool = info.tool.clone();
                    let mirror = tool.default_mirror();
                    if self
                        .version_cache
                        .fresh(&cache_key(&tool.id, &mirror.base_url))
                        .is_some()
                    {
                        return None;
                    }
                    Some((tool, mirror.id, mirror.base_url))
                })
                .collect()
        };
        if jobs.is_empty() {
            return;
        }

        let client = match self.download_client() {
            Ok(client) => client,
            Err(_) => return,
        };
        let cache = self.version_cache.clone();
        let app = self.clone();
        self.runtime.spawn(async move {
            let mut batch = Vec::new();
            for (tool, mirror_id, base_url) in jobs {
                let client = client.clone();
                let cache = cache.clone();
                batch.push(tokio::spawn(async move {
                    let resolved = resolve_cached(&client, &cache, &tool, &mirror_id, &base_url)
                        .await
                        .ok()?;
                    if resolved.from_fallback || resolved.version.trim().is_empty() {
                        return None;
                    }
                    Some((tool.id, resolved.version))
                }));
                if batch.len() >= LATEST_BATCH {
                    for handle in batch.drain(..) {
                        if let Ok(Some((id, version))) = handle.await {
                            app.apply_latest_version(id, version);
                        }
                    }
                }
            }
            for handle in batch {
                if let Ok(Some((id, version))) = handle.await {
                    app.apply_latest_version(id, version);
                }
            }
        });
    }

    /// 进入安装页后预取默认镜像的版本列表，命中新鲜缓存或已关闭时跳过。
    pub(super) fn prefetch_version_lists(&self) {
        if self.prefetch_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let jobs: Vec<(ToolDefinition, String, String)> = {
            let Ok(inner) = self.inner.lock() else {
                self.prefetch_running.store(false, Ordering::SeqCst);
                return;
            };
            inner
                .registry
                .tools()
                .iter()
                .filter(|tool| tool.supports_version_input && tool.has_version_list())
                .filter_map(|tool| {
                    let mirror = tool.default_mirror();
                    if self
                        .version_list_cache
                        .fresh(&list_cache_key(&tool.id, &mirror.id, &mirror.base_url))
                        .is_some()
                    {
                        return None;
                    }
                    Some((tool.clone(), mirror.id, mirror.base_url))
                })
                .collect()
        };
        if jobs.is_empty() {
            self.prefetch_running.store(false, Ordering::SeqCst);
            return;
        }
        let downloads = match self.download_client() {
            Ok(downloads) => downloads,
            Err(_) => {
                self.prefetch_running.store(false, Ordering::SeqCst);
                return;
            }
        };
        let cache = self.version_list_cache.clone();
        let running = self.prefetch_running.clone();
        self.runtime.spawn(async move {
            let mut batch = Vec::new();
            for (tool, mirror_id, base_url) in jobs {
                let downloads = downloads.clone();
                let cache = cache.clone();
                batch.push(tokio::spawn(async move {
                    list_versions_cached(&downloads, &cache, &tool, &mirror_id, &base_url).await;
                }));
                if batch.len() >= VERSION_LIST_PREFETCH_BATCH {
                    for handle in batch.drain(..) {
                        let _ = handle.await;
                    }
                }
            }
            for handle in batch {
                let _ = handle.await;
            }
            running.store(false, Ordering::SeqCst);
        });
    }

    fn apply_latest_version(&self, tool_id: String, version: String) {
        let changed = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            if inner.latest_versions.get(&tool_id) == Some(&version) {
                false
            } else {
                let Inner {
                    infos,
                    latest_versions,
                    ..
                } = &mut *inner;
                latest_versions.insert(tool_id, version);
                apply_latest_versions(infos, latest_versions);
                true
            }
        };
        if !changed {
            return;
        }
        let inner = self.inner.clone();
        let ui = self.ui.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = ui.upgrade() {
                refresh_rows(&ui, &inner);
            }
        });
    }
}
