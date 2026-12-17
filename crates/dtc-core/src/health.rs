//! 环境体检：检查 PATH、受管版本目录、入口联接与失效的环境变量。
//!
//! 只做只读扫描并给出可执行的修复动作；系统级条目只报告不自动修复，
//! 避免在用户不知情时触碰需要管理员权限的设置。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::install::format_bytes;
use crate::models::InstallScope;
use crate::win::path_utils;
use crate::win::paths::DataPaths;
use crate::win::{env, junction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthLevel {
    Warning,
    Error,
}

/// 可由界面一键执行的修复动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthFix {
    /// 从指定范围的 PATH 中移除条目（重复项或失效目录）。
    RemovePathEntry { scope: InstallScope, entry: String },
    /// 删除用户环境变量。
    RemoveEnvVariable { name: String },
    /// 删除孤儿版本目录或残留的安装临时目录。
    DeleteDirectory { path: PathBuf },
    /// 移除断链的入口联接（不影响联接目标）。
    RemoveJunction { path: PathBuf },
    /// 按 `current.txt` 记录重建入口联接。
    RestoreJunction { link: PathBuf, target: PathBuf },
}

impl HealthFix {
    /// 界面按钮文案。
    pub fn label(&self) -> &'static str {
        match self {
            Self::RemovePathEntry { .. } => "移除条目",
            Self::RemoveEnvVariable { .. } => "删除变量",
            Self::DeleteDirectory { .. } => "删除目录",
            Self::RemoveJunction { .. } => "移除联接",
            Self::RestoreJunction { .. } => "重建联接",
        }
    }
}

#[derive(Debug, Clone)]
pub struct HealthIssue {
    pub level: HealthLevel,
    pub title: String,
    pub detail: String,
    /// 为空表示只能人工处理（如系统级条目）。
    pub fix: Option<HealthFix>,
}

#[derive(Debug, Clone, Default)]
pub struct HealthReport {
    pub issues: Vec<HealthIssue>,
}

impl HealthReport {
    pub fn summary(&self) -> String {
        if self.issues.is_empty() {
            return "未发现问题".to_string();
        }
        let errors = self
            .issues
            .iter()
            .filter(|issue| issue.level == HealthLevel::Error)
            .count();
        let warnings = self.issues.len() - errors;
        let mut parts: Vec<String> = Vec::new();
        if errors > 0 {
            parts.push(format!("{errors} 个错误"));
        }
        if warnings > 0 {
            parts.push(format!("{warnings} 个警告"));
        }
        format!("共 {} 项问题：{}", self.issues.len(), parts.join("、"))
    }
}

/// 执行一次完整的环境体检。
pub fn check() -> HealthReport {
    let mut issues: Vec<HealthIssue> = Vec::new();
    check_path(InstallScope::User, true, &mut issues);
    check_path(InstallScope::System, false, &mut issues);

    let user_root = DataPaths::toolchains_dir();
    check_toolchain_root(&user_root, true, &mut issues);
    let system_root = system_toolchains_dir();
    if !path_utils::equals(
        &system_root.display().to_string(),
        &user_root.display().to_string(),
    ) && system_root.is_dir()
    {
        check_toolchain_root(&system_root, false, &mut issues);
    }

    check_environment_variables(&mut issues);
    // 错误排在警告之前，便于界面优先展示需要处理的问题。
    issues.sort_by_key(|issue| match issue.level {
        HealthLevel::Error => 0,
        HealthLevel::Warning => 1,
    });
    HealthReport { issues }
}

/// 执行一个修复动作；返回面向用户的结果描述。
pub async fn apply_fix(fix: &HealthFix) -> Result<String, String> {
    match fix {
        HealthFix::RemovePathEntry { scope, entry } => {
            env::remove_from_path(|item| path_utils::equals(item, entry), *scope)
                .await
                .map_err(|error| error.message)?;
            Ok(format!("已从{} PATH 中移除 {entry}", scope_label(*scope)))
        }
        HealthFix::RemoveEnvVariable { name } => {
            env::remove_variable(name, InstallScope::User)
                .await
                .map_err(|error| error.message)?;
            Ok(format!("已删除用户环境变量 {name}"))
        }
        HealthFix::DeleteDirectory { path } => {
            ensure_managed(path)?;
            fs::remove_dir_all(path)
                .map_err(|error| format!("删除 {} 失败：{error}", path.display()))?;
            Ok(format!("已删除目录 {}", path.display()))
        }
        HealthFix::RemoveJunction { path } => {
            ensure_managed(path)?;
            junction::remove(path)
                .map_err(|error| format!("移除联接 {} 失败：{error}", path.display()))?;
            Ok(format!("已移除联接 {}", path.display()))
        }
        HealthFix::RestoreJunction { link, target } => {
            ensure_managed(link)?;
            ensure_managed(target)?;
            if !target.is_dir() {
                return Err(format!("目标目录不存在：{}", target.display()));
            }
            junction::create(target, link)
                .map_err(|error| format!("创建联接 {} 失败：{error}", link.display()))?;
            Ok(format!(
                "已重建联接 {} → {}",
                link.display(),
                target.display()
            ))
        }
    }
}

