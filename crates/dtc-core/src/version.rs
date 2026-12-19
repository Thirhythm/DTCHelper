//! 版本比较与声明式版本解析，对应 Flutter 版 `version_resolver.dart`。

use std::time::Duration;

use serde_json::Value;

use crate::models::{
    SourceOrder, SourceType, ToolDefinition, VersionFilter, VersionSource, render_template,
};
use crate::win::download::DownloadClient;
use crate::win::hash;
use crate::win::path_utils;

const FETCH_TIMEOUT: Duration = Duration::from_secs(60);

/// 提取版本号中的所有数字段。
pub fn number_parts(version: &str) -> Vec<u64> {
    let Ok(regex) = regex::Regex::new(r"\d+") else {
        return Vec::new();
    };
    regex
        .find_iter(version)
        .filter_map(|item| item.as_str().parse::<u64>().ok())
        .collect()
}

/// 比较两个版本号：先比主版本段，再比 `+build` 段。
pub fn compare_versions(left: &str, right: &str) -> i32 {
    let (left_version, left_build) = split_build(left);
    let (right_version, right_build) = split_build(right);
    let version_order = compare_parts(&left_version, &right_version);
    if version_order != 0 {
        return version_order;
    }
    compare_parts(&left_build, &right_build)
}

fn split_build(value: &str) -> (Vec<u64>, Vec<u64>) {
    let mut segments = value.split('+');
    let version = number_parts(segments.next().unwrap_or_default());
    let rest: Vec<&str> = segments.collect();
    let build = if rest.is_empty() {
        Vec::new()
    } else {
        number_parts(&rest.join("+"))
    };
    (version, build)
}

fn compare_parts(left: &[u64], right: &[u64]) -> i32 {
    let length = left.len().max(right.len());
    for index in 0..length {
        let left_value = left.get(index).copied().unwrap_or(0);
        let right_value = right.get(index).copied().unwrap_or(0);
        if left_value != right_value {
            return if left_value < right_value { -1 } else { 1 };
        }
    }
    0
}

/// 主版本与次版本是否相同。
pub fn same_major_minor(left: &str, right: &str) -> bool {
    let left_parts = number_parts(left);
    let right_parts = number_parts(right);
    left_parts.len() >= 2
        && right_parts.len() >= 2
        && left_parts[0] == right_parts[0]
        && left_parts[1] == right_parts[1]
}

#[derive(Debug, Clone)]
pub struct ResolvedVersion {
    pub version: String,
    pub from_fallback: bool,
    pub note: Option<String>,
    /// 无法由版本号推导下载地址时，直接返回解析出的地址。
    pub download_url: Option<String>,
    /// 版本 API 自带的文件摘要（如 GitHub Release `assets[].digest`、Go JSON
    /// `files[].sha256`），按文件名匹配后用于完整性校验。
    pub digests: Vec<VersionDigest>,
}

#[derive(Debug, Clone)]
pub struct VersionEntry {
    pub version: String,
    pub download_url: Option<String>,
    pub digests: Vec<VersionDigest>,
}

/// 版本 API 提供的单个文件 SHA-256。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionDigest {
    pub file_name: String,
    pub sha256: String,
}

impl VersionEntry {
    /// 按安装包文件名选取版本 API 提供的 SHA-256。
    pub fn digest_for(&self, file_name: &str) -> Option<String> {
        digest_for(&self.digests, file_name)
    }
}

impl ResolvedVersion {
    /// 按安装包文件名选取版本 API 提供的 SHA-256。
    pub fn digest_for(&self, file_name: &str) -> Option<String> {
        digest_for(&self.digests, file_name)
    }
}

/// 从摘要列表中按文件名匹配 SHA-256；先精确匹配，再忽略大小写。
pub fn digest_for(digests: &[VersionDigest], file_name: &str) -> Option<String> {
    let target = file_name.trim();
    if target.is_empty() {
        return None;
    }
    digests
        .iter()
        .find(|item| item.file_name == target)
        .or_else(|| {
            digests
                .iter()
                .find(|item| item.file_name.eq_ignore_ascii_case(target))
        })
        .map(|item| item.sha256.clone())
}

pub struct VersionResolver<'a> {
    downloads: &'a DownloadClient,
    /// 离线测试用：按完整 URL 提供录制的响应文本，未命中视为请求失败。
    #[cfg(test)]
    fixtures: Option<&'a std::collections::HashMap<String, String>>,
}

impl<'a> VersionResolver<'a> {
    pub fn new(downloads: &'a DownloadClient) -> Self {
        Self {
            downloads,
            #[cfg(test)]
            fixtures: None,
        }
    }

    #[cfg(test)]
    fn with_fixtures(
        downloads: &'a DownloadClient,
        fixtures: &'a std::collections::HashMap<String, String>,
    ) -> Self {
        Self {
            downloads,
            fixtures: Some(fixtures),
        }
    }

    /// 获取可安装的版本列表（从新到旧）。
    pub async fn list_versions(
        &self,
        tool: &ToolDefinition,
        mirror_id: &str,
        mirror_base_url: &str,
    ) -> Vec<VersionEntry> {
        let variables = tool.builtin_variables();
        let mut collected: Vec<VersionEntry> = Vec::new();

        for source in &tool.version.list_sources {
            if !source.mirror_ids.is_empty()
                && !source.mirror_ids.iter().any(|item| item == mirror_id)
            {
                continue;
            }
            let found = self
                .collect_source(source, mirror_base_url, &variables)
                .await;
            for entry in found {
                if entry.version.is_empty() {
                    continue;
                }
                match collected
                    .iter()
                    .position(|item| item.version == entry.version)
                {
                    Some(position) => {
                        if collected[position].download_url.is_none()
                            && entry.download_url.is_some()
                        {
                            collected[position] = entry;
                        }
                    }
                    None => collected.push(entry),
                }
            }
        }

        collected.sort_by(|left, right| compare_versions(&right.version, &left.version).cmp(&0));
        collected
    }

