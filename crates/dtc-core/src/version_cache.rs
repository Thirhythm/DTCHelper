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
use crate::version::{ResolvedVersion, VersionDigest, VersionEntry, VersionResolver};
use crate::win::download::DownloadClient;
use crate::win::paths::DataPaths;

/// 在线最新版本的默认缓存有效期。
pub const VERSION_CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// 可安装版本列表的默认缓存有效期。
pub const VERSION_LIST_CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);

/// 工具 id → 在线最新版本号，供检测判断“可升级”。
pub type LatestVersions = HashMap<String, String>;

/// 单条缓存记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedVersion {
    pub version: String,
    pub download_url: Option<String>,
    /// 版本 API 返回的文件摘要。
    pub digests: Vec<VersionDigest>,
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
        self.store_with_digests(key, version, download_url, &[])
    }

    /// 保存版本号、下载地址与版本 API 摘要。
    pub fn store_with_digests(
        &self,
        key: &str,
        version: &str,
        download_url: Option<&str>,
        digests: &[VersionDigest],
    ) -> Option<CachedVersion> {
        self.store_with_digests_at(key, version, download_url, digests, now_seconds())
    }

    pub fn store_at(
        &self,
        key: &str,
        version: &str,
        download_url: Option<&str>,
        now: u64,
    ) -> Option<CachedVersion> {
        self.store_with_digests_at(key, version, download_url, &[], now)
    }

    pub fn store_with_digests_at(
        &self,
        key: &str,
        version: &str,
        download_url: Option<&str>,
        digests: &[VersionDigest],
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
            digests: digests.to_vec(),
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

/// 单条版本列表缓存记录。
#[derive(Debug, Clone)]
pub struct CachedVersionList {
    pub entries: Vec<VersionEntry>,
    /// Unix 时间戳（秒）。
    pub updated_at: u64,
}

pub fn version_list_cache_file() -> PathBuf {
    DataPaths::root().join("version_list_cache.json")
}

/// 版本列表缓存键：工具 id + 镜像 id + 规范化后的镜像基础地址。
pub fn list_cache_key(tool_id: &str, mirror_id: &str, mirror_base_url: &str) -> String {
    format!(
        "{}|{}|{}",
        tool_id.trim(),
        mirror_id.trim(),
        normalize_base_url(mirror_base_url)
    )
}

/// 可安装版本列表的 TTL 缓存；内存与磁盘同步，写入失败不影响调用方。
#[derive(Clone)]
pub struct VersionListCache {
    path: PathBuf,
    ttl: Duration,
    entries: Arc<Mutex<BTreeMap<String, CachedVersionList>>>,
}

impl VersionListCache {
    pub fn new(path: PathBuf, ttl: Duration) -> Self {
        let entries = load_lists_from(&path);
        Self {
            path,
            ttl,
            entries: Arc::new(Mutex::new(entries)),
        }
    }

    pub fn default_cache() -> Self {
        Self::new(version_list_cache_file(), VERSION_LIST_CACHE_TTL)
    }

    pub fn fresh(&self, key: &str) -> Option<Vec<VersionEntry>> {
        self.fresh_at(key, now_seconds())
    }

    pub fn fresh_at(&self, key: &str, now: u64) -> Option<Vec<VersionEntry>> {
        let entries = self.lock_entries();
        let list = entries.get(key)?;
        (now.saturating_sub(list.updated_at) < self.ttl.as_secs() && !list.entries.is_empty())
            .then(|| list.entries.clone())
    }

    pub fn store(&self, key: &str, entries: &[VersionEntry]) -> bool {
        self.store_at(key, entries, now_seconds())
    }

    pub fn store_at(&self, key: &str, entries: &[VersionEntry], now: u64) -> bool {
        let key = key.trim();
        let entries: Vec<VersionEntry> = entries
            .iter()
            .filter(|entry| !entry.version.trim().is_empty())
            .cloned()
            .collect();
        if key.is_empty() || entries.is_empty() {
            return false;
        }
        let list = CachedVersionList {
            entries,
            updated_at: now,
        };
        let mut cached = self.lock_entries();
        if !self.ttl.is_zero() {
            cached.retain(|existing_key, existing| {
                existing_key == key || now.saturating_sub(existing.updated_at) < self.ttl.as_secs()
            });
        }
        cached.insert(key.to_string(), list);
        save_lists_to(&self.path, &cached);
        true
    }

    fn lock_entries(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, CachedVersionList>> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

/// 获取可安装版本列表：命中新鲜缓存时直接返回，否则请求在线来源并写入缓存。
pub async fn list_versions_cached(
    downloads: &DownloadClient,
    cache: &VersionListCache,
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_base_url: &str,
) -> Vec<VersionEntry> {
    list_versions_cached_with_version_base(downloads, cache, tool, mirror_id, mirror_base_url, None)
        .await
}

/// 与 [`list_versions_cached`] 相同，但版本来源地址可以与下载地址（自定义镜像）分离。
pub async fn list_versions_cached_with_version_base(
    downloads: &DownloadClient,
    cache: &VersionListCache,
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_base_url: &str,
    version_base_url: Option<&str>,
) -> Vec<VersionEntry> {
    let effective = effective_version_base(mirror_base_url, version_base_url);
    let key = list_cache_key(&tool.id, mirror_id, &effective);
    if let Some(entries) = cache.fresh(&key) {
        return entries
            .into_iter()
            .map(|mut entry| {
                if !same_base(&effective, mirror_base_url) {
                    entry.download_url = None;
                }
                entry
            })
            .collect();
    }
    list_versions_refresh_with_version_base(
        downloads,
        cache,
        tool,
        mirror_id,
        mirror_base_url,
        version_base_url,
    )
    .await
}

/// 忽略缓存重新拉取可安装版本列表，成功后覆盖缓存。
pub async fn list_versions_refresh(
    downloads: &DownloadClient,
    cache: &VersionListCache,
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_base_url: &str,
) -> Vec<VersionEntry> {
    list_versions_refresh_with_version_base(
        downloads,
        cache,
        tool,
        mirror_id,
        mirror_base_url,
        None,
    )
    .await
}

/// 忽略缓存重新拉取版本列表；版本来源可与下载地址（自定义镜像）分离。
pub async fn list_versions_refresh_with_version_base(
    downloads: &DownloadClient,
    cache: &VersionListCache,
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_base_url: &str,
    version_base_url: Option<&str>,
) -> Vec<VersionEntry> {
    let effective = effective_version_base(mirror_base_url, version_base_url);
    let resolver = VersionResolver::new(downloads);
    let mut entries = resolver.list_versions(tool, mirror_id, &effective).await;
    if !same_base(&effective, mirror_base_url) {
        for entry in &mut entries {
            entry.download_url = None;
        }
    }
    if !entries.is_empty() {
        cache.store(&list_cache_key(&tool.id, mirror_id, &effective), &entries);
    }
    entries
}

/// 解析最新版本并写入 TTL 缓存；命中新鲜缓存时不发网络请求。
pub async fn resolve_cached(
    downloads: &DownloadClient,
    cache: &VersionCache,
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_base_url: &str,
) -> Result<ResolvedVersion, String> {
    resolve_cached_with_version_base(downloads, cache, tool, mirror_id, mirror_base_url, None).await
}

/// 解析最新版本；`version_base_url` 可选，用于自定义镜像单独指定版本来源。
pub async fn resolve_cached_with_version_base(
    downloads: &DownloadClient,
    cache: &VersionCache,
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_base_url: &str,
    version_base_url: Option<&str>,
) -> Result<ResolvedVersion, String> {
    let effective = effective_version_base(mirror_base_url, version_base_url);
    let same = same_base(&effective, mirror_base_url);
    let key = cache_key(&tool.id, &effective);
    if let Some(entry) = cache.fresh(&key) {
        return Ok(ResolvedVersion {
            version: entry.version,
            from_fallback: false,
            note: None,
            download_url: if same { entry.download_url } else { None },
            digests: entry.digests,
        });
    }
    let resolver = VersionResolver::new(downloads);
    let mut resolved = resolver.resolve(tool, mirror_id, &effective).await?;
    if !same {
        resolved.download_url = None;
    }
    if !resolved.from_fallback && !resolved.version.trim().is_empty() {
        cache.store_with_digests(
            &key,
            &resolved.version,
            resolved.download_url.as_deref(),
            &resolved.digests,
        );
    }
    Ok(resolved)
}

/// 版本来源实际使用的地址：配置了自定义来源时优先使用它，否则沿用镜像地址。
pub fn effective_version_base(mirror_base_url: &str, version_base_url: Option<&str>) -> String {
    version_base_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(normalize_base_url)
        .unwrap_or_else(|| normalize_base_url(mirror_base_url))
}

fn same_base(left: &str, right: &str) -> bool {
    normalize_base_url(left).eq_ignore_ascii_case(&normalize_base_url(right))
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
                digests: load_digests(item.get("digests")),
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
                "digests": save_digests(&entry.digests),
                "updatedAt": entry.updated_at,
            }),
        );
    }
    let Ok(content) = serde_json::to_string_pretty(&json!({ "versions": versions })) else {
        return;
    };
    write_atomic(path, content);
}

