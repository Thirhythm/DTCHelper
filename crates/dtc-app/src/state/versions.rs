//! 在线最新版本：TTL 缓存预加载与后台刷新。

use super::*;

use dtc_core::detection::apply_latest_versions;
use dtc_core::version_cache::{cache_key, resolve_cached};

/// 并发解析的批大小，避免同时向版本源发起过多请求。
const LATEST_BATCH: usize = 4;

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

        let client = match DownloadClient::new() {
            Ok(client) => Arc::new(client),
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