    /// 解析最新版本；全部来源失败时回退到 `version.fallback`。
    pub async fn resolve(
        &self,
        tool: &ToolDefinition,
        mirror_id: &str,
        mirror_base_url: &str,
    ) -> Result<ResolvedVersion, String> {
        let variables = tool.builtin_variables();
        let mut last_error: Option<String> = None;
        for source in &tool.version.sources {
            if !source.mirror_ids.is_empty()
                && !source.mirror_ids.iter().any(|item| item == mirror_id)
            {
                continue;
            }
            match self
                .resolve_source(source, mirror_base_url, &variables)
                .await
            {
                Ok(Some(resolved)) if !resolved.version.is_empty() => return Ok(resolved),
                Ok(_) => {}
                Err(error) => last_error = Some(error),
            }
        }

        if let Some(fallback) = &tool.version.fallback {
            return Ok(ResolvedVersion {
                version: fallback.clone(),
                from_fallback: true,
                note: Some("无法从镜像获取最新版本".to_string()),
                download_url: None,
                digests: Vec::new(),
            });
        }

        // 附带最后一次来源错误，便于区分限流、超时与地址错误。
        match last_error {
            Some(detail) => Err(format!(
                "无法获取 {} 的版本信息，请检查网络或镜像地址（{detail}）",
                tool.name
            )),
            None => Err(format!(
                "无法获取 {} 的版本信息，请检查网络或镜像地址",
                tool.name
            )),
        }
    }

