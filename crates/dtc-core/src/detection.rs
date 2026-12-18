//! 工具链检测：受管目录 → 常见安装目录 → PATH，两阶段返回。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;

use crate::models::{InstallMode, InstallScope, ManagerKind, ToolDefinition};
use crate::package_manager;
use crate::version_cache::LatestVersions;
use crate::win::path_utils;
use crate::win::paths::DataPaths;
use crate::win::process::{self, ProcessRequest};

/// 单次版本命令的最长等待时间。
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(8);

/// 并行探测版本的并发上限。
const PROBE_CONCURRENCY: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolchainState {
    Missing,
    Installed,
    Outdated,
}

impl ToolchainState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Installed => "installed",
            Self::Outdated => "outdated",
        }
    }
}

/// 单个工具链的检测结果。
#[derive(Debug, Clone)]
pub struct ToolchainInfo {
    pub tool: ToolDefinition,
    pub state: ToolchainState,
    pub version: Option<String>,
    pub executable_path: Option<String>,
    pub source: Option<String>,
    pub message: Option<String>,
}

impl ToolchainInfo {
    pub fn is_installed(&self) -> bool {
        matches!(
            self.state,
            ToolchainState::Installed | ToolchainState::Outdated
        )
    }

    fn missing(tool: &ToolDefinition, message: &str) -> Self {
        Self {
            tool: tool.clone(),
            state: ToolchainState::Missing,
            version: None,
            executable_path: None,
            source: None,
            message: Some(message.to_string()),
        }
    }
}

/// 每个工具定位完成后的回调，用于界面增量刷新。
pub type DetectCallback = Arc<dyn Fn(ToolchainInfo) + Send + Sync>;

pub struct ToolDetector;

impl ToolDetector {
    /// 分两阶段检测：先只做文件系统定位并立即回调，再并发执行版本命令。
    pub async fn detect_all(
        tools: &[ToolDefinition],
        on_result: Option<DetectCallback>,
    ) -> Vec<ToolchainInfo> {
        Self::detect_all_with_latest(tools, &LatestVersions::new(), on_result).await
    }

    /// 与 [`Self::detect_all`] 相同，但用在线最新版本判断是否可升级；
    /// 缺少在线版本时回退到配置中的 `version.fallback`。
    pub async fn detect_all_with_latest(
        tools: &[ToolDefinition],
        latest: &LatestVersions,
        on_result: Option<DetectCallback>,
    ) -> Vec<ToolchainInfo> {
        if tools.is_empty() {
            return Vec::new();
        }

        let mut results: Vec<ToolchainInfo> = Vec::with_capacity(tools.len());
        let mut locations: Vec<Vec<String>> = Vec::with_capacity(tools.len());

        for tool in tools {
            let candidates = locate(tool);
            let recommended = latest_version_for(tool, latest);
            let info = info_from_location(tool, &candidates, recommended.as_deref());
            if let Some(callback) = &on_result {
                callback(info.clone());
            }
            results.push(info);
            locations.push(candidates);
        }

        let pending: Vec<usize> = (0..tools.len())
            .filter(|index| {
                let info = &results[*index];
                info.is_installed() && tools[*index].detect_version && info.version.is_none()
            })
            .collect();
        if pending.is_empty() {
            return results;
        }

        let mut set: JoinSet<(usize, Option<ToolchainInfo>, Option<String>)> = JoinSet::new();
        let mut queue = pending.into_iter();
        let mut active = 0usize;

        loop {
            while active < PROBE_CONCURRENCY {
                let Some(index) = queue.next() else {
                    break;
                };
                let tool = tools[index].clone();
                let candidates = locations[index].clone();
                let recommended = latest_version_for(&tool, latest);
                set.spawn(async move {
                    let (info, error) = probe(&tool, &candidates, recommended.as_deref()).await;
                    (index, info, error)
                });
                active += 1;
            }
            if active == 0 {
                break;
            }
            let Some(joined) = set.join_next().await else {
                break;
            };
            active -= 1;
            let Ok((index, info, error)) = joined else {
                continue;
            };
            let resolved = match info {
                Some(info) => info,
                None => ToolchainInfo::missing(
                    &tools[index],
                    error.as_deref().unwrap_or("未检测到安装"),
                ),
            };
            if let Some(callback) = &on_result {
                callback(resolved.clone());
            }
            results[index] = resolved;
        }

        results
    }