fn load_lists_from(path: &Path) -> BTreeMap<String, CachedVersionList> {
    let Ok(content) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&content) else {
        return BTreeMap::new();
    };
    let Some(items) = value.get("lists").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    let mut lists = BTreeMap::new();
    for (key, item) in items {
        let mut entries = Vec::new();
        for entry in item
            .get("entries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let version = entry
                .get("version")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default();
            if version.is_empty() {
                continue;
            }
            entries.push(VersionEntry {
                version: version.to_string(),
                download_url: entry
                    .get("downloadUrl")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                digests: load_digests(entry.get("digests")),
            });
        }
        if entries.is_empty() {
            continue;
        }
        lists.insert(
            key.clone(),
            CachedVersionList {
                entries,
                updated_at: item.get("updatedAt").and_then(Value::as_u64).unwrap_or(0),
            },
        );
    }
    lists
}

fn save_lists_to(path: &Path, lists: &BTreeMap<String, CachedVersionList>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut items = Map::new();
    for (key, list) in lists {
        let entries: Vec<Value> = list
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "version": entry.version,
                    "downloadUrl": entry.download_url,
                    "digests": save_digests(&entry.digests),
                })
            })
            .collect();
        items.insert(
            key.clone(),
            json!({
                "entries": entries,
                "updatedAt": list.updated_at,
            }),
        );
    }
    let Ok(content) = serde_json::to_string_pretty(&json!({ "lists": items })) else {
        return;
    };
    write_atomic(path, content);
}