    async fn collect_source(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Vec<VersionEntry> {
        match source.kind {
            SourceType::Json => self.collect_json(source, mirror_base_url, variables).await,
            SourceType::Listing => {
                self.collect_listing(source, mirror_base_url, variables)
                    .await
            }
            SourceType::TextRegex => self.collect_text(source, mirror_base_url, variables).await,
            SourceType::GithubRelease => {
                self.collect_github_releases(source, mirror_base_url, variables)
                    .await
            }
            SourceType::JsonIndex => {
                self.collect_json_index(source, mirror_base_url, variables)
                    .await
            }
            SourceType::Constant => source
                .value
                .clone()
                .filter(|value| !value.is_empty())
                .map(|version| {
                    vec![VersionEntry {
                        version,
                        download_url: None,
                        digests: Vec::new(),
                    }]
                })
                .unwrap_or_default(),
        }
    }

    async fn resolve_source(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Result<Option<ResolvedVersion>, String> {
        match source.kind {
            SourceType::Json => self.resolve_json(source, mirror_base_url, variables).await,
            SourceType::Listing => {
                self.resolve_listing(source, mirror_base_url, variables)
                    .await
            }
            SourceType::TextRegex => self.resolve_text(source, mirror_base_url, variables).await,
            SourceType::GithubRelease => {
                self.resolve_github_release(source, mirror_base_url, variables)
                    .await
            }
            SourceType::Constant => Ok(Some(ResolvedVersion {
                version: source.value.clone().unwrap_or_default(),
                from_fallback: false,
                note: None,
                download_url: None,
                digests: Vec::new(),
            })),
            SourceType::JsonIndex => Ok(None),
        }
    }

    async fn fetch(&self, url: &str) -> Result<String, String> {
        #[cfg(test)]
        if let Some(fixtures) = self.fixtures {
            return fixtures
                .get(url)
                .cloned()
                .ok_or_else(|| format!("未录制的地址：{url}"));
        }
        self.downloads
            .get_string(url, FETCH_TIMEOUT)
            .await
            .map_err(|error| error.to_string())
    }

    async fn exists(&self, url: &str) -> bool {
        #[cfg(test)]
        if let Some(fixtures) = self.fixtures {
            return fixtures.contains_key(url);
        }
        self.downloads.exists(url, Duration::from_secs(20)).await
    }

    async fn resolve_json(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Result<Option<ResolvedVersion>, String> {
        for template in &source.urls {
            let url = render(template, mirror_base_url, variables, &[])?;
            let Ok(text) = self.fetch(&url).await else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let items = json_items(&data, source.root.as_deref());
            if items.is_empty() {
                continue;
            }

            let filtered: Vec<&Value> = items
                .into_iter()
                .filter(|item| matches_filters(item, &source.filters))
                .filter(|item| {
                    source.download_field.is_none() || download_field(item, source).is_some()
                })
                .collect();
            if filtered.is_empty() {
                continue;
            }

            let Some(selected) = select_item(&filtered, source) else {
                continue;
            };
            let output_path = source
                .output
                .as_deref()
                .or(source.sort_by.as_deref())
                .unwrap_or("");
            let raw = if output_path.is_empty() {
                Some(selected)
            } else {
                json_path(selected, output_path)
            };
            let value = strip_value(value_to_text(raw), source);
            if value.is_empty() {
                continue;
            }
            return Ok(Some(ResolvedVersion {
                version: value,
                from_fallback: false,
                note: None,
                download_url: download_field(selected, source),
                digests: extract_digests(selected),
            }));
        }
        Ok(None)
    }

    async fn resolve_listing(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Result<Option<ResolvedVersion>, String> {
        let Some(pattern) = source.pattern.as_deref() else {
            return Ok(None);
        };
        let Ok(regex) = build_regex(pattern) else {
            return Ok(None);
        };

        for template in &source.urls {
            let url = render(template, mirror_base_url, variables, &[])?;
            let Ok(text) = self.fetch(&url).await else {
                continue;
            };
            let mut versions: Vec<String> = Vec::new();
            for candidate in listing_candidates(&text) {
                if let Some(value) = first_capture(&regex, &candidate) {
                    if !value.is_empty() && !versions.contains(&value) {
                        versions.push(value);
                    }
                }
            }
            if versions.is_empty() {
                continue;
            }
            versions.sort_by(|left, right| compare_versions(right, left).cmp(&0));

            if let Some(probe) = &source.probe {
                let limit = if probe.limit <= 0 {
                    versions.len()
                } else {
                    probe.limit as usize
                };
                for version in versions.iter().take(limit) {
                    let probe_url = render(
                        &probe.url,
                        mirror_base_url,
                        variables,
                        &[("version".to_string(), version.clone())],
                    )?;
                    if self.exists(&probe_url).await {
                        return Ok(Some(ResolvedVersion {
                            version: version.clone(),
                            from_fallback: false,
                            note: None,
                            download_url: None,
                            digests: Vec::new(),
                        }));
                    }
                }
            }

            return Ok(Some(ResolvedVersion {
                version: versions[0].clone(),
                from_fallback: false,
                note: None,
                download_url: None,
                digests: Vec::new(),
            }));
        }
        Ok(None)
    }

    async fn resolve_text(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Result<Option<ResolvedVersion>, String> {
        let Some(pattern) = source.pattern.as_deref() else {
            return Ok(None);
        };
        let Ok(regex) = build_regex(pattern) else {
            return Ok(None);
        };

        for template in &source.urls {
            let url = render(template, mirror_base_url, variables, &[])?;
            let Ok(text) = self.fetch(&url).await else {
                continue;
            };

            let mut matches: Vec<(String, String)> = Vec::new();
            for captures in regex.captures_iter(&text) {
                let mut value = capture_value(&captures);
                if source.first_token {
                    value = value
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                }
                if value.is_empty() {
                    continue;
                }
                let matched = captures
                    .get(0)
                    .map(|item| item.as_str().to_string())
                    .unwrap_or_else(|| value.clone());
                matches.push((value, matched));
            }
            if matches.is_empty() {
                continue;
            }

            let mut selected = matches[0].clone();
            if matches!(source.order, SourceOrder::Max | SourceOrder::Min) {
                let mut sorted = matches.clone();
                sorted.sort_by(|left, right| compare_versions(&left.0, &right.0).cmp(&0));
                selected = match source.order {
                    SourceOrder::Min => sorted[0].clone(),
                    _ => sorted[sorted.len() - 1].clone(),
                };
            }

            let download_url = template_download_url(
                source,
                mirror_base_url,
                variables,
                &selected.0,
                &selected.1,
            )?;
            return Ok(Some(ResolvedVersion {
                version: selected.0,
                from_fallback: false,
                note: None,
                download_url,
                digests: Vec::new(),
            }));
        }
        Ok(None)
    }

    async fn resolve_github_release(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Result<Option<ResolvedVersion>, String> {
        let Some(asset_pattern) = source.asset_pattern.as_deref() else {
            return Ok(None);
        };
        let Ok(asset_regex) = build_regex(asset_pattern) else {
            return Ok(None);
        };
        let Some(download_template) = source.download_url.as_deref() else {
            return Ok(None);
        };

        if let Some(listing) = source.listing.as_deref().filter(|item| !item.is_empty()) {
            if let Ok(url) = render(listing, mirror_base_url, variables, &[]) {
                if let Ok(text) = self.fetch(&url).await {
                    for asset in href_candidates(&text) {
                        let Some(version) = first_capture(&asset_regex, &asset) else {
                            continue;
                        };
                        if version.is_empty() {
                            continue;
                        }
                        let download_url = render(
                            download_template,
                            mirror_base_url,
                            variables,
                            &[("asset".to_string(), asset)],
                        )?;
                        return Ok(Some(ResolvedVersion {
                            version,
                            from_fallback: false,
                            note: None,
                            download_url: Some(download_url),
                            digests: Vec::new(),
                        }));
                    }
                }
            }
        }

        if let Some(api) = source.api.as_deref().filter(|item| !item.is_empty()) {
            let text = self.fetch(api).await?;
            let Ok(data) = serde_json::from_str::<Value>(&text) else {
                return Ok(None);
            };
            if !data.is_object() {
                return Ok(None);
            }
            let tag = data
                .get("tag_name")
                .map(value_to_string)
                .unwrap_or_default();
            let Some(assets) = data.get("assets").and_then(Value::as_array) else {
                return Ok(None);
            };
            for asset in assets {
                let name = asset.get("name").map(value_to_string).unwrap_or_default();
                let Some(version) = first_capture(&asset_regex, &name) else {
                    continue;
                };
                if version.is_empty() {
                    continue;
                }
                let download_url = render(
                    download_template,
                    mirror_base_url,
                    variables,
                    &[
                        ("tag".to_string(), tag.clone()),
                        ("asset".to_string(), name),
                    ],
                )?;
                return Ok(Some(ResolvedVersion {
                    version,
                    from_fallback: false,
                    note: None,
                    download_url: Some(download_url),
                    digests: extract_digests(asset),
                }));
            }
        }

        Ok(None)
    }

    async fn collect_json(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Vec<VersionEntry> {
        let mut entries = Vec::new();
        for template in &source.urls {
            let Ok(url) = render(template, mirror_base_url, variables, &[]) else {
                continue;
            };
            let Ok(text) = self.fetch(&url).await else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            for item in json_items(&data, source.root.as_deref()) {
                if !matches_filters(item, &source.filters) {
                    continue;
                }
                let output_path = source
                    .output
                    .as_deref()
                    .or(source.sort_by.as_deref())
                    .unwrap_or("");
                let raw = if output_path.is_empty() {
                    Some(item)
                } else {
                    json_path(item, output_path)
                };
                let value = strip_value(value_to_text(raw), source);
                if value.is_empty() {
                    continue;
                }
                let download_url = download_field(item, source);
                if source.download_field.is_some() && download_url.is_none() {
                    continue;
                }
                entries.push(VersionEntry {
                    version: value,
                    download_url,
                    digests: extract_digests(item),
                });
            }
        }
        entries
    }

    async fn collect_listing(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Vec<VersionEntry> {
        let Some(pattern) = source.pattern.as_deref() else {
            return Vec::new();
        };
        let Ok(regex) = build_regex(pattern) else {
            return Vec::new();
        };

        let mut entries = Vec::new();
        for template in &source.urls {
            let Ok(url) = render(template, mirror_base_url, variables, &[]) else {
                continue;
            };
            let Ok(text) = self.fetch(&url).await else {
                continue;
            };
            let mut versions: Vec<String> = Vec::new();
            for candidate in listing_candidates(&text) {
                for captures in regex.captures_iter(&candidate) {
                    let value = capture_value(&captures);
                    if !value.is_empty() && !versions.contains(&value) {
                        versions.push(value);
                    }
                }
            }
            if versions.is_empty() {
                continue;
            }
            for version in versions {
                let download_url = match source.download_url.as_deref() {
                    Some(template) => render(
                        template,
                        mirror_base_url,
                        variables,
                        &[("version".to_string(), version.clone())],
                    )
                    .ok(),
                    None => None,
                };
                entries.push(VersionEntry {
                    version,
                    download_url,
                    digests: Vec::new(),
                });
            }
        }
        entries
    }

    async fn collect_text(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Vec<VersionEntry> {
        let Some(pattern) = source.pattern.as_deref() else {
            return Vec::new();
        };
        let Ok(regex) = build_regex(pattern) else {
            return Vec::new();
        };

        let mut entries = Vec::new();
        for template in &source.urls {
            let Ok(url) = render(template, mirror_base_url, variables, &[]) else {
                continue;
            };
            let Ok(text) = self.fetch(&url).await else {
                continue;
            };
            let mut versions: Vec<(String, String)> = Vec::new();
            for captures in regex.captures_iter(&text) {
                let mut value = capture_value(&captures);
                if source.first_token {
                    value = value
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_string();
                }
                if value.is_empty() {
                    continue;
                }
                let matched = captures
                    .get(0)
                    .map(|item| item.as_str().to_string())
                    .unwrap_or_else(|| value.clone());
                if !versions.iter().any(|(item, _)| item == &value) {
                    versions.push((value, matched));
                }
            }
            if versions.is_empty() {
                continue;
            }
            for (version, matched) in versions {
                let download_url =
                    template_download_url(source, mirror_base_url, variables, &version, &matched)
                        .ok()
                        .flatten();
                entries.push(VersionEntry {
                    version,
                    download_url,
                    digests: Vec::new(),
                });
            }
        }
        entries
    }

    async fn collect_github_releases(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Vec<VersionEntry> {
        let Some(asset_pattern) = source.asset_pattern.as_deref() else {
            return Vec::new();
        };
        let Ok(asset_regex) = build_regex(asset_pattern) else {
            return Vec::new();
        };
        let Some(download_template) = source.download_url.as_deref() else {
            return Vec::new();
        };

        let mut entries: Vec<VersionEntry> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        let mut add = |version: String,
                       download_url: Option<String>,
                       digests: Vec<crate::version::VersionDigest>| {
            if version.is_empty() || seen.contains(&version) {
                return;
            }
            seen.push(version.clone());
            entries.push(VersionEntry {
                version,
                download_url,
                digests,
            });
        };

        if let Some(api) = source.api.as_deref().filter(|item| !item.is_empty()) {
            if let Ok(text) = self.fetch(api).await {
                if let Ok(data) = serde_json::from_str::<Value>(&text) {
                    let releases: Vec<&Value> = match &data {
                        Value::Array(items) => items.iter().collect(),
                        Value::Object(_) => vec![&data],
                        _ => Vec::new(),
                    };
                    for release in releases {
                        if release.get("draft").and_then(Value::as_bool) == Some(true)
                            || release.get("prerelease").and_then(Value::as_bool) == Some(true)
                        {
                            continue;
                        }
                        let tag = release
                            .get("tag_name")
                            .map(value_to_string)
                            .unwrap_or_default();
                        let Some(assets) = release.get("assets").and_then(Value::as_array) else {
                            continue;
                        };
                        for asset in assets {
                            let name = asset.get("name").map(value_to_string).unwrap_or_default();
                            let Some(version) = first_capture(&asset_regex, &name) else {
                                continue;
                            };
                            if version.is_empty() {
                                continue;
                            }
                            let download_url = render(
                                download_template,
                                mirror_base_url,
                                variables,
                                &[
                                    ("tag".to_string(), tag.clone()),
                                    ("asset".to_string(), name),
                                ],
                            )
                            .ok();
                            add(version, download_url, extract_digests(asset));
                            break;
                        }
                    }
                }
            }
        }

        if let Some(listing) = source.listing.as_deref().filter(|item| !item.is_empty()) {
            if let Ok(url) = render(listing, mirror_base_url, variables, &[]) {
                if let Ok(text) = self.fetch(&url).await {
                    for asset in href_candidates(&text) {
                        let Some(version) = first_capture(&asset_regex, &asset) else {
                            continue;
                        };
                        let download_url = render(
                            download_template,
                            mirror_base_url,
                            variables,
                            &[("asset".to_string(), asset)],
                        )
                        .ok();
                        add(version, download_url, Vec::new());
                    }
                }
            }
        }

        entries
    }

    async fn collect_json_index(
        &self,
        source: &VersionSource,
        mirror_base_url: &str,
        variables: &[(String, String)],
    ) -> Vec<VersionEntry> {
        let (Some(child_field), Some(child_root)) =
            (source.child_url.as_deref(), source.child_root.as_deref())
        else {
            return Vec::new();
        };
        let output_path = source.output.as_deref().unwrap_or("");

        let mut entries = Vec::new();
        for template in &source.urls {
            let Ok(url) = render(template, mirror_base_url, variables, &[]) else {
                continue;
            };
            let Ok(text) = self.fetch(&url).await else {
                continue;
            };
            let Ok(data) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            for item in json_items(&data, source.root.as_deref()) {
                if !matches_filters(item, &source.filters) {
                    continue;
                }
                let child = json_path(item, child_field)
                    .map(value_to_string)
                    .unwrap_or_default();
                let child = child.trim().to_string();
                if child.is_empty() {
                    continue;
                }
                let Ok(child_text) = self.fetch(&child).await else {
                    continue;
                };
                let Ok(child_data) = serde_json::from_str::<Value>(&child_text) else {
                    continue;
                };
                for child_item in json_items(&child_data, Some(child_root)) {
                    let raw = if output_path.is_empty() {
                        Some(child_item)
                    } else {
                        json_path(child_item, output_path)
                    };
                    let value = strip_value(value_to_text(raw), source);
                    if !value.is_empty() {
                        entries.push(VersionEntry {
                            version: value,
                            download_url: None,
                            digests: extract_digests(child_item),
                        });
                    }
                }
            }
        }
        entries
    }
}

fn render(
    template: &str,
    mirror_base_url: &str,
    variables: &[(String, String)],
    extra: &[(String, String)],
) -> Result<String, String> {
    let mut all: Vec<(String, String)> = variables.to_vec();
    all.push(("mirror".to_string(), path_utils::trim_url(mirror_base_url)));
    all.extend(extra.iter().cloned());
    render_template(template, &all)
}

/// 镜像可达性探测地址：优先使用版本来源中首个引用 `{{mirror}}` 的地址模板，
/// 无法渲染时退回镜像基础地址本身。
pub fn mirror_probe_url(tool: &ToolDefinition, mirror_base_url: &str) -> Option<String> {
    let base = path_utils::trim_url(mirror_base_url);
    if base.is_empty() {
        return None;
    }
    let variables = tool.builtin_variables();
    let mut templates: Vec<&str> = Vec::new();
    for source in tool
        .version
        .sources
        .iter()
        .chain(tool.version.list_sources.iter())
    {
        templates.extend(source.urls.iter().map(String::as_str));
        if let Some(listing) = source.listing.as_deref() {
            templates.push(listing);
        }
        if let Some(api) = source.api.as_deref() {
            templates.push(api);
        }
    }
    for template in templates
        .iter()
        .filter(|template| template.contains("{{mirror}}"))
    {
        if let Ok(url) = render(template, mirror_base_url, &variables, &[]) {
            if url.starts_with("http://") || url.starts_with("https://") {
                return Some(url);
            }
        }
    }
    Some(base)
}

fn build_regex(pattern: &str) -> Result<regex::Regex, String> {
    regex::RegexBuilder::new(pattern)
        .multi_line(true)
        .build()
        .map_err(|error| error.to_string())
}

fn capture_value(captures: &regex::Captures<'_>) -> String {
    let value = if captures.len() > 1 {
        captures.get(1)
    } else {
        captures.get(0)
    };
    value
        .map(|item| item.as_str())
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn first_capture(regex: &regex::Regex, text: &str) -> Option<String> {
    let captures = regex.captures(text)?;
    Some(capture_value(&captures))
}

/// JSON 路径：优先匹配字面量键（如 `releases.json`），再按 `.` 分段。
fn json_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return Some(value);
    }
    if let Value::Object(map) = value {
        if let Some(found) = map.get(path) {
            return Some(found);
        }
    }
    let mut current = value;
    for segment in path.split('.') {
        if segment.is_empty() {
            continue;
        }
        current = current.get(segment)?;
    }
    Some(current)
}

fn json_items<'a>(data: &'a Value, root: Option<&str>) -> Vec<&'a Value> {
    match root {
        None | Some("") => match data {
            Value::Array(items) => items.iter().collect(),
            _ => vec![data],
        },
        Some("list") => match data {
            Value::Array(items) => items.iter().collect(),
            _ => Vec::new(),
        },
        Some("values") => match data {
            Value::Object(map) => map.values().collect(),
            _ => Vec::new(),
        },
        Some(path) => match json_path(data, path) {
            Some(Value::Array(items)) => items.iter().collect(),
            Some(Value::Object(map)) => map.values().collect(),
            _ => Vec::new(),
        },
    }
}

fn matches_filters(item: &Value, filters: &[VersionFilter]) -> bool {
    filters.iter().all(|filter| matches_filter(item, filter))
}

fn matches_filter(item: &Value, filter: &VersionFilter) -> bool {
    let value = json_path(item, &filter.path);
    // 过滤器值来自 YAML，统一转成 JSON 值再比较。
    let expected = filter
        .value
        .as_ref()
        .and_then(|value| serde_json::to_value(value).ok());

    match filter.op {
        crate::models::FilterOp::Exists => {
            let wanted = match &expected {
                Some(Value::Bool(value)) => *value,
                _ => true,
            };
            let present = value.map(|item| !item.is_null()).unwrap_or(false);
            wanted == present
        }
        crate::models::FilterOp::Equals => value_equals(value, expected.as_ref()),
        crate::models::FilterOp::NotEquals => !value_equals(value, expected.as_ref()),
        crate::models::FilterOp::Matches => {
            let (Some(value), Some(pattern)) = (value, expected.as_ref()) else {
                return false;
            };
            let pattern = value_to_string(pattern);
            match build_regex(&pattern) {
                Ok(regex) => regex.is_match(&value_to_string(value)),
                Err(_) => false,
            }
        }
    }
}

fn value_equals(left: Option<&Value>, right: Option<&Value>) -> bool {
    let left_is_bool = left.map(Value::is_boolean).unwrap_or(false);
    let right_is_bool = right.map(Value::is_boolean).unwrap_or(false);
    if left_is_bool || right_is_bool {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left, right) {
        if left.is_number() && right.is_number() {
            return left == right;
        }
    }
    value_string_or_null(left) == value_string_or_null(right)
}

fn value_string_or_null(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "null".to_string(),
        Some(value) => value_to_string(value),
    }
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

fn value_to_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(value)) => value.trim().to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(value)) => value.to_string(),
        Some(_) => String::new(),
    }
}

/// 从版本 API 的单个发布/文件条目中递归提取「文件名 + SHA-256」摘要。
///
/// 兼容常见格式：
/// - GitHub Release：`assets[] = { name, digest: "sha256:..." }`
/// - Go JSON：`files[] = { filename, sha256 }`
/// - Flutter Release JSON：`{ archive, sha256 }`
/// - 其他 JSON：对象含 `sha256` / `checksum` 与 `name` / `filename` / `path`
fn extract_digests(value: &Value) -> Vec<VersionDigest> {
    let mut digests = Vec::new();
    collect_digests(value, &mut digests);
    digests
}

fn collect_digests(value: &Value, out: &mut Vec<VersionDigest>) {
    match value {
        Value::Object(map) => {
            let file_name = [
                "filename", "fileName", "name", "file", "path", "url", "archive",
            ]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_str))
            .map(file_name_of)
            .filter(|name| !name.is_empty());
            if let Some(file_name) = file_name {
                let raw = ["sha256", "sha256sum", "sha256Sum", "checksum", "digest"]
                    .iter()
                    .find_map(|key| map.get(*key).and_then(Value::as_str));
                if let Some(hash) = raw.and_then(normalize_sha256) {
                    push_digest(
                        out,
                        VersionDigest {
                            file_name,
                            sha256: hash,
                        },
                    );
                }
            }
            for child in map.values() {
                collect_digests(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_digests(item, out);
            }
        }
        _ => {}
    }
}

fn push_digest(out: &mut Vec<VersionDigest>, digest: VersionDigest) {
    if digest.sha256.is_empty() || digest.file_name.is_empty() {
        return;
    }
    if !out.iter().any(|item| {
        item.file_name.eq_ignore_ascii_case(&digest.file_name) && item.sha256 == digest.sha256
    }) {
        out.push(digest);
    }
}

fn normalize_sha256(raw: &str) -> Option<String> {
    let value = raw.trim();
    let value = value
        .strip_prefix("sha256:")
        .or_else(|| value.strip_prefix("SHA256:"))
        .unwrap_or(value)
        .trim();
    hash::is_sha256(value).then(|| value.to_lowercase())
}

fn file_name_of(raw: &str) -> String {
    let trimmed = raw.trim().split(['?', '#']).next().unwrap_or_default();
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_string()
}

fn select_item<'a>(items: &[&'a Value], source: &VersionSource) -> Option<&'a Value> {
    if items.is_empty() {
        return None;
    }
    if matches!(source.order, SourceOrder::First) {
        return Some(items[0]);
    }
    let field = source
        .sort_by
        .as_deref()
        .or(source.output.as_deref())
        .unwrap_or("");
    let mut sorted = items.to_vec();
    sorted.sort_by(|left, right| {
        let left_value = json_path(left, field)
            .map(value_to_string)
            .unwrap_or_default();
        let right_value = json_path(right, field)
            .map(value_to_string)
            .unwrap_or_default();
        compare_versions(&left_value, &right_value).cmp(&0)
    });
    match source.order {
        SourceOrder::Min => sorted.first().copied(),
        _ => sorted.last().copied(),
    }
}