    /// 单个工具的完整检测（定位 + 版本探测）。
    pub async fn detect(tool: &ToolDefinition) -> ToolchainInfo {
        Self::detect_with_latest(tool, &LatestVersions::new()).await
    }

    /// 单个工具的完整检测，可传入在线最新版本用于判断是否可升级。
    pub async fn detect_with_latest(
        tool: &ToolDefinition,
        latest: &LatestVersions,
    ) -> ToolchainInfo {
        let candidates = locate(tool);
        let recommended = latest_version_for(tool, latest);
        let info = info_from_location(tool, &candidates, recommended.as_deref());
        if !info.is_installed() || !tool.detect_version || info.version.is_some() {
            return info;
        }
        let (probed, error) = probe(tool, &candidates, recommended.as_deref()).await;
        probed.unwrap_or_else(|| {
            ToolchainInfo::missing(tool, error.as_deref().unwrap_or("未检测到安装"))
        })
    }

    /// 仅通过文件系统定位判断是否已安装，不执行版本探测（用于安装前状态快照）。
    pub fn installed_location(tool: &ToolDefinition) -> Option<String> {
        locate(tool).into_iter().next()
    }

    /// 受管安装的版本号（current.txt）。
    pub fn managed_version(tool_id: &str) -> Option<String> {
        let content = std::fs::read_to_string(DataPaths::tool_current_file(tool_id)).ok()?;
        let value = content.trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    }
}

fn locate(tool: &ToolDefinition) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(managed) = managed_executable(tool) {
        candidates.push(managed);
    }
    for known in &tool.known_paths {
        let expanded = path_utils::expand_environment(known);
        candidates.extend(expand_file_pattern(&expanded));
    }
    candidates.extend(path_candidates(tool));

    let mut seen: Vec<String> = Vec::new();
    let mut result = Vec::new();
    for candidate in candidates {
        let normalized = path_utils::normalize(&candidate);
        let key = normalized.to_lowercase();
        if !seen.contains(&key) {
            seen.push(key);
            result.push(normalized);
        }
    }
    result
}

fn info_from_location(
    tool: &ToolDefinition,
    candidates: &[String],
    latest: Option<&str>,
) -> ToolchainInfo {
    let Some(path) = candidates.first() else {
        return ToolchainInfo::missing(tool, "未检测到安装");
    };

    let managed = path
        .to_lowercase()
        .starts_with(&DataPaths::toolchains_dir().to_string_lossy().to_lowercase());
    let version = if managed {
        ToolDetector::managed_version(&tool.id)
    } else {
        None
    };
    let outdated = version
        .as_ref()
        .map(|value| is_outdated(tool, value, latest))
        .unwrap_or(false);

    ToolchainInfo {
        tool: tool.clone(),
        state: if outdated {
            ToolchainState::Outdated
        } else {
            ToolchainState::Installed
        },
        message: if outdated {
            upgrade_message(tool, latest)
        } else {
            None
        },
        version,
        executable_path: Some(path.clone()),
        source: Some(source_label(tool, path)),
    }
}

