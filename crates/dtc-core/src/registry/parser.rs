//! 工具链 YAML 解析与校验。
//!
//! 逐条对应 Flutter 版 `tool_config_parser.dart`：字段语义、单值/映射两种写法
//! 兼容方式与中文错误信息保持等价，便于两个版本对照排查。

use std::fmt;

use serde_norway::Value;

use crate::models::*;
use crate::win::hash;
use crate::yaml::{as_list, as_map, bool_value, int_value, named_entries, string_list, string_map};

/// 工具链配置校验失败。
#[derive(Debug, Clone)]
pub struct ToolConfigError {
    pub source: String,
    pub errors: Vec<String>,
}

impl ToolConfigError {
    pub fn new(source: impl Into<String>, errors: Vec<String>) -> Self {
        Self {
            source: source.into(),
            errors,
        }
    }
}

impl fmt::Display for ToolConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let joined = self
            .errors
            .iter()
            .map(|error| format!("{}：{}", self.source, error))
            .collect::<Vec<_>>()
            .join("；");
        formatter.write_str(&joined)
    }
}

impl std::error::Error for ToolConfigError {}

/// 解析单个工具链配置；收集全部错误后一次性返回。
pub fn parse(content: &str, source: &str) -> Result<ToolDefinition, ToolConfigError> {
    let raw: Value = match serde_norway::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            return Err(ToolConfigError::new(
                source,
                vec![format!("YAML 解析失败：{error}")],
            ));
        }
    };

    let Some(map) = as_map(Some(&raw)) else {
        return Err(ToolConfigError::new(
            source,
            vec!["顶层必须是键值映射".to_string()],
        ));
    };

    let mut errors: Vec<String> = Vec::new();

    if map.text("schema").as_deref() != Some("1") {
        errors.push("缺少或不受支持的 schema，应为 schema: 1".to_string());
    }

    let id = map.text("id").unwrap_or_default();
    if id.is_empty() {
        errors.push("缺少 id".to_string());
    } else if !is_valid_id(&id) {
        errors.push("id 只能包含小写字母、数字、- 和 _".to_string());
    }

    let name = map.text("name").unwrap_or_default();
    if name.is_empty() {
        errors.push("缺少 name".to_string());
    }

    let description = map.text("description").unwrap_or_default();
    let category_text = map
        .text("category")
        .unwrap_or_else(|| "runtime".to_string());
    let category = Category::from_name(&category_text);
    if category.is_none() {
        errors.push(format!(
            "category 不受支持：{category_text}（可选 {}）",
            CATEGORY_NAMES.join("/")
        ));
    }

    let icon_asset = match map.text("icon") {
        Some(icon) if !icon.is_empty() => {
            if icon.starts_with("assets/")
                || icon.starts_with("http://")
                || icon.starts_with("https://")
            {
                icon
            } else {
                format!("assets/icons/{icon}")
            }
        }
        _ => String::new(),
    };
    let homepage = map.text("homepage").unwrap_or_default();

    let detect = as_map(map.get("detect")).unwrap_or_default();
    let executable = detect.text("executable").unwrap_or_default();
    if executable.is_empty() {
        errors.push("缺少 detect.executable".to_string());
    }
    let version_args = string_list(detect.get("versionArgs"));
    let version_regex = detect.text("versionRegex");
    let detect_version = !bool_value(detect.get("skipVersion")).unwrap_or(false);
    let known_paths = string_list(detect.get("knownPaths"));
    let managed_bin_relative = detect.text("managedBin").unwrap_or_default();

    let version = parse_version(map.get("version"), &mut errors);
    let artifacts = parse_artifacts(map.get("artifacts"), &mut errors, "artifacts");
    let install = parse_install(map.get("install"), &mut errors);
    let uninstall = parse_uninstall(map.get("uninstall"));
    let shortcut = parse_shortcut(map.get("shortcut"), &mut errors);
    let package_sources =
        parse_package_sources(map.get("packageSources"), map.get("mirrorEnv"), &mut errors);
    let extensions = parse_extensions(map.get("extensions"), &mut errors);
    let addons = parse_addons(map.get("addons"), &mut errors);
    let extension_args = string_list(map.get("extensionArgs"));
    let locale_file = map.text("localeFile");
    let install_warnings = string_list(map.get("warnings"));
    let supports_version_input = bool_value(map.get("allowVersionInput")).unwrap_or(true);

    let variables = {
        let (variables, invalid) = string_map(map.get("variables"));
        for key in invalid {
            errors.push(format!("variables.{key} 必须是字符串"));
        }
        variables
    };
    let requires = string_list(map.get("requires"));

    let mirrors = parse_mirrors(map.get("mirrors"), &mut errors);
    let default_mirror_id = map.text("defaultMirror");
    if let Some(default_id) = &default_mirror_id {
        if !mirrors.iter().any(|mirror| &mirror.id == default_id) {
            errors.push(format!("defaultMirror 未在 mirrors 中定义：{default_id}"));
        }
    }

    if !errors.is_empty() {
        return Err(ToolConfigError::new(source, errors));
    }

    Ok(ToolDefinition {
        id,
        name,
        description,
        category: category.expect("已校验类别"),
        icon_asset,
        executable,
        version_args,
        version_regex,
        detect_version,
        known_paths,
        managed_bin_relative,
        homepage,
        mirrors,
        default_mirror_id,
        version,
        artifacts,
        install,
        uninstall,
        package_sources,
        extensions,
        addons,
        extension_args,
        locale_file,
        install_warnings,
        shortcut,
        supports_version_input,
        variables,
        requires,
        order: int_value(map.get("order")).unwrap_or(0),
        source_path: Some(source.to_string()),
    })
}

