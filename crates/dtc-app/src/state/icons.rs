//! 工具品牌图标：磁盘缓存读取与后台下载。

use super::*;

impl App {
    /// 为还没有缓存的工具下载品牌图标，完成后增量刷新首页与安装页。
    pub(super) fn load_icons(&self) {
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

    pub(super) fn insert_icon(&self, id: String, bytes: Vec<u8>) {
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
}

pub(super) fn icon_cache_path(tool_id: &str) -> PathBuf {
    DataPaths::icons_dir().join(format!("{tool_id}.svg"))
}

/// 启动时读取磁盘上的图标缓存，避免首屏等待网络。
pub(super) fn load_cached_icons(inner: &mut Inner) {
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