async fn probe(
    tool: &ToolDefinition,
    candidates: &[String],
    latest: Option<&str>,
) -> (Option<ToolchainInfo>, Option<String>) {
    let mut first_error: Option<String> = None;

    for candidate in candidates {
        if !Path::new(candidate).is_file() {
            continue;
        }
        let lower = candidate.to_lowercase();
        let request = ProcessRequest::new(candidate.clone())
            .args(tool.version_args.clone())
            .timeout(VERSION_TIMEOUT);
        let request = ProcessRequest {
            run_in_shell: lower.ends_with(".cmd") || lower.ends_with(".bat"),
            ..request
        };
        let output = process::run(request).await;
        let version = parse_version(tool, &output.combined());
        let Some(version) = version.filter(|value| !value.is_empty()) else {
            if first_error.is_none() {
                first_error = Some("无法读取版本输出".to_string());
            }
            continue;
        };

        let outdated = is_outdated(tool, &version, latest);
        return (
            Some(ToolchainInfo {
                tool: tool.clone(),
                state: if outdated {
                    ToolchainState::Outdated
                } else {
                    ToolchainState::Installed
                },
                message: if outdated {
                    upgrade_message(tool, latest)
                } else {
                    None
                },
                version: Some(version),
                executable_path: Some(candidate.clone()),
                source: Some(source_label(tool, candidate)),
            }),
            None,
        );
    }

    (None, first_error)
}

fn managed_executable(tool: &ToolDefinition) -> Option<String> {
    let program_files =
        std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    let directories = [
        DataPaths::tool_current_dir(&tool.id),
        Path::new(&program_files)
            .join("DTCHelper")
            .join("toolchains")
            .join(&tool.id)
            .join("current"),
    ];

    for directory in directories {
        let executable = if tool.managed_bin_relative.is_empty() {
            directory.join(&tool.executable)
        } else {
            directory
                .join(&tool.managed_bin_relative)
                .join(&tool.executable)
        };
        let matches = expand_file_pattern(&executable.to_string_lossy());
        if let Some(first) = matches.into_iter().next() {
            return Some(first);
        }
    }
    None
}

fn path_candidates(tool: &ToolDefinition) -> Vec<String> {
    if tool.executable.contains('*') {
        return Vec::new();
    }

    let base = match Path::new(&tool.executable).extension() {
        Some(_) => Path::new(&tool.executable)
            .file_stem()
            .map(|item| item.to_string_lossy().to_string())
            .unwrap_or_else(|| tool.executable.clone()),
        None => tool.executable.clone(),
    };

    let mut names: Vec<String> = Vec::new();
    for name in [
        tool.executable.clone(),
        format!("{base}.exe"),
        format!("{base}.cmd"),
        format!("{base}.bat"),
    ] {
        if !names.contains(&name) {
            names.push(name);
        }
    }

    let path_value = std::env::var("Path")
        .or_else(|_| std::env::var("PATH"))
        .unwrap_or_default();
    let mut results = Vec::new();
    for entry in path_utils::split_path(&path_value) {
        let directory = entry.trim_matches('"').to_string();
        if directory.to_lowercase().contains("windowsapps") {
            continue;
        }
        for name in &names {
            let candidate = format!("{directory}\\{name}");
            if Path::new(&candidate).is_file() {
                results.push(candidate);
            }
        }
    }
    results
}

fn parse_version(tool: &ToolDefinition, output: &str) -> Option<String> {
    if output.trim().is_empty() {
        return None;
    }
    let pattern = tool
        .version_regex
        .clone()
        .unwrap_or_else(|| r"(\d+\.\d+(?:\.\d+)?)".to_string());
    let regex = regex::RegexBuilder::new(&pattern)
        .multi_line(true)
        .build()
        .ok()?;
    let captures = regex.captures(output)?;
    let value = if captures.len() > 1 {
        captures.get(1).map(|item| item.as_str())
    } else {
        captures.get(0).map(|item| item.as_str())
    }?;
    Some(value.trim().to_string())
}

fn latest_version_for(tool: &ToolDefinition, latest: &LatestVersions) -> Option<String> {
    latest
        .get(&tool.id)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn recommended_version<'a>(tool: &'a ToolDefinition, latest: Option<&'a str>) -> Option<&'a str> {
    latest
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| tool.fallback_version())
}