fn is_valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() || first.is_ascii_digit() => {}
        _ => return false,
    }
    chars.all(|item| {
        item.is_ascii_lowercase() || item.is_ascii_digit() || item == '-' || item == '_'
    })
}

fn non_empty(value: &Option<String>) -> bool {
    value
        .as_deref()
        .map(|item| !item.is_empty())
        .unwrap_or(false)
}

fn parse_version(raw: Option<&Value>, errors: &mut Vec<String>) -> VersionSpec {
    let Some(map) = as_map(raw) else {
        errors.push("缺少 version".to_string());
        return VersionSpec::default();
    };

    let fallback = map.text("fallback");

    let mut parts = Vec::new();
    if let Some(parts_map) = as_map(map.get("parts")) {
        for (name, value) in parts_map.entries() {
            let part_map = as_map(Some(value));
            let pattern = part_map.as_ref().and_then(|item| item.text("pattern"));
            match pattern {
                Some(pattern) if !pattern.is_empty() => {
                    parts.push((
                        name.clone(),
                        VersionPart {
                            pattern,
                            default_value: part_map.as_ref().and_then(|item| item.text("default")),
                        },
                    ));
                }
                _ => errors.push(format!("version.parts.{name} 缺少 pattern")),
            }
        }
    }

    let sources = parse_sources(map.get("sources"), errors, "version.sources");

    let mut list_sources = Vec::new();
    if map
        .get("list")
        .is_some_and(|value| !matches!(value, Value::Null))
    {
        let entries = as_list(map.get("list"));
        if entries.is_empty() {
            errors.push("version.list 必须是非空列表".to_string());
        } else {
            for (index, item) in entries.iter().enumerate() {
                if let Some(source) = parse_source(item, errors, index, "version.list") {
                    list_sources.push(source);
                }
            }
        }
    }

    VersionSpec {
        fallback,
        sources,
        list_sources,
        parts,
    }
}

fn parse_sources(
    raw: Option<&Value>,
    errors: &mut Vec<String>,
    prefix: &str,
) -> Vec<VersionSource> {
    let entries = as_list(raw);
    if entries.is_empty() {
        errors.push(format!("{prefix} 不能为空"));
        return Vec::new();
    }
    let mut result = Vec::new();
    for (index, item) in entries.iter().enumerate() {
        if let Some(source) = parse_source(item, errors, index, prefix) {
            result.push(source);
        }
    }
    result
}