fn scope_label(scope: InstallScope) -> &'static str {
    match scope {
        InstallScope::User => "用户",
        InstallScope::System => "系统",
    }
}

/// 系统级便携安装目录，与检测、卸载逻辑保持一致。
fn system_toolchains_dir() -> PathBuf {
    let program_files =
        std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    PathBuf::from(program_files)
        .join("DTCHelper")
        .join("toolchains")
}

/// 修复动作只允许作用于受管工具链目录，避免误删用户文件。
fn ensure_managed(path: &Path) -> Result<(), String> {
    let text = path.display().to_string();
    for root in [DataPaths::toolchains_dir(), system_toolchains_dir()] {
        if path_utils::is_inside(&text, &root.display().to_string()) {
            return Ok(());
        }
    }
    Err(format!("拒绝操作受管目录之外的路径：{text}"))
}

fn check_path(scope: InstallScope, fixable: bool, issues: &mut Vec<HealthIssue>) {
    let entries = path_utils::split_path(&env::get_path(scope));
    if entries.is_empty() {
        return;
    }
    issues.extend(inspect_path_entries(scope, &entries, fixable, |value| {
        Path::new(value).exists()
    }));
}

/// 检查 PATH 条目：同范围内的重复项与指向不存在目录的项。
fn inspect_path_entries(
    scope: InstallScope,
    entries: &[String],
    fixable: bool,
    exists: impl Fn(&str) -> bool,
) -> Vec<HealthIssue> {
    let mut issues = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for entry in entries {
        let cleaned = entry.trim().trim_matches('"').trim();
        if cleaned.is_empty() {
            continue;
        }
        let fix = || {
            fixable.then(|| HealthFix::RemovePathEntry {
                scope,
                entry: cleaned.to_string(),
            })
        };
        if !seen.insert(path_utils::normalize_for_compare(cleaned)) {
            issues.push(HealthIssue {
                level: HealthLevel::Warning,
                title: "PATH 中存在重复项".to_string(),
                detail: format!("{} PATH：{cleaned}", scope_label(scope)),
                fix: fix(),
            });
            continue;
        }
        let expanded = path_utils::expand_environment(cleaned);
        // 含未定义变量的条目无法判断有效性，跳过以免误报。
        if expanded.contains('%') || exists(&expanded) {
            continue;
        }
        issues.push(HealthIssue {
            level: HealthLevel::Warning,
            title: "PATH 指向不存在的目录".to_string(),
            detail: format!("{} PATH：{cleaned}", scope_label(scope)),
            fix: fix(),
        });
    }
    issues
}

fn check_toolchain_root(root: &Path, fixable: bool, issues: &mut Vec<HealthIssue>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut tool_dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    tool_dirs.sort();
    for tool_dir in tool_dirs {
        check_tool_dir(&tool_dir, fixable, issues);
    }
}