fn upgrade_message(tool: &ToolDefinition, latest: Option<&str>) -> Option<String> {
    recommended_version(tool, latest).map(|version| format!("可升级到 {version}"))
}

fn is_outdated(tool: &ToolDefinition, version: &str, latest: Option<&str>) -> bool {
    let Some(recommended) = recommended_version(tool, latest) else {
        return false;
    };
    crate::version::compare_versions(version, recommended) < 0
}

/// 在线最新版本更新后，重新计算已安装工具的可升级状态。
pub fn apply_latest_versions(infos: &mut [ToolchainInfo], latest: &LatestVersions) {
    for info in infos.iter_mut() {
        if !info.is_installed() {
            continue;
        }
        let Some(version) = info.version.clone() else {
            continue;
        };
        let recommended = latest_version_for(&info.tool, latest);
        let outdated = is_outdated(&info.tool, &version, recommended.as_deref());
        info.state = if outdated {
            ToolchainState::Outdated
        } else {
            ToolchainState::Installed
        };
        info.message = if outdated {
            upgrade_message(&info.tool, recommended.as_deref())
        } else {
            None
        };
    }
}

fn source_label(tool: &ToolDefinition, executable_path: &str) -> String {
    let lower = executable_path.to_lowercase().replace('/', "\\");
    if lower.starts_with(&DataPaths::toolchains_dir().to_string_lossy().to_lowercase()) {
        return format!("受管安装（{}）", InstallScope::User.label());
    }
    // 先按工具自身配置的包管理器目录识别，再按常见全局目录兜底。
    if let Some(kind) =
        configured_manager(tool, &lower).or_else(|| package_manager::manager_for_path(&lower))
    {
        return format!("包管理器（{}）", kind.as_str());
    }
    if lower.contains(r"\program files") || lower.contains(r"\programdata") {
        return "系统安装".to_string();
    }
    if lower.contains(r"\appdata\local") {
        return "用户安装".to_string();
    }
    "PATH 安装".to_string()
}

/// 可执行文件是否位于工具配置的包管理器目录（如 npm 的 `%APPDATA%\npm`）。
fn configured_manager(tool: &ToolDefinition, lower_path: &str) -> Option<ManagerKind> {
    tool.install.iter().find_map(|(_, action)| {
        if action.mode != InstallMode::Manager {
            return None;
        }
        let kind = action.manager_kind()?;
        let template = action
            .path
            .as_deref()
            .filter(|item| !item.trim().is_empty())?;
        if template.contains("{{") {
            return None;
        }
        let expanded = path_utils::expand_environment(template)
            .to_lowercase()
            .replace('/', "\\");
        let base = expanded.trim_end_matches('\\');
        if base.is_empty() {
            return None;
        }
        if lower_path == base || lower_path.starts_with(&format!("{base}\\")) {
            Some(kind)
        } else {
            None
        }
    })
}

/// 展开包含 `*` 的路径模式，返回实际存在的文件。
pub fn expand_file_pattern(pattern: &str) -> Vec<String> {
    if !pattern.contains('*') {
        return if Path::new(pattern).is_file() {
            vec![pattern.to_string()]
        } else {
            Vec::new()
        };
    }

    let normalized = pattern.replace('/', "\\");
    let parts: Vec<&str> = normalized.split('\\').collect();
    let mut results = Vec::new();
    walk_pattern(&parts, 0, String::new(), &mut results);
    results
}