fn write_atomic(path: &Path, content: String) {
    let temporary = PathBuf::from(format!("{}.tmp", path.display()));
    if fs::write(&temporary, content).is_err() {
        return;
    }
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    let _ = fs::rename(&temporary, path);
}

fn load_digests(value: Option<&Value>) -> Vec<VersionDigest> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let file_name = item.get("fileName")?.as_str()?.trim();
            let sha256 = item.get("sha256")?.as_str()?.trim();
            if file_name.is_empty() || sha256.is_empty() {
                return None;
            }
            Some(VersionDigest {
                file_name: file_name.to_string(),
                sha256: sha256.to_string(),
            })
        })
        .collect()
}

fn save_digests(digests: &[VersionDigest]) -> Value {
    Value::Array(
        digests
            .iter()
            .map(|digest| {
                json!({
                    "fileName": digest.file_name,
                    "sha256": digest.sha256,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ToolRegistry;

    fn test_directory(name: &str) -> PathBuf {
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
        directory
    }

    fn test_file(name: &str) -> PathBuf {
        test_directory(name).join("version_cache.json")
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

    #[test]
    fn version_list_cache_expires_and_persists() {
        let directory = test_directory("list-ttl");
        let path = directory.join("version_list_cache.json");
        let cache = VersionListCache::new(path.clone(), Duration::from_secs(100));
        let entries = vec![
            VersionEntry {
                version: "2.0.0".to_string(),
                download_url: Some("https://example.com/2.zip".to_string()),
                digests: Vec::new(),
            },
            VersionEntry {
                version: "1.0.0".to_string(),
                download_url: None,
                digests: Vec::new(),
            },
        ];
        assert!(cache.store_at("demo|official|url", &entries, 1_000));

        let hit = cache
            .fresh_at("demo|official|url", 1_050)
            .expect("应命中版本列表缓存");
        assert_eq!(hit.len(), 2);
        assert_eq!(hit[0].version, "2.0.0");
        assert_eq!(
            hit[0].download_url.as_deref(),
            Some("https://example.com/2.zip")
        );
        assert!(cache.fresh_at("demo|official|url", 1_100).is_none());

        let reloaded = VersionListCache::new(path.clone(), Duration::from_secs(100));
        assert_eq!(
            reloaded
                .fresh_at("demo|official|url", 1_050)
                .map(|list| list.len()),
            Some(2),
            "应能从磁盘恢复版本列表缓存"
        );
        assert!(reloaded.fresh_at("demo|official|url", 1_100).is_none());

        assert!(
            !cache.store_at("demo|official|url", &[], 1_000),
            "空列表不应写入缓存"
        );
        assert!(!cache.store_at(
            "demo|official|url",
            &[VersionEntry {
                version: "  ".to_string(),
                download_url: None,
                digests: Vec::new(),
            }],
            1_000
        ));
        assert!(!cache.store_at("  ", &entries, 1_000));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn version_list_cache_ignores_corrupt_and_keys_by_mirror() {
        let directory = test_directory("list-corrupt");
        let path = directory.join("version_list_cache.json");
        fs::write(&path, "not json").expect("写入损坏文件失败");
        let cache = VersionListCache::new(path.clone(), Duration::from_secs(100));
        assert!(cache.fresh_at("demo|official|url", 100).is_none());

        let key = list_cache_key(" demo ", "official", "https://example.com/demo/");
        assert_eq!(key, "demo|official|https://example.com/demo");
        assert_ne!(
            key,
            list_cache_key("demo", "tuna", "https://example.com/demo")
        );

        let entries = vec![VersionEntry {
            version: "3.1.0".to_string(),
            download_url: None,
            digests: Vec::new(),
        }];
        assert!(cache.store(&key, &entries));
        assert_eq!(
            cache.fresh(&key).map(|list| list[0].version.clone()),
            Some("3.1.0".to_string())
        );
        assert!(
            cache
                .fresh(&list_cache_key("demo", "tuna", "https://example.com/demo"))
                .is_none(),
            "不同镜像应使用独立缓存"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[tokio::test]
    async fn list_versions_reuses_cache_and_refreshes() {
        let tool = crate::registry::parse(
            "schema: 1\n\
             id: demo\n\
             name: 演示\n\
             detect:\n  executable: demo.exe\n\
             version:\n  sources:\n    - type: constant\n      value: '1.0.0'\n  list:\n    - type: constant\n      value: '2.3.4'\n\
             install:\n  user:\n    mode: portable\n\
             mirrors:\n  - id: official\n    name: 官方源\n    baseUrl: https://example.com/demo\n",
            "test.yaml",
        )
        .expect("配置应当解析成功");
        let mirror = tool.default_mirror();
        let directory = test_directory("list-flow");
        let path = directory.join("version_list_cache.json");
        let cache = VersionListCache::new(path.clone(), Duration::from_secs(100));
        let key = list_cache_key(&tool.id, &mirror.id, &mirror.base_url);
        assert!(cache.store(
            &key,
            &[VersionEntry {
                version: "0.0.1".to_string(),
                download_url: None,
                digests: Vec::new(),
            }]
        ));

        let downloads = DownloadClient::new().expect("初始化下载客户端失败");
        let cached =
            list_versions_cached(&downloads, &cache, &tool, &mirror.id, &mirror.base_url).await;
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].version, "0.0.1", "新鲜缓存应直接复用");

        let refreshed =
            list_versions_refresh(&downloads, &cache, &tool, &mirror.id, &mirror.base_url).await;
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].version, "2.3.4");
        assert_eq!(
            cache.fresh(&key).map(|list| list[0].version.clone()),
            Some("2.3.4".to_string()),
            "强制刷新后应覆盖缓存"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn persists_version_api_digests() {
        let path = test_file("digests");
        let cache = VersionCache::new(path.clone(), Duration::from_secs(100));
        let digests = vec![VersionDigest {
            file_name: "demo-win64.zip".to_string(),
            sha256: "4d3d2f2e5f6a7b8c9d0e1f2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e".to_string(),
        }];
        cache
            .store_with_digests_at(
                "demo|https://example.com",
                "1.0.0",
                Some("https://example.com/demo-win64.zip"),
                &digests,
                1_000,
            )
            .expect("应写入缓存");
        let reloaded = VersionCache::new(path.clone(), Duration::from_secs(100));
        let entry = reloaded
            .fresh_at("demo|https://example.com", 1_050)
            .expect("应命中缓存");
        assert_eq!(entry.digests, digests);
        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }

    #[tokio::test]
    async fn custom_version_base_isolated_in_cache_and_drops_download_url() {
        let tool = crate::registry::parse(
            "schema: 1\n\
             id: demo\n\
             name: 演示\n\
             detect:\n  executable: demo.exe\n\
             version:\n  sources:\n    - type: constant\n      value: '1.0.0'\n\
             install:\n  user:\n    mode: portable\n\
             mirrors:\n  - id: custom\n    name: 自定义\n    baseUrl: https://download.example/demo\n",
            "test.yaml",
        )
        .expect("配置应当解析成功");
        let mirror_base = "https://download.example/demo";
        let version_base = "https://official.example/versions";
        let effective = effective_version_base(mirror_base, Some(version_base));
        assert_eq!(effective, version_base);

        let directory = test_directory("version-base");
        let cache = VersionCache::new(
            directory.join("version_cache.json"),
            Duration::from_secs(100),
        );
        let digests = vec![VersionDigest {
            file_name: "demo.zip".to_string(),
            sha256: "4d3d2f2e5f6a7b8c9d0e1f2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e".to_string(),
        }];
        cache
            .store_with_digests(
                &cache_key(&tool.id, &effective),
                "3.1.0",
                Some("https://official.example/versions/demo.zip"),
                &digests,
            )
            .expect("应写入缓存");
        let list_cache = VersionListCache::new(
            directory.join("version_list_cache.json"),
            Duration::from_secs(100),
        );
        list_cache.store(
            &list_cache_key(&tool.id, "custom", &effective),
            &[VersionEntry {
                version: "3.1.0".to_string(),
                download_url: Some("https://official.example/versions/demo.zip".to_string()),
                digests: digests.clone(),
            }],
        );
        let downloads = DownloadClient::new().expect("初始化下载客户端失败");

        let resolved = resolve_cached_with_version_base(
            &downloads,
            &cache,
            &tool,
            "custom",
            mirror_base,
            Some(version_base),
        )
        .await
        .expect("应命中自定义版本来源的缓存");
        assert_eq!(resolved.version, "3.1.0");
        assert!(
            resolved.download_url.is_none(),
            "下载应继续使用自定义镜像模板"
        );
        assert_eq!(resolved.digests, digests);

        let entries = list_versions_cached_with_version_base(
            &downloads,
            &list_cache,
            &tool,
            "custom",
            mirror_base,
            Some(version_base),
        )
        .await;
        assert_eq!(entries.len(), 1);
        assert!(entries[0].download_url.is_none());
        assert_eq!(entries[0].digests, digests);
        // 未配置独立版本来源时使用不同的缓存键，不会误用上面的缓存。
        assert!(
            list_cache
                .fresh(&list_cache_key(&tool.id, "custom", mirror_base))
                .is_none()
        );
        let _ = fs::remove_dir_all(&directory);
    }
}