fn download_field(item: &Value, source: &VersionSource) -> Option<String> {
    let field = source
        .download_field
        .as_deref()
        .filter(|item| !item.is_empty())?;
    let value = json_path(item, field)?;
    if let Value::Array(entries) = value {
        let pattern = source
            .download_match
            .as_deref()
            .filter(|item| !item.is_empty())?;
        let regex = build_regex(pattern).ok()?;
        for entry in entries {
            let candidates: Vec<String> = match entry {
                Value::Object(map) => map.values().map(value_to_string).collect(),
                Value::Null => Vec::new(),
                other => vec![value_to_string(other)],
            };
            for candidate in candidates {
                if regex.is_match(&candidate) {
                    return Some(candidate);
                }
            }
        }
        return None;
    }
    let text = value_to_text(Some(value));
    if text.is_empty() { None } else { Some(text) }
}

fn strip_value(value: String, source: &VersionSource) -> String {
    let mut result = value;
    if let Some(prefix) = source
        .strip_prefix
        .as_deref()
        .filter(|item| !item.is_empty())
    {
        if let Some(rest) = result.strip_prefix(prefix) {
            result = rest.to_string();
        }
    }
    if let Some(suffix) = source
        .strip_suffix
        .as_deref()
        .filter(|item| !item.is_empty())
    {
        if let Some(rest) = result.strip_suffix(suffix) {
            result = rest.to_string();
        }
    }
    result.trim().to_string()
}