fn walk_pattern(parts: &[&str], index: usize, current: String, results: &mut Vec<String>) {
    if index >= parts.len() {
        if Path::new(&current).is_file() {
            results.push(current);
        }
        return;
    }

    let part = parts[index];
    if part.contains('*') {
        let directory = if index == 0 {
            part.to_string()
        } else {
            current.clone()
        };
        let Ok(entries) = std::fs::read_dir(&directory) else {
            return;
        };
        let escaped = regex::escape(part).replace(r"\*", ".*");
        let Ok(regex) = regex::RegexBuilder::new(&format!("^{escaped}$"))
            .case_insensitive(true)
            .build()
        else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !regex.is_match(&name) {
                continue;
            }
            let next = if index == 0 {
                entry.path().to_string_lossy().to_string()
            } else {
                format!("{current}\\{name}")
            };
            walk_pattern(parts, index + 1, next, results);
        }
        return;
    }

    let next = if index == 0 {
        part.to_string()
    } else if part.is_empty() {
        current
    } else {
        format!("{current}\\{part}")
    };
    walk_pattern(parts, index + 1, next, results);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::ToolRegistry;

    fn node_tool() -> ToolDefinition {
        let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("toolchains");
        let registry = ToolRegistry::load(&assets, None);
        let mut tool = registry.by_id("node").expect("应存在 node 配置").clone();
        tool.version.fallback = Some("20.0.0".to_string());
        tool
    }

    #[test]
    fn compares_against_online_latest_before_static_fallback() {
        let tool = node_tool();
        // 没有在线版本时回退静态 fallback。
        assert!(is_outdated(&tool, "19.0.0", None));
        assert!(!is_outdated(&tool, "20.0.0", None));
        // 在线版本高于 fallback 时以在线版本为准。
        assert!(is_outdated(&tool, "20.0.0", Some("21.0.0")));
        assert!(!is_outdated(&tool, "21.0.0", Some("21.0.0")));
        assert_eq!(
            upgrade_message(&tool, Some("21.0.0")).as_deref(),
            Some("可升级到 21.0.0")
        );
        assert_eq!(
            upgrade_message(&tool, None).as_deref(),
            Some("可升级到 20.0.0")
        );
        // 在线版本低于静态 fallback 时也不回退，避免误报可升级。
        assert!(!is_outdated(&tool, "20.0.0", Some("19.0.0")));
    }

    #[test]
    fn applies_latest_versions_to_detected_infos() {
        let tool = node_tool();
        let mut infos = vec![ToolchainInfo {
            tool: tool.clone(),
            state: ToolchainState::Installed,
            version: Some("20.0.0".to_string()),
            executable_path: None,
            source: None,
            message: None,
        }];

        let mut latest = LatestVersions::new();
        latest.insert("node".to_string(), "21.0.0".to_string());
        apply_latest_versions(&mut infos, &latest);
        assert_eq!(infos[0].state, ToolchainState::Outdated);
        assert_eq!(infos[0].message.as_deref(), Some("可升级到 21.0.0"));

        latest.insert("node".to_string(), "20.0.0".to_string());
        apply_latest_versions(&mut infos, &latest);
        assert_eq!(infos[0].state, ToolchainState::Installed);
        assert!(infos[0].message.is_none());
    }

    #[test]
    fn labels_installs_from_configured_and_known_package_managers() {
        let mut tool = node_tool();
        let mut action = tool
            .install_for(InstallScope::User)
            .expect("node 应有用户级安装方式")
            .clone();
        action.mode = InstallMode::Manager;
        action.manager = Some("npm".to_string());
        action.path = Some(r"%APPDATA%\npm".to_string());
        tool.install = vec![(InstallScope::User, action)];

        let appdata = std::env::var("APPDATA").expect("应能读取 APPDATA");
        assert_eq!(
            source_label(&tool, &format!(r"{appdata}\npm\tauri.cmd")),
            "包管理器（npm）"
        );
        // 工具配置之外的目录按常见包管理器路径兜底。
        assert_eq!(
            source_label(&tool, r"C:\Users\me\scoop\shims\git.exe"),
            "包管理器（scoop）"
        );
        assert_eq!(source_label(&tool, r"C:\Tools\custom\app.exe"), "PATH 安装");
    }
}
