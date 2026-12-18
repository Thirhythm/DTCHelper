//! 在线最新版本解析的 TTL 缓存。
//!
//! 解析结果按「工具 id + 镜像地址」写入 `version_cache.json`，TTL 内直接复用、
//! 过期后重新请求在线版本源；解析失败时不写缓存，由调用方回退静态 `version.fallback`。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::mirror_stats::normalize_base_url;
use crate::models::ToolDefinition;
use crate::version::{ResolvedVersion, VersionResolver};
use crate::win::download::DownloadClient;
use crate::win::paths::DataPaths;

/// 在线最新版本的默认缓存有效期。
pub const VERSION_CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// 工具 id → 在线最新版本号，供检测判断“可升级”。
pub type LatestVersions = HashMap<String, String>;

/// 单条缓存记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedVersion {
    pub version: String,
    pub download_url: Option<String>,
    /// Unix 时间戳（秒）。
    pub updated_at: u64,
}

pub fn cache_file() -> PathBuf {
    DataPaths::root().join("version_cache.json")
}

/// 缓存键：工具 id + 规范化后的镜像基础地址。
pub fn cache_key(tool_id: &str, mirror_base_url: &str) -> String {
    format!("{}|{}", tool_id.trim(), normalize_base_url(mirror_base_url))
}

/// 带 TTL 的版本缓存；内存与磁盘同步，写入失败不影响调用方。
#[derive(Clone)]
pub struct VersionCache {
    path: PathBuf,
    ttl: Duration,
    entries: Arc<Mutex<BTreeMap<String, CachedVersion>>>,
}

impl VersionCache {
    pub fn new(path: PathBuf, ttl: Duration) -> Self {
        let entries = load_from(&path);
        Self {
            path,
            ttl,
            entries: Arc::new(Mutex::new(entries)),
        }
    }

    pub fn default_cache() -> Self {
        Self::new(cache_file(), VERSION_CACHE_TTL)
    }

    pub fn fresh(&self, key: &str) -> Option<CachedVersion> {
        self.fresh_at(key, now_seconds())
    }

    pub fn fresh_at(&self, key: &str, now: u64) -> Option<CachedVersion> {
        let entries = self.lock_entries();
        let entry = entries.get(key)?;
        (now.saturating_sub(entry.updated_at) < self.ttl.as_secs()).then(|| entry.clone())
    }

    pub fn store(
        &self,
        key: &str,
        version: &str,
        download_url: Option<&str>,
    ) -> Option<CachedVersion> {
        self.store_at(key, version, download_url, now_seconds())
    }

    pub fn store_at(
        &self,
        key: &str,
        version: &str,
        download_url: Option<&str>,
        now: u64,
    ) -> Option<CachedVersion> {
        let key = key.trim();
        let version = version.trim();
        if key.is_empty() || version.is_empty() {
            return None;
        }
        let entry = CachedVersion {
            version: version.to_string(),
            download_url: download_url
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            updated_at: now,
        };
        let mut entries = self.lock_entries();
        if !self.ttl.is_zero() {
            entries.retain(|existing_key, existing| {
                existing_key == key || now.saturating_sub(existing.updated_at) < self.ttl.as_secs()
            });
        }
        entries.insert(key.to_string(), entry.clone());
        save_to(&self.path, &entries);
        Some(entry)
    }

    /// 按各工具默认镜像读取仍新鲜的在线最新版本。
    pub fn fresh_latest_map(&self, tools: &[ToolDefinition]) -> LatestVersions {
        let now = now_seconds();
        let entries = self.lock_entries();
        let mut latest = LatestVersions::new();
        for tool in tools {
            let mirror = tool.default_mirror();
            let key = cache_key(&tool.id, &mirror.base_url);
            if let Some(entry) = entries.get(&key) {
                if now.saturating_sub(entry.updated_at) < self.ttl.as_secs()
                    && !entry.version.is_empty()
                {
                    latest.insert(tool.id.clone(), entry.version.clone());
                }
            }
        }
        latest
    }