fn template_download_url(
    source: &VersionSource,
    mirror_base_url: &str,
    variables: &[(String, String)],
    version: &str,
    matched: &str,
) -> Result<Option<String>, String> {
    let Some(template) = source
        .download_url
        .as_deref()
        .filter(|item| !item.is_empty())
    else {
        return Ok(None);
    };
    let url = render(
        template,
        mirror_base_url,
        variables,
        &[
            ("version".to_string(), version.to_string()),
            ("match".to_string(), matched.to_string()),
        ],
    )?;
    Ok(Some(url))
}

/// 目录列表候选：JSON 数组、HTML 链接与对象存储 XML 前缀。
fn listing_candidates(text: &str) -> Vec<String> {
    let mut candidates = Vec::new();

    if text.trim_start().starts_with('[') {
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text) {
            for item in items {
                match item {
                    Value::Object(map) => {
                        if let Some(Value::String(name)) = map.get("name") {
                            candidates.push(name.clone());
                        }
                    }
                    Value::String(name) => candidates.push(name),
                    _ => {}
                }
            }
            if !candidates.is_empty() {
                return candidates;
            }
        }
    }

    candidates.extend(href_candidates(text));
    if !candidates.is_empty() {
        return candidates;
    }

    for pattern in [r"<Prefix>([^<]+)</Prefix>", r"<Key>([^<]+)</Key>"] {
        if let Ok(regex) = regex::Regex::new(pattern) {
            for captures in regex.captures_iter(text) {
                if let Some(value) = captures.get(1) {
                    candidates.push(value.as_str().to_string());
                }
            }
        }
    }
    candidates
}