fn check_tool_dir(tool_dir: &Path, fixable: bool, issues: &mut Vec<HealthIssue>) {
    let label = tool_dir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let current = tool_dir.join("current");
    let recorded = fs::read_to_string(tool_dir.join("current.txt"))
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let current_is_junction = junction::exists(&current);
    let target = junction::read_target(&current).ok();

    if let Some(target) = &target {
        if !target.is_dir() {
            issues.push(HealthIssue {
                level: HealthLevel::Error,
                title: "入口联接断链".to_string(),
                detail: format!("{label}：current → {}（目标不存在）", target.display()),
                fix: fixable.then(|| HealthFix::RemoveJunction {
                    path: current.clone(),
                }),
            });
        } else if !path_utils::is_inside(
            &target.display().to_string(),
            &tool_dir.display().to_string(),
        ) {
            issues.push(HealthIssue {
                level: HealthLevel::Warning,
                title: "入口联接指向工具目录之外".to_string(),
                detail: format!("{label}：current → {}", target.display()),
                fix: None,
            });
        }
    } else if current_is_junction {
        issues.push(HealthIssue {
            level: HealthLevel::Warning,
            title: "入口联接无法读取".to_string(),
            detail: format!("{label}：{}", current.display()),
            fix: None,
        });
    } else if current.exists() {
        issues.push(HealthIssue {
            level: HealthLevel::Warning,
            title: "入口不是目录联接".to_string(),
            detail: format!(
                "{label}：{} 是普通目录，切换版本时可能失效",
                current.display()
            ),
            fix: None,
        });
    }

    let mut version_dirs: Vec<PathBuf> = Vec::new();
    let mut leftovers: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(tool_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if name == "current" || !path.is_dir() {
                continue;
            }
            if name.starts_with(".staging_") || name.starts_with(".backup_") {
                leftovers.push(path);
            } else if !name.starts_with('.') {
                version_dirs.push(path);
            }
        }
    }
    version_dirs.sort();
    leftovers.sort();

    if target.is_none() && !current.exists() {
        match &recorded {
            Some(version) => {
                let expected = tool_dir.join(version);
                if expected.is_dir() {
                    issues.push(HealthIssue {
                        level: HealthLevel::Error,
                        title: "缺少入口联接".to_string(),
                        detail: format!("{label}：current 应指向 {version}"),
                        fix: fixable.then(|| HealthFix::RestoreJunction {
                            link: current.clone(),
                            target: expected,
                        }),
                    });
                } else {
                    issues.push(HealthIssue {
                        level: HealthLevel::Warning,
                        title: "版本记录指向不存在的目录".to_string(),
                        detail: format!("{label}：current.txt = {version}"),
                        fix: None,
                    });
                }
            }
            None if !version_dirs.is_empty() => issues.push(HealthIssue {
                level: HealthLevel::Warning,
                title: "缺少入口联接与版本记录".to_string(),
                detail: format!("{label}：检测到 {} 个版本目录", version_dirs.len()),
                fix: None,
            }),
            None => {}
        }
    }

    // 被当前入口引用的版本目录之外，其余版本目录都不会被使用。
    let current_text = target.as_ref().map(|path| path.display().to_string());
    for path in &version_dirs {
        let is_current = current_text
            .as_ref()
            .map(|value| path_utils::equals(&path.display().to_string(), value))
            .unwrap_or(false);
        if is_current {
            continue;
        }
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        issues.push(HealthIssue {
            level: HealthLevel::Warning,
            title: "存在未被使用的版本目录".to_string(),
            detail: format!(
                "{label}/{name}，占用 {}",
                format_bytes(directory_size(path))
            ),
            fix: fixable.then(|| HealthFix::DeleteDirectory { path: path.clone() }),
        });
    }
    for path in &leftovers {
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        issues.push(HealthIssue {
            level: HealthLevel::Warning,
            title: "残留的安装临时目录".to_string(),
            detail: format!(
                "{label}/{name}，占用 {}",
                format_bytes(directory_size(path))
            ),
            fix: fixable.then(|| HealthFix::DeleteDirectory { path: path.clone() }),
        });
    }

    if version_dirs.is_empty()
        && leftovers.is_empty()
        && target.is_none()
        && !current.exists()
        && recorded.is_none()
    {
        issues.push(HealthIssue {
            level: HealthLevel::Warning,
            title: "空的工具目录".to_string(),
            detail: format!("{label}：没有任何版本或入口联接"),
            fix: fixable.then(|| HealthFix::DeleteDirectory {
                path: tool_dir.to_path_buf(),
            }),
        });
    }
}

/// 检查用户环境变量中指向不存在路径的条目（跳过 PATH 与分号分隔的列表）。
fn check_environment_variables(issues: &mut Vec<HealthIssue>) {
    for (name, value) in env::list_variables(InstallScope::User) {
        if name.eq_ignore_ascii_case("Path") {
            continue;
        }
        let trimmed = value.trim().trim_matches('"').trim();
        if trimmed.is_empty() || trimmed.contains(';') || !looks_like_path(trimmed) {
            continue;
        }
        let expanded = path_utils::expand_environment(trimmed);
        if expanded.contains('%') || Path::new(&expanded).exists() {
            continue;
        }
        issues.push(HealthIssue {
            level: HealthLevel::Warning,
            title: "环境变量指向不存在的路径".to_string(),
            detail: format!("{name} = {expanded}"),
            fix: Some(HealthFix::RemoveEnvVariable { name: name.clone() }),
        });
    }
}

fn looks_like_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || value.starts_with("\\\\")
}