fn parse_source(
    raw: &Value,
    errors: &mut Vec<String>,
    index: usize,
    prefix: &str,
) -> Option<VersionSource> {
    let context = format!("{prefix}[{index}]");
    let Some(map) = as_map(Some(raw)) else {
        errors.push(format!("{context} 必须是键值映射"));
        return None;
    };

    let type_text = map.text("type").unwrap_or_default();
    let Some(kind) = SourceType::from_name(&type_text) else {
        errors.push(format!("{context}.type 不受支持：{type_text}"));
        return None;
    };

    let mut urls = string_list(map.get("urls"));
    if urls.is_empty() {
        if let Some(single) = map.text_non_empty("url") {
            urls.push(single);
        }
    }

    let mut filters = Vec::new();
    for entry in as_list(map.get("filters")) {
        let filter_map = as_map(Some(entry));
        let path = filter_map
            .as_ref()
            .and_then(|item| item.text("path"))
            .filter(|item| !item.is_empty());
        let Some(path) = path else {
            errors.push(format!("{context}.filters 项缺少 path"));
            continue;
        };
        let mut matched = false;
        for op in FilterOp::ALL {
            if let Some(value) = filter_map.as_ref().and_then(|item| item.get(op.as_str())) {
                filters.push(VersionFilter {
                    path: path.clone(),
                    op,
                    value: Some(value.clone()),
                });
                matched = true;
            }
        }
        if !matched {
            errors.push(format!(
                "{context}.filters（{path}）需要 equals/notEquals/exists/matches"
            ));
        }
    }

    let order_text = map.text("order").unwrap_or_else(|| "first".to_string());
    let order = match SourceOrder::from_name(&order_text) {
        Some(order) => order,
        None => {
            errors.push(format!("{context}.order 只能是 max/min/first"));
            SourceOrder::First
        }
    };

    let mut probe = None;
    if let Some(probe_map) = as_map(map.get("probe")) {
        match probe_map.text_non_empty("url") {
            Some(url) => {
                probe = Some(ProbeSpec {
                    url,
                    limit: int_value(probe_map.get("limit")).unwrap_or(6),
                });
            }
            None => errors.push(format!("{context}.probe 缺少 url")),
        }
    }

    let pattern = map.text("pattern");
    let listing = map.text("listing");
    let api = map.text("api");
    let asset_pattern = map.text("assetPattern");
    let download_url = map.text("downloadUrl");
    let constant = map.text("value");
    let child_url = map.text("childUrl");
    let child_root = map.text("childRoot");

    match kind {
        SourceType::Json | SourceType::Listing | SourceType::TextRegex => {
            if urls.is_empty() {
                errors.push(format!("{context}.urls 不能为空"));
            }
            if matches!(kind, SourceType::Listing | SourceType::TextRegex) && !non_empty(&pattern) {
                errors.push(format!("{context} 缺少 pattern"));
            }
        }
        SourceType::GithubRelease => {
            if !non_empty(&asset_pattern) {
                errors.push(format!("{context} 缺少 assetPattern"));
            }
            if !non_empty(&download_url) {
                errors.push(format!("{context} 缺少 downloadUrl"));
            }
            if !non_empty(&listing) && !non_empty(&api) {
                errors.push(format!("{context} 需要 listing 或 api"));
            }
        }
        SourceType::JsonIndex => {
            if urls.is_empty() {
                errors.push(format!("{context}.urls 不能为空"));
            }
            if !non_empty(&child_url) {
                errors.push(format!("{context} 缺少 childUrl"));
            }
            if !non_empty(&child_root) {
                errors.push(format!("{context} 缺少 childRoot"));
            }
            if !non_empty(&map.text("output")) {
                errors.push(format!("{context} 缺少 output"));
            }
        }
        SourceType::Constant => {
            if !non_empty(&constant) {
                errors.push(format!("{context} 缺少 value"));
            }
        }
    }

    Some(VersionSource {
        kind,
        mirror_ids: string_list(map.get("mirrorIds")),
        urls,
        root: map.text("root"),
        filters,
        sort_by: map.text("sortBy"),
        output: map.text("output"),
        strip_prefix: map.text("stripPrefix"),
        strip_suffix: map.text("stripSuffix"),
        order,
        pattern,
        first_token: bool_value(map.get("firstToken")).unwrap_or(false),
        probe,
        listing,
        api,
        asset_pattern,
        download_url,
        download_field: map.text("download"),
        download_match: map.text("downloadMatch"),
        value: constant,
        child_url,
        child_root,
    })
}