    fn lock_entries(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, CachedVersion>> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

/// 解析最新版本并写入 TTL 缓存；命中新鲜缓存时不发网络请求。
pub async fn resolve_cached(
    downloads: &DownloadClient,
    cache: &VersionCache,
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_base_url: &str,
) -> Result<ResolvedVersion, String> {
    let key = cache_key(&tool.id, mirror_base_url);
    if let Some(entry) = cache.fresh(&key) {
        return Ok(ResolvedVersion {
            version: entry.version,
            from_fallback: false,
            note: None,
            download_url: entry.download_url,
        });
    }
    let resolver = VersionResolver::new(downloads);
    let resolved = resolver.resolve(tool, mirror_id, mirror_base_url).await?;
    if !resolved.from_fallback && !resolved.version.trim().is_empty() {
        cache.store(&key, &resolved.version, resolved.download_url.as_deref());
    }
    Ok(resolved)
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default()
}

fn load_from(path: &Path) -> BTreeMap<String, CachedVersion> {
    let Ok(content) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&content) else {
        return BTreeMap::new();
    };
    let Some(items) = value.get("versions").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    let mut entries = BTreeMap::new();
    for (key, item) in items {
        let version = item
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if version.is_empty() {
            continue;
        }
        entries.insert(
            key.clone(),
            CachedVersion {
                version: version.to_string(),
                download_url: item
                    .get("downloadUrl")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                updated_at: item.get("updatedAt").and_then(Value::as_u64).unwrap_or(0),
            },
        );
    }
    entries
}

fn save_to(path: &Path, entries: &BTreeMap<String, CachedVersion>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut versions = Map::new();
    for (key, entry) in entries {
        versions.insert(
            key.clone(),
            json!({
                "version": entry.version,
                "downloadUrl": entry.download_url,
                "updatedAt": entry.updated_at,
            }),
        );
    }
    let Ok(content) = serde_json::to_string_pretty(&json!({ "versions": versions })) else {
        return;
    };
    let temporary = PathBuf::from(format!("{}.tmp", path.display()));
    if fs::write(&temporary, content).is_err() {
        return;
    }
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    let _ = fs::rename(&temporary, path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ToolRegistry;

    fn test_file(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("test-tmp")
            .join(format!("version-cache-{name}-{stamp}"));
        fs::create_dir_all(&directory).expect("创建测试目录失败");
        directory.join("version_cache.json")
    }

    #[test]
    fn expires_after_ttl_and_persists() {
        let path = test_file("ttl");
        let cache = VersionCache::new(path.clone(), Duration::from_secs(100));
        assert!(cache.store_at("node|url", "26.13.1", None, 1_000).is_some());

        assert!(cache.fresh_at("node|url", 1_000).is_some());
        assert!(cache.fresh_at("node|url", 1_099).is_some());
        assert!(cache.fresh_at("node|url", 1_100).is_none());

        let reloaded = VersionCache::new(path.clone(), Duration::from_secs(100));
        let entry = reloaded
            .fresh_at("node|url", 1_050)
            .expect("应能从磁盘恢复缓存");
        assert_eq!(entry.version, "26.13.1");
        assert!(reloaded.fresh_at("node|url", 1_100).is_none());

        assert!(cache.store_at("node|url", "  ", None, 1_000).is_none());
        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }

    #[test]
    fn ignores_corrupt_file_and_builds_latest_map() {
        let path = test_file("corrupt");
        fs::write(&path, "not json").expect("写入损坏文件失败");
        let cache = VersionCache::new(path.clone(), Duration::from_secs(100));
        assert!(cache.fresh_at("node|url", 100).is_none());

        let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("toolchains");
        let registry = ToolRegistry::load(&assets, None);
        let node = registry.by_id("node").expect("应存在 node 配置");
        let default_base = node.default_mirror().base_url;
        let now = now_seconds();
        cache.store_at(
            &cache_key("node", &format!("{default_base}/")),
            "26.13.1",
            Some("https://example.com/node.zip"),
            now,
        );
        assert_eq!(
            cache_key("node", &format!("{default_base}/")),
            cache_key("node", &default_base)
        );

        let latest = cache.fresh_latest_map(registry.tools());
        assert_eq!(latest.get("node").map(String::as_str), Some("26.13.1"));

        let other_mirror = node
            .mirrors
            .iter()
            .find(|mirror| mirror.base_url != default_base)
            .expect("应存在其他镜像");
        cache.store_at(
            &cache_key("python", &other_mirror.base_url),
            "9.9.9",
            None,
            now,
        );
        let latest = cache.fresh_latest_map(registry.tools());
        assert!(!latest.contains_key("python"), "非默认镜像不应参与检测");

        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }
}