fn href_candidates(text: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Ok(regex) = regex::Regex::new(r#"href="([^"]+)""#) {
        for captures in regex.captures_iter(text) {
            if let Some(value) = captures.get(1) {
                candidates.push(value.as_str().to_string());
            }
        }
    }
    candidates
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::*;
    use crate::registry::ToolRegistry;

    fn fixture(name: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("versions")
            .join(name);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("读取 fixture {} 失败：{error}", path.display()))
    }

    fn registry() -> ToolRegistry {
        let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("toolchains");
        ToolRegistry::load(&assets, None)
    }

    fn versions(entries: &[VersionEntry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.version.as_str()).collect()
    }

    #[test]
    fn compares_versions_with_build_segment() {
        assert!(compare_versions("1.2.3", "1.2.4") < 0);
        assert!(compare_versions("1.10", "1.9") > 0);
        assert_eq!(compare_versions("1.2.3", "1.2.3.0"), 0);
        assert!(compare_versions("21.0.12.1+1", "21.0.12+8") > 0);
        assert!(compare_versions("21.0.12+8", "21.0.12.1+1") < 0);
        assert!(same_major_minor("1.2.3", "1.2.9"));
        assert!(!same_major_minor("1", "1.2"));
    }

    #[test]
    fn renders_mirror_template_for_probe() {
        let registry = registry();
        let node = registry.by_id("node").expect("应存在 node 配置");
        assert_eq!(
            mirror_probe_url(node, "https://mirror.example.com/node/").as_deref(),
            Some("https://mirror.example.com/node/index.json")
        );
        assert!(mirror_probe_url(node, "   ").is_none());
    }

    #[tokio::test]
    async fn node_json_fixture_matches_snapshot() {
        let registry = registry();
        let node = registry.by_id("node").expect("应存在 node 配置");
        let mut fixtures = HashMap::new();
        fixtures.insert(
            "https://mirror.test/node/index.json".to_string(),
            fixture("node-index.json"),
        );
        let downloads = DownloadClient::new().expect("初始化下载客户端失败");
        let resolver = VersionResolver::with_fixtures(&downloads, &fixtures);

        let resolved = resolver
            .resolve(node, "npmmirror", "https://mirror.test/node")
            .await
            .expect("解析最新版本失败");
        assert_eq!(resolved.version, "22.14.0");
        assert!(!resolved.from_fallback);
        assert_eq!(resolved.download_url, None);

        let entries = resolver
            .list_versions(node, "npmmirror", "https://mirror.test/node")
            .await;
        assert_eq!(
            versions(&entries),
            vec!["23.11.0", "22.14.0", "20.19.0", "18.20.8"]
        );
        assert!(entries.iter().all(|entry| entry.download_url.is_none()));
    }

    #[tokio::test]
    async fn node_missing_fixture_falls_back_to_configured_version() {
        let registry = registry();
        let node = registry.by_id("node").expect("应存在 node 配置");
        let fixtures = HashMap::new();
        let downloads = DownloadClient::new().expect("初始化下载客户端失败");
        let resolver = VersionResolver::with_fixtures(&downloads, &fixtures);

        let resolved = resolver
            .resolve(node, "npmmirror", "https://mirror.test/node")
            .await
            .expect("全部来源失败时应回退到 version.fallback");
        assert!(resolved.from_fallback);
        assert_eq!(
            Some(resolved.version.as_str()),
            node.version.fallback.as_deref()
        );
    }

    #[tokio::test]
    async fn python_listing_fixture_matches_snapshot() {
        let registry = registry();
        let python = registry.by_id("python").expect("应存在 python 配置");
        let mut fixtures = HashMap::new();
        fixtures.insert(
            "https://mirror.test/python/".to_string(),
            fixture("python-ftp.html"),
        );
        // 新版本目录存在，但安装包只探测到 3.13.4。
        fixtures.insert(
            "https://mirror.test/python/3.13.4/python-3.13.4-amd64.exe".to_string(),
            String::new(),
        );
        let downloads = DownloadClient::new().expect("初始化下载客户端失败");
        let resolver = VersionResolver::with_fixtures(&downloads, &fixtures);

        let resolved = resolver
            .resolve(python, "npmmirror", "https://mirror.test/python")
            .await
            .expect("解析最新版本失败");
        assert_eq!(resolved.version, "3.13.4");
        assert!(!resolved.from_fallback);

        let entries = resolver
            .list_versions(python, "npmmirror", "https://mirror.test/python")
            .await;
        assert_eq!(versions(&entries), vec!["3.13.5", "3.13.4", "3.12.10"]);
    }

    #[tokio::test]
    async fn go_json_fixture_matches_snapshot() {
        let registry = registry();
        let go = registry.by_id("go").expect("应存在 go 配置");
        let body = fixture("go-dl.json");
        let mut fixtures = HashMap::new();
        fixtures.insert(
            "https://golang.google.cn/dl/?mode=json&include=all".to_string(),
            body.clone(),
        );
        fixtures.insert("https://golang.google.cn/dl/?mode=json".to_string(), body);
        let downloads = DownloadClient::new().expect("初始化下载客户端失败");
        let resolver = VersionResolver::with_fixtures(&downloads, &fixtures);

        let resolved = resolver
            .resolve(go, "aliyun", "https://mirror.test/go")
            .await
            .expect("解析最新版本失败");
        assert_eq!(resolved.version, "1.26.1");
        assert!(!resolved.from_fallback);

        let entries = resolver
            .list_versions(go, "aliyun", "https://mirror.test/go")
            .await;
        assert_eq!(versions(&entries), vec!["1.26.1", "1.26.0", "1.25.9"]);
    }

    #[tokio::test]
    async fn rust_text_and_release_fixtures_match_snapshot() {
        let registry = registry();
        let rust = registry.by_id("rust").expect("应存在 rust 配置");
        let mut fixtures = HashMap::new();
        fixtures.insert(
            "https://mirror.test/rust/dist/channel-rust-stable.toml".to_string(),
            fixture("rust-channel-stable.toml"),
        );
        fixtures.insert(
            "https://api.github.com/repos/rust-lang/rust/releases?per_page=100".to_string(),
            fixture("rust-releases.json"),
        );
        let downloads = DownloadClient::new().expect("初始化下载客户端失败");
        let resolver = VersionResolver::with_fixtures(&downloads, &fixtures);

        let resolved = resolver
            .resolve(rust, "rsproxy", "https://mirror.test/rust")
            .await
            .expect("解析最新版本失败");
        assert_eq!(resolved.version, "1.87.0");
        assert!(!resolved.from_fallback);
        assert_eq!(resolved.download_url, None);

        let entries = resolver
            .list_versions(rust, "rsproxy", "https://mirror.test/rust")
            .await;
        assert_eq!(versions(&entries), vec!["1.86.0", "1.85.1", "1.84.0"]);
    }

    #[tokio::test]
    async fn github_release_fixtures_match_snapshot() {
        let registry = registry();
        let dev_cpp = registry.by_id("dev-cpp").expect("应存在 dev-cpp 配置");
        let mut fixtures = HashMap::new();
        fixtures.insert(
            "https://api.github.com/repos/Embarcadero/Dev-Cpp/releases/latest".to_string(),
            fixture("devcpp-latest.json"),
        );
        fixtures.insert(
            "https://api.github.com/repos/Embarcadero/Dev-Cpp/releases?per_page=100".to_string(),
            fixture("devcpp-releases.json"),
        );
        let downloads = DownloadClient::new().expect("初始化下载客户端失败");
        let resolver = VersionResolver::with_fixtures(&downloads, &fixtures);

        let resolved = resolver
            .resolve(dev_cpp, "ghproxy", "https://mirror.test")
            .await
            .expect("解析最新版本失败");
        assert_eq!(resolved.version, "6.3");
        assert!(!resolved.from_fallback);
        assert_eq!(
            resolved.download_url.as_deref(),
            Some(
                "https://mirror.test/Embarcadero/Dev-Cpp/releases/download/Dev-Cpp_6.3/Embarcadero_Dev-Cpp_6.3_TDM-GCC_9.2_Setup.exe"
            )
        );

        let entries = resolver
            .list_versions(dev_cpp, "ghproxy", "https://mirror.test")
            .await;
        assert_eq!(versions(&entries), vec!["6.3", "6.2"]);
        assert!(entries.iter().all(|entry| entry.download_url.is_some()));
    }

    #[tokio::test]
    async fn dotnet_json_index_fixture_matches_snapshot() {
        let registry = registry();
        let dotnet = registry.by_id("dotnet").expect("应存在 dotnet 配置");
        let base = "https://dotnetcli.blob.core.windows.net/dotnet/release-metadata";
        let mut fixtures = HashMap::new();
        fixtures.insert(
            format!("{base}/releases-index.json"),
            fixture("dotnet-releases-index.json"),
        );
        for channel in ["10.0", "9.0", "8.0"] {
            fixtures.insert(
                format!("{base}/{channel}/releases.json"),
                fixture(&format!("dotnet-releases-{channel}.json")),
            );
        }
        let downloads = DownloadClient::new().expect("初始化下载客户端失败");
        let resolver = VersionResolver::with_fixtures(&downloads, &fixtures);

        let resolved = resolver
            .resolve(dotnet, "official", "https://mirror.test/dotnet")
            .await
            .expect("解析最新版本失败");
        assert_eq!(resolved.version, "10.0.101");
        assert!(!resolved.from_fallback);

        let entries = resolver
            .list_versions(dotnet, "official", "https://mirror.test/dotnet")
            .await;
        assert_eq!(
            versions(&entries),
            vec!["10.0.101", "10.0.100", "9.0.300", "8.0.410"]
        );
    }

    #[test]
    fn extracts_digests_from_github_release_go_json_and_php_metadata() {
        let hash = "4d3d2f2e5f6a7b8c9d0e1f2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e";
        let github = serde_json::json!({
            "tag_name": "v1.0.0",
            "assets": [
                {"name": "demo-win64.zip", "digest": format!("sha256:{hash}")},
                {"name": "demo-linux.tar.gz", "digest": null}
            ]
        });
        let go = serde_json::json!({
            "version": "go1.27.4",
            "files": [
                {"filename": "go1.27.4.windows-amd64.zip", "sha256": hash},
                {"filename": "go1.27.4.windows-amd64.msi", "sha256": hash}
            ]
        });
        let php = serde_json::json!({
            "version": "8.5.13",
            "ts-vs17-x64.zip": {
                "path": "php-8.5.13-Win32-vs17-x64.zip",
                "sha256": hash
            }
        });
        let flutter = serde_json::json!({
            "version": "3.50.1",
            "archive": "stable/windows/flutter_windows_3.50.1-stable.zip",
            "sha256": hash
        });

        assert_eq!(
            digest_for(&extract_digests(&github), "demo-win64.zip").as_deref(),
            Some(hash)
        );
        assert_eq!(
            digest_for(&extract_digests(&github), "demo-linux.tar.gz"),
            None
        );
        assert_eq!(
            digest_for(&extract_digests(&go), "go1.27.4.windows-amd64.zip").as_deref(),
            Some(hash)
        );
        assert_eq!(
            digest_for(&extract_digests(&php), "php-8.5.13-Win32-vs17-x64.zip").as_deref(),
            Some(hash)
        );
        assert_eq!(
            digest_for(
                &extract_digests(&flutter),
                "flutter_windows_3.50.1-stable.zip"
            )
            .as_deref(),
            Some(hash)
        );
        // 非摘要值不应被误识别。
        assert!(extract_digests(&serde_json::json!({"name": "x.zip", "sha256": "abc"})).is_empty());
    }
}