fn parse_artifacts(
    raw: Option<&Value>,
    errors: &mut Vec<String>,
    context: &str,
) -> Vec<(InstallScope, ArtifactConfig)> {
    let mut result = Vec::new();
    let Some(map) = as_map(raw) else {
        return result;
    };

    for scope in InstallScope::ALL {
        let Some(scope_map) = as_map(map.get(scope.as_str())) else {
            continue;
        };
        let file_name = scope_map.text("fileName");
        let url = scope_map.text("url");
        if !non_empty(&file_name) && !non_empty(&url) {
            errors.push(format!(
                "{context}.{} 至少需要 fileName 或 url",
                scope.as_str()
            ));
            continue;
        }
        let sha256 = parse_sha256(
            scope_map.text("sha256").as_deref(),
            errors,
            &format!("{context}.{}.sha256", scope.as_str()),
        );
        let checksums = parse_checksums(
            scope_map.get("checksums"),
            errors,
            &format!("{context}.{}.checksums", scope.as_str()),
        );
        result.push((
            scope,
            ArtifactConfig {
                file_name,
                url,
                sha256,
                checksums,
            },
        ));
    }
    result
}

/// 解析固定哈希或哈希模板：不含模板变量时必须是 64 位十六进制 SHA-256。
fn parse_sha256(raw: Option<&str>, errors: &mut Vec<String>, context: &str) -> Option<String> {
    let value = raw?.trim();
    if value.is_empty() {
        return None;
    }
    if !value.contains("{{") {
        if !hash::is_sha256(value) {
            errors.push(format!("{context} 必须是 64 位十六进制 SHA-256"));
            return None;
        }
        return Some(value.to_ascii_lowercase());
    }
    Some(value.to_string())
}

fn parse_checksums(
    raw: Option<&Value>,
    errors: &mut Vec<String>,
    context: &str,
) -> Option<ChecksumConfig> {
    let map = as_map(raw)?;
    let url = map.text("url").filter(|value| !value.is_empty());
    let Some(url) = url else {
        errors.push(format!("{context} 缺少 url"));
        return None;
    };
    Some(ChecksumConfig {
        url,
        file: map.text("file").filter(|value| !value.is_empty()),
    })
}

fn parse_install(
    raw: Option<&Value>,
    errors: &mut Vec<String>,
) -> Vec<(InstallScope, InstallActionConfig)> {
    let mut result = Vec::new();
    let Some(map) = as_map(raw) else {
        errors.push("缺少 install".to_string());
        return result;
    };

    for scope in InstallScope::ALL {
        let context = format!("install.{}", scope.as_str());
        let Some(action) = as_map(map.get(scope.as_str())) else {
            continue;
        };

        let mode_text = action.text("mode").unwrap_or_default();
        let Some(mode) = InstallMode::from_name(&mode_text) else {
            errors.push(format!(
                "{context}.mode 不受支持：{mode_text}（可选 portable/installer/manager）"
            ));
            continue;
        };

        let manager = action.text("manager");
        if mode == InstallMode::Manager {
            match manager.as_deref() {
                Some(name) if ManagerKind::from_name(name).is_some() => {}
                Some(name) if !name.trim().is_empty() => errors.push(format!(
                    "{context}.manager 不受支持：{name}（可选 {}）",
                    MANAGER_NAMES.join("/")
                )),
                _ => errors.push(format!("{context} 缺少 manager")),
            }
        }

        let executable = action.text("executable");
        let args = string_list(action.get("args"));
        let env = parse_string_map(action.get("env"), errors, &format!("{context}.env"));

        let mut config_file = None;
        if let Some(config_map) = as_map(action.get("configFile")) {
            let from = config_map.text("from");
            let to = config_map.text("to");
            if !non_empty(&from) || !non_empty(&to) {
                errors.push(format!("{context}.configFile 需要 from 和 to"));
            } else {
                config_file = Some(ConfigFileSpec {
                    from: from.unwrap_or_default(),
                    to: to.unwrap_or_default(),
                });
            }
        }

        result.push((
            scope,
            InstallActionConfig {
                mode,
                manager,
                executable,
                args,
                env,
                config_file,
                path: action.text("path"),
                base_dir: action.text("baseDir"),
                backup: bool_value(action.get("backup")).unwrap_or(false)
                    || action.text("backupDir").is_some(),
                backup_dir: action.text("backupDir"),
            },
        ));
    }

    if result.is_empty() {
        errors.push("install 需要至少声明 user 或 system 之一".to_string());
    }
    result
}

