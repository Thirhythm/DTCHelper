//! 工具品牌图标：磁盘缓存读取与按需后台下载。

use super::*;

/// 图标下载范围：首页只补齐已安装工具，进入安装页后再补齐全部。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IconScope {
    Installed,
    All,
}

impl App {
    /// 为范围内还没有图标的工具下载品牌图标，完成后增量刷新首页与安装页。
    pub(super) fn load_icons(&self, scope: IconScope) {
        let initial = {
            let inner = match self.inner.lock() {
                Ok(inner) => inner,
                Err(_) => return,
            };
            pending_icon_jobs(&inner, scope)
        };
        if initial.is_empty() {
            return;
        }
        let client = match self.download_client() {
            Ok(client) => client,
            Err(_) => return,
        };
        let jobs: Vec<(String, String, PathBuf)> = {
            let mut inner = match self.inner.lock() {
                Ok(inner) => inner,
                Err(_) => return,
            };
            let jobs: Vec<_> = initial
                .into_iter()
                .filter(|(id, _, _)| {
                    !inner.icons.contains_key(id) && !inner.icons_requested.contains(id)
                })
                .collect();
            for (id, _, _) in &jobs {
                inner.icons_requested.insert(id.clone());
            }
            jobs
        };
        if jobs.is_empty() {
            return;
        }

        let app = self.clone();
        self.runtime.spawn(async move {
            // 分批下载，避免大量图标同时占用连接。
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
                            app.emit(AppEvent::IconLoaded { id, bytes });
                        }
                    }
                }
            }
            for handle in batch {
                if let Ok(Some((id, bytes))) = handle.await {
                    app.emit(AppEvent::IconLoaded { id, bytes });
                }
            }
        });
    }
}

/// 待下载图标：未缓存、未请求过、远程地址，且符合当前范围。
pub(super) fn pending_icon_jobs(inner: &Inner, scope: IconScope) -> Vec<(String, String, PathBuf)> {
    inner
        .registry
        .tools()
        .iter()
        .filter(|tool| !inner.icons.contains_key(&tool.id))
        .filter(|tool| !inner.icons_requested.contains(&tool.id))
        .filter(|tool| {
            tool.icon_asset.starts_with("http://") || tool.icon_asset.starts_with("https://")
        })
        .filter(|tool| scope == IconScope::All || tool_installed(inner, tool))
        .map(|tool| {
            (
                tool.id.clone(),
                tool.icon_asset.clone(),
                icon_cache_path(&tool.id),
            )
        })
        .collect()
}

pub(super) fn icon_cache_path(tool_id: &str) -> PathBuf {
    DataPaths::icons_dir().join(format!("{tool_id}.svg"))
}

/// 启动时读取磁盘上的图标缓存，避免首屏等待网络。
pub(super) fn load_cached_icons(inner: &mut Inner) {
    inner.icons.clear();
    inner.icons_requested.clear();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_inner() -> Inner {
        let mut settings = Settings::default();
        settings.record_install("node", InstallScope::User, Some("20.0.0"));
        Inner {
            registry: ToolRegistry::load(&assets_dir(), None),
            settings,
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
            pending_flow_run: None,
            pending_flow_input: None,
            pending_flow_import: None,
            flow_notice: String::new(),
            flows_expanded: false,
            home_collapsed: HashSet::new(),
            install_collapsed: HashSet::new(),
            search_text: String::new(),
            installed_only: false,
            sort_by_name: false,
            icons: HashMap::new(),
            icons_requested: HashSet::new(),
            latest_versions: LatestVersions::new(),
            dialog_generation: 0,
            retry: HashMap::new(),
            health_issues: Vec::new(),
            health_summary: String::new(),
            health_notice: String::new(),
            health_running: false,
            logs_visible: false,
            log_lines: Vec::new(),
            logs_notice: String::new(),
        }
    }

    #[test]
    fn installed_scope_only_selects_installed_tools() {
        let inner = test_inner();
        let installed: Vec<String> = pending_icon_jobs(&inner, IconScope::Installed)
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        assert_eq!(installed, vec!["node".to_string()]);

        let all = pending_icon_jobs(&inner, IconScope::All);
        assert!(all.len() > 1, "进入安装页后应补齐全部图标");
    }

    #[test]
    fn skips_cached_and_already_requested_icons() {
        let mut inner = test_inner();
        let all = pending_icon_jobs(&inner, IconScope::All).len();

        inner.icons_requested.insert("node".to_string());
        assert_eq!(pending_icon_jobs(&inner, IconScope::All).len(), all - 1);

        inner.icons_requested.clear();
        inner.icons.insert("node".to_string(), vec![1, 2, 3]);
        let remaining: Vec<String> = pending_icon_jobs(&inner, IconScope::All)
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        assert!(!remaining.contains(&"node".to_string()));
        assert_eq!(remaining.len(), all - 1);
    }
}