fn directory_size(directory: &Path) -> u64 {
    fn walk(directory: &Path, total: &mut u64) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                walk(&path, total);
            } else if metadata.is_file() {
                *total += metadata.len();
            }
        }
    }

    let mut total = 0;
    walk(directory, &mut total);
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_micros())
            .unwrap_or_default();
        let directory = DataPaths::temp_dir().join(format!("health-{name}-{stamp}"));
        fs::create_dir_all(&directory).expect("创建验证目录失败");
        directory
    }

    #[test]
    fn detects_duplicate_and_missing_path_entries() {
        let entries = vec![
            r"C:\Windows".to_string(),
            r"c:\windows\".to_string(),
            r"Z:\dtc-not-exist".to_string(),
        ];
        let issues = inspect_path_entries(InstallScope::User, &entries, true, |value| {
            value.to_lowercase().starts_with(r"c:\windows")
        });
        assert_eq!(issues.len(), 2);
        assert!(issues.iter().any(|issue| issue.title.contains("重复")));
        assert!(issues.iter().any(|issue| issue.title.contains("不存在")));
        assert!(
            issues
                .iter()
                .all(|issue| issue.fix.as_ref().map(HealthFix::label) == Some("移除条目"))
        );

        // 系统级条目只报告，不提供自动修复。
        let issues = inspect_path_entries(InstallScope::System, &entries, false, |_| false);
        assert!(issues.iter().all(|issue| issue.fix.is_none()));
    }

    #[test]
    fn detects_orphan_version_dirs_and_broken_junctions() {
        let root = workspace("toolchains");
        let tool = root.join("node");
        fs::create_dir_all(tool.join("v20")).expect("创建版本目录失败");
        fs::create_dir_all(tool.join("v22")).expect("创建版本目录失败");
        junction::create(&tool.join("v22"), &tool.join("current")).expect("创建联接失败");
        fs::write(tool.join("current.txt"), "v22").expect("写入版本记录失败");

        let mut issues = Vec::new();
        check_toolchain_root(&root, true, &mut issues);
        assert!(
            issues
                .iter()
                .any(|issue| issue.title.contains("未被使用") && issue.detail.contains("v20"))
        );
        assert!(!issues.iter().any(|issue| issue.detail.contains("v22")));

        // 删除目标目录制造断链。
        fs::remove_dir_all(tool.join("v22")).expect("删除版本目录失败");
        let mut issues = Vec::new();
        check_toolchain_root(&root, true, &mut issues);
        let broken = issues
            .iter()
            .find(|issue| issue.title.contains("断链"))
            .expect("应检测到断链联接");
        assert_eq!(broken.fix.as_ref().map(HealthFix::label), Some("移除联接"));

        let _ = junction::remove(&tool.join("current"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restores_missing_current_junction() {
        let root = workspace("restore");
        let tool = root.join("node");
        fs::create_dir_all(tool.join("v20")).expect("创建版本目录失败");
        fs::write(tool.join("current.txt"), "v20").expect("写入版本记录失败");

        let mut issues = Vec::new();
        check_toolchain_root(&root, true, &mut issues);
        let missing = issues
            .iter()
            .find(|issue| issue.title.contains("缺少入口联接"))
            .expect("应检测到缺失的入口联接");
        assert_eq!(missing.fix.as_ref().map(HealthFix::label), Some("重建联接"));

        // 重建联接后不再报告该问题。
        junction::create(&tool.join("v20"), &tool.join("current")).expect("创建联接失败");
        let mut issues = Vec::new();
        check_toolchain_root(&root, true, &mut issues);
        assert!(
            !issues
                .iter()
                .any(|issue| issue.title.contains("缺少入口联接"))
        );

        let _ = junction::remove(&tool.join("current"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reports_empty_tool_dir_and_leftovers() {
        let root = workspace("leftover");
        fs::create_dir_all(root.join("dart")).expect("创建空目录失败");
        fs::create_dir_all(root.join("node").join(".staging_1")).expect("创建临时目录失败");

        let mut issues = Vec::new();
        check_toolchain_root(&root, true, &mut issues);
        assert!(
            issues
                .iter()
                .any(|issue| issue.title.contains("空的工具目录"))
        );
        assert!(
            issues
                .iter()
                .any(|issue| issue.title.contains("残留的安装临时目录"))
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_paths_outside_managed_dirs() {
        assert!(ensure_managed(Path::new(r"C:\Windows\System32")).is_err());
        assert!(ensure_managed(&DataPaths::toolchains_dir().join("node")).is_ok());
    }
}