fn parse_uninstall(raw: Option<&Value>) -> Option<UninstallSpec> {
    let map = as_map(raw)?;
    Some(UninstallSpec {
        display_name: map.text("displayName"),
        args: string_list(map.get("args")),
        script: map.text("script"),
        env_keys: string_list(map.get("envKeys")),
    })
}

fn parse_shortcut(raw: Option<&Value>, errors: &mut Vec<String>) -> Option<ShortcutConfig> {
    let map = as_map(raw)?;
    let target = map.text("target");
    if !non_empty(&target) {
        errors.push("shortcut 缺少 target".to_string());
        return None;
    }
    Some(ShortcutConfig {
        target: target.unwrap_or_default(),
        name: map.text_non_empty("name"),
        args: string_list(map.get("args")),
        desktop: bool_value(map.get("desktop")).unwrap_or(true),
    })
}

fn parse_mirrors(raw: Option<&Value>, errors: &mut Vec<String>) -> Vec<MirrorOption> {
    let mut mirrors = Vec::new();
    let mut entry_count = 0usize;

    if matches!(raw, Some(Value::Mapping(_))) {
        if let Some(map) = as_map(raw) {
            for (key, value) in map.entries() {
                if as_map(Some(value)).is_none() {
                    errors.push(format!("mirrors.{key} 必须是键值映射"));
                } else {
                    let fallback_id = if as_map(Some(value))
                        .map(|item| item.contains("id"))
                        .unwrap_or(false)
                    {
                        None
                    } else {
                        Some(key.as_str())
                    };
                    if let Some(mirror) = parse_mirror(value, errors, entry_count, fallback_id) {
                        mirrors.push(mirror);
                    }
                }
                entry_count += 1;
            }
        }
    } else {
        for item in as_list(raw) {
            if let Some(mirror) = parse_mirror(item, errors, entry_count, None) {
                mirrors.push(mirror);
            }
            entry_count += 1;
        }
    }

    if entry_count == 0 {
        errors.push("mirrors 不能为空".to_string());
    }
    mirrors
}

fn parse_mirror(
    raw: &Value,
    errors: &mut Vec<String>,
    index: usize,
    fallback_id: Option<&str>,
) -> Option<MirrorOption> {
    let context = format!("mirrors[{index}]");
    let Some(map) = as_map(Some(raw)) else {
        errors.push(format!("{context} 必须是键值映射"));
        return None;
    };

    let id = if map.contains("id") {
        map.text("id").unwrap_or_default()
    } else {
        fallback_id.unwrap_or_default().to_string()
    };
    let name = map.text("name").unwrap_or_default();
    let base_url = map.text("baseUrl").unwrap_or_default();

    if id.is_empty() {
        errors.push(format!("{context} 缺少 id"));
    }
    if name.is_empty() {
        errors.push(format!("{context} 缺少 name"));
    }
    if base_url.is_empty() {
        errors.push(format!("{context} 缺少 baseUrl"));
    } else if !base_url.starts_with("https://") && !base_url.starts_with("http://") {
        errors.push(format!("{context}.baseUrl 必须是 http(s) 地址"));
    }

    let artifacts = parse_artifacts(
        map.get("artifacts"),
        errors,
        &format!("{context}.artifacts"),
    );

    if id.is_empty() || name.is_empty() || base_url.is_empty() {
        return None;
    }

    Some(MirrorOption {
        id,
        name,
        base_url,
        note: map.text("note"),
        artifacts,
    })
}

fn parse_package_sources(
    raw: Option<&Value>,
    legacy_env: Option<&Value>,
    errors: &mut Vec<String>,
) -> Vec<PackageSource> {
    let mut result = Vec::new();
    let entries = named_entries(raw, "packageSources");
    errors.extend(entries.errors);

    for map in entries.items {
        let Some(id) = map.text_non_empty("id") else {
            errors.push("packageSources 项缺少 id".to_string());
            continue;
        };
        let env = parse_string_map(map.get("env"), errors, &format!("packageSources.{id}.env"));
        if env.is_empty() {
            errors.push(format!("packageSources.{id} 缺少 env"));
            continue;
        }
        result.push(PackageSource {
            name: map.text("name").unwrap_or_else(|| id.clone()),
            default_enabled: bool_value(map.get("default")).unwrap_or(false),
            id,
            env,
        });
    }

    if !result.is_empty() {
        return result;
    }

    let env = parse_string_map(legacy_env, errors, "mirrorEnv");
    if env.is_empty() {
        return Vec::new();
    }
    vec![PackageSource {
        id: "mirrorEnv".to_string(),
        name: "国内镜像".to_string(),
        default_enabled: true,
        env,
    }]
}

fn parse_extensions(raw: Option<&Value>, errors: &mut Vec<String>) -> Vec<ToolExtension> {
    let mut result = Vec::new();
    let entries = named_entries(raw, "extensions");
    errors.extend(entries.errors);

    for map in entries.items {
        let Some(id) = map.text_non_empty("id") else {
            errors.push("extensions 项缺少 id".to_string());
            continue;
        };
        result.push(ToolExtension {
            name: map.text("name").unwrap_or_else(|| id.clone()),
            default_enabled: bool_value(map.get("default")).unwrap_or(false),
            locale: map.text("locale"),
            languages: string_list(map.get("languages")),
            id,
        });
    }
    result
}

fn parse_addons(raw: Option<&Value>, errors: &mut Vec<String>) -> Vec<ToolAddon> {
    let mut result = Vec::new();
    let entries = named_entries(raw, "addons");
    errors.extend(entries.errors);

    for map in entries.items {
        let id = map.text("id").unwrap_or_default();
        let url = map.text("url");
        let target = map.text("target");
        let script = map.text("script");
        if id.is_empty() {
            errors.push("addons 项缺少 id".to_string());
            continue;
        }
        let sha256 = parse_sha256(
            map.text("sha256").as_deref(),
            errors,
            &format!("addons.{id}.sha256"),
        );
        let checksums = parse_checksums(
            map.get("checksums"),
            errors,
            &format!("addons.{id}.checksums"),
        );

        let has_script = script
            .as_deref()
            .map(|item| !item.trim().is_empty())
            .unwrap_or(false);
        if !has_script {
            let mut missing = Vec::new();
            if !non_empty(&url) {
                missing.push("url");
            }
            if !non_empty(&target) {
                missing.push("target");
            }
            if !missing.is_empty() {
                errors.push(format!("addons.{id} 缺少 {}", missing.join("、")));
                continue;
            }
        }

        result.push(ToolAddon {
            name: map.text("name").unwrap_or_else(|| id.clone()),
            default_enabled: bool_value(map.get("default")).unwrap_or(false),
            url,
            file_name: map.text("fileName"),
            target,
            strip_root: map.text("stripRoot"),
            script: if has_script { script } else { None },
            sha256,
            checksums,
            id,
        });
    }
    result
}

fn parse_string_map(
    raw: Option<&Value>,
    errors: &mut Vec<String>,
    context: &str,
) -> Vec<(String, String)> {
    let (values, invalid) = string_map(raw);
    for key in invalid {
        errors.push(format!("{context}.{key} 必须是字符串"));
    }
    values
}
