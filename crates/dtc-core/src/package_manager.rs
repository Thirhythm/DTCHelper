//! 包管理器适配：命令定位、常见安装目录与安装来源识别。

use std::path::{Path, PathBuf};

use crate::models::{InstallActionConfig, ManagerKind};
use crate::win::path_utils;
use crate::win::paths::DataPaths;

/// 包管理器可执行文件候选名（按优先级）。
pub fn command_names(kind: ManagerKind) -> &'static [&'static str] {
    match kind {
        ManagerKind::Rustup => &["rustup.exe"],
        ManagerKind::Npm => &["npm.cmd", "npm.exe"],
        ManagerKind::Pnpm => &["pnpm.cmd", "pnpm.exe"],
        ManagerKind::Uv => &["uv.exe"],
        ManagerKind::Pipx => &["pipx.exe", "pipx.cmd"],
        ManagerKind::Winget => &["winget.exe"],
        ManagerKind::Scoop => &["scoop.cmd"],
    }
}

/// 包管理器自身的常见安装位置（支持 `%VAR%` 模板）。
pub fn default_paths(kind: ManagerKind) -> &'static [&'static str] {
    match kind {
        ManagerKind::Rustup => &[r"%USERPROFILE%\.cargo\bin\rustup.exe"],
        ManagerKind::Npm => &[
            r"%APPDATA%\npm\npm.cmd",
            r"%ProgramFiles%\nodejs\npm.cmd",
            r"%LOCALAPPDATA%\Programs\nodejs\npm.cmd",
        ],
        ManagerKind::Pnpm => &[
            r"%LOCALAPPDATA%\pnpm\pnpm.exe",
            r"%APPDATA%\npm\pnpm.cmd",
            r"%APPDATA%\pnpm\pnpm.cmd",
        ],
        ManagerKind::Uv => &[
            r"%USERPROFILE%\.local\bin\uv.exe",
            r"%USERPROFILE%\.cargo\bin\uv.exe",
            r"%LOCALAPPDATA%\uv\uv.exe",
        ],
        ManagerKind::Pipx => &[
            r"%USERPROFILE%\.local\bin\pipx.exe",
            r"%APPDATA%\Python\Scripts\pipx.exe",
            r"%ProgramFiles%\Python\Scripts\pipx.exe",
        ],
        ManagerKind::Winget => &[r"%LOCALAPPDATA%\Microsoft\WindowsApps\winget.exe"],
        ManagerKind::Scoop => &[
            r"%USERPROFILE%\scoop\shims\scoop.cmd",
            r"%ProgramData%\scoop\shims\scoop.cmd",
        ],
    }
}

/// 定位失败时给出的处理建议。
pub fn missing_hint(kind: ManagerKind) -> &'static str {
    match kind {
        ManagerKind::Rustup => "未找到 rustup，请先安装 Rust 工具链",
        ManagerKind::Npm => "未找到 npm，请先安装 Node.js（含 npm）",
        ManagerKind::Pnpm => {
            "未找到 pnpm，请先安装 Node.js，再执行 npm install -g pnpm 或 corepack enable pnpm"
        }
        ManagerKind::Uv => "未找到 uv，请先安装 uv（pip install uv 或官方安装包）",
        ManagerKind::Pipx => "未找到 pipx，请先安装 Python，再执行 pip install --user pipx",
        ManagerKind::Winget => "未找到 winget，请确认系统已安装「应用安装程序」并加入 PATH",
        ManagerKind::Scoop => "未找到 scoop，请先在 PowerShell 中安装 Scoop",
    }
}

/// 可由安装对话框切换到的其他包管理器（当前支持 npm↔pnpm、uv↔pipx 的等价命令）。
pub fn alternative_managers(kind: ManagerKind) -> &'static [ManagerKind] {
    match kind {
        ManagerKind::Npm => &[ManagerKind::Pnpm],
        ManagerKind::Pnpm => &[ManagerKind::Npm],
        ManagerKind::Uv => &[ManagerKind::Pipx],
        ManagerKind::Pipx => &[ManagerKind::Uv],
        _ => &[],
    }
}

/// 安装对话框中可供选择的包管理器：默认管理器在首位，其后是可选替代。
pub fn manager_choices(base: ManagerKind) -> Vec<ManagerKind> {
    let mut choices = vec![base];
    choices.extend_from_slice(alternative_managers(base));
    choices
}

/// 把 YAML 中默认包管理器动作适配为目标管理器；不支持的组合返回 None。
pub fn adapt_action(
    action: &InstallActionConfig,
    kind: ManagerKind,
) -> Option<InstallActionConfig> {
    let base = action.manager_kind()?;
    if base == kind {
        return Some(action.clone());
    }
    if !alternative_managers(base).contains(&kind) {
        return None;
    }
    let mut next = action.clone();
    next.manager = Some(kind.as_str().to_string());
    match (base, kind) {
        (ManagerKind::Npm, ManagerKind::Pnpm) => {
            for argument in &mut next.args {
                if argument.eq_ignore_ascii_case("install") || argument.eq_ignore_ascii_case("i") {
                    *argument = "add".to_string();
                    break;
                }
            }
            next.path = Some(r"%LOCALAPPDATA%\pnpm".to_string());
        }
        (ManagerKind::Pnpm, ManagerKind::Npm) => {
            for argument in &mut next.args {
                if argument.eq_ignore_ascii_case("add") {
                    *argument = "install".to_string();
                    break;
                }
            }
            next.path = Some(r"%APPDATA%\npm".to_string());
        }
        (ManagerKind::Uv, ManagerKind::Pipx) => {
            if next
                .args
                .first()
                .is_some_and(|argument| argument.eq_ignore_ascii_case("tool"))
                && next
                    .args
                    .get(1)
                    .is_some_and(|argument| argument.eq_ignore_ascii_case("install"))
            {
                next.args.remove(0);
            }
            next.path = Some(r"%USERPROFILE%\.local\bin".to_string());
        }
        (ManagerKind::Pipx, ManagerKind::Uv) => {
            if next
                .args
                .first()
                .is_some_and(|argument| argument.eq_ignore_ascii_case("install"))
            {
                next.args.insert(0, "tool".to_string());
            }
            next.path = Some(r"%USERPROFILE%\.local\bin".to_string());
        }
        _ => return None,
    }
    Some(next)
}

/// 包管理器命令候选：PATH 优先，其次本应用安装的 Node 目录与常见位置。
pub fn command_candidates(kind: ManagerKind) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    let path_value = std::env::var("Path")
        .or_else(|_| std::env::var("PATH"))
        .unwrap_or_default();
    for entry in path_utils::split_path(&path_value) {
        let directory = entry.trim_matches('"');
        for name in command_names(kind) {
            candidates.push(format!("{directory}\\{name}"));
        }
    }

    // npm / pnpm 可能通过本应用安装的 Node 提供，补充受管 Node 目录。
    if matches!(kind, ManagerKind::Npm | ManagerKind::Pnpm) {
        for directory in managed_node_dirs() {
            for name in command_names(kind) {
                candidates.push(directory.join(name).display().to_string());
            }
        }
    }

    candidates.extend(
        default_paths(kind)
            .iter()
            .map(|template| path_utils::expand_environment(template)),
    );
    candidates
}

/// 定位包管理器可执行文件。
pub fn find_command(kind: ManagerKind) -> Option<String> {
    command_candidates(kind)
        .into_iter()
        .find(|candidate| Path::new(candidate).is_file())
}

/// 依据可执行文件路径识别所属包管理器。
///
/// `%USERPROFILE%\.local\bin` 在 uv 与 pipx 之间共用，无法仅凭路径区分，
/// 因此这里不做猜测；这类工具由安装配置中的 `path` 命中。
pub fn manager_for_path(executable_path: &str) -> Option<ManagerKind> {
    let lower = executable_path.to_lowercase().replace('/', "\\");
    if lower.contains(r"\scoop\shims\") || lower.contains(r"\scoop\apps\") {
        return Some(ManagerKind::Scoop);
    }
    if lower.contains(r"\microsoft\winget\packages\") {
        return Some(ManagerKind::Winget);
    }
    if lower.contains(r"\appdata\local\pnpm\") || lower.contains(r"\appdata\roaming\pnpm\") {
        return Some(ManagerKind::Pnpm);
    }
    if lower.contains(r"\appdata\roaming\npm\") {
        return Some(ManagerKind::Npm);
    }
    if lower.contains(r"\.cargo\bin\") {
        return Some(ManagerKind::Rustup);
    }
    None
}

/// 从安装参数推断包管理器卸载参数（`uninstall.args` 缺失时的回退清理）。
///
/// 例如 `npm install -g @scope/pkg@1.2.3 --registry=...` → `uninstall -g @scope/pkg`。
pub fn derive_uninstall_args(kind: ManagerKind, install_args: &[String]) -> Vec<String> {
    let Some(reference) = package_reference(kind, install_args) else {
        return Vec::new();
    };
    match kind {
        ManagerKind::Rustup => Vec::new(),
        ManagerKind::Npm => vec!["uninstall".into(), "-g".into(), reference],
        ManagerKind::Pnpm => vec!["remove".into(), "-g".into(), reference],
        ManagerKind::Uv => vec!["tool".into(), "uninstall".into(), reference],
        ManagerKind::Pipx => vec!["uninstall".into(), reference],
        ManagerKind::Winget => vec![
            "uninstall".into(),
            "--id".into(),
            reference,
            "--silent".into(),
            "--accept-source-agreements".into(),
        ],
        ManagerKind::Scoop => vec!["uninstall".into(), reference],
    }
}

fn package_reference(kind: ManagerKind, args: &[String]) -> Option<String> {
    // 先找显式指定包 id 的选项。
    let value_flags = match kind {
        ManagerKind::Winget => ["--id", "-i"].as_slice(),
        _ => [].as_slice(),
    };
    for (index, arg) in args.iter().enumerate() {
        for flag in value_flags {
            if arg.eq_ignore_ascii_case(flag) {
                if let Some(value) = args.get(index + 1) {
                    return normalize_package(kind, value);
                }
            } else if let Some(value) = arg
                .strip_prefix(&format!("{flag}="))
                .or_else(|| arg.strip_prefix(&format!("{flag} ")))
            {
                return normalize_package(kind, value);
            }
        }
    }

    let mut index = 0;
    // 跳过命令词。
    while index < args.len() {
        let lower = args[index].trim().to_lowercase();
        if lower.starts_with('-') {
            break;
        }
        index += 1;
        if lower == "tool" {
            continue;
        }
        if matches!(
            lower.as_str(),
            "install" | "add" | "i" | "global" | "upgrade"
        ) {
            break;
        }
        break;
    }
    let skip_value_flags = [
        "--registry",
        "--path",
        "--prefix",
        "--location",
        "--source",
        "--version",
        "--channel",
        "--accept-package-agreements",
    ];
    let mut positional: Vec<&str> = Vec::new();
    let mut skip_next = false;
    for arg in args.iter().skip(index) {
        if skip_next {
            skip_next = false;
            continue;
        }
        let trimmed = arg.trim();
        if trimmed.starts_with('-') {
            if skip_value_flags
                .iter()
                .any(|flag| trimmed.eq_ignore_ascii_case(flag))
            {
                skip_next = true;
            }
            continue;
        }
        positional.push(trimmed);
    }
    positional
        .into_iter()
        .find_map(|value| normalize_package(kind, value))
}

fn normalize_package(kind: ManagerKind, raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() || value.starts_with('-') {
        return None;
    }
    let normalized = match kind {
        ManagerKind::Npm | ManagerKind::Pnpm => {
            if let Some(rest) = value.strip_prefix('@') {
                match rest.match_indices('@').next() {
                    Some((index, _)) => format!("@{}", &rest[..index]),
                    None => value.to_string(),
                }
            } else {
                value.split('@').next().unwrap_or(value).to_string()
            }
        }
        ManagerKind::Uv | ManagerKind::Pipx => {
            let value = value.split('[').next().unwrap_or(value);
            value
                .split(['=', '<', '>', '~', '!'])
                .next()
                .unwrap_or(value)
                .to_string()
        }
        ManagerKind::Winget | ManagerKind::Scoop | ManagerKind::Rustup => value.to_string(),
    };
    (!normalized.is_empty()).then_some(normalized)
}

fn managed_node_dirs() -> Vec<PathBuf> {
    let program_files =
        std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    vec![
        DataPaths::tool_current_dir("node"),
        Path::new(&program_files)
            .join("DTCHelper")
            .join("toolchains")
            .join("node")
            .join("current"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_cover_path_and_common_locations() {
        let scoop = command_candidates(ManagerKind::Scoop);
        assert!(
            scoop
                .iter()
                .any(|item| item.to_lowercase().ends_with(r"\scoop\shims\scoop.cmd")),
            "应包含 Scoop 默认目录：{scoop:?}"
        );

        let uv = command_candidates(ManagerKind::Uv);
        assert!(
            uv.iter()
                .any(|item| item.to_lowercase().ends_with(r"\.local\bin\uv.exe"))
        );

        let npm = command_candidates(ManagerKind::Npm);
        assert!(npm.iter().any(|item| item.to_lowercase().contains("node")));
    }

    #[test]
    fn recognises_known_manager_directories() {
        assert_eq!(
            manager_for_path(r"C:\Users\me\AppData\Roaming\npm\tauri.cmd"),
            Some(ManagerKind::Npm)
        );
        assert_eq!(
            manager_for_path(r"C:\Users\me\scoop\shims\git.exe"),
            Some(ManagerKind::Scoop)
        );
        assert_eq!(
            manager_for_path(r"C:\Users\me\AppData\Local\Microsoft\WinGet\Packages\x\y.exe"),
            Some(ManagerKind::Winget)
        );
        assert_eq!(
            manager_for_path(r"C:\Users\me\AppData\Local\pnpm\pnpm.exe"),
            Some(ManagerKind::Pnpm)
        );
        assert_eq!(
            manager_for_path(r"C:\Users\me\.cargo\bin\rustc.exe"),
            Some(ManagerKind::Rustup)
        );
        // 共享目录不猜测。
        assert_eq!(manager_for_path(r"C:\Users\me\.local\bin\ruff.exe"), None);
        assert_eq!(manager_for_path(r"C:\Tools\custom\app.exe"), None);
    }

    #[test]
    fn derives_uninstall_args_for_supported_package_managers() {
        let args = |items: &[&str]| {
            items
                .iter()
                .map(|item| item.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            derive_uninstall_args(
                ManagerKind::Npm,
                &args(&[
                    "install",
                    "-g",
                    "@scope/demo@1.2.3",
                    "--registry=https://example.com"
                ])
            ),
            args(&["uninstall", "-g", "@scope/demo"])
        );
        assert_eq!(
            derive_uninstall_args(ManagerKind::Pnpm, &args(&["add", "-g", "demo@2.0.0"])),
            args(&["remove", "-g", "demo"])
        );
        assert_eq!(
            derive_uninstall_args(ManagerKind::Uv, &args(&["tool", "install", "ruff==0.9.0"])),
            args(&["tool", "uninstall", "ruff"])
        );
        assert_eq!(
            derive_uninstall_args(ManagerKind::Pipx, &args(&["install", "black"])),
            args(&["uninstall", "black"])
        );
        assert_eq!(
            derive_uninstall_args(
                ManagerKind::Winget,
                &args(&["install", "--id", "Git.Git", "-e"])
            ),
            args(&[
                "uninstall",
                "--id",
                "Git.Git",
                "--silent",
                "--accept-source-agreements"
            ])
        );
        assert_eq!(
            derive_uninstall_args(ManagerKind::Scoop, &args(&["install", "git"])),
            args(&["uninstall", "git"])
        );
        assert!(derive_uninstall_args(ManagerKind::Rustup, &args(&["-y"])).is_empty());
        assert!(derive_uninstall_args(ManagerKind::Npm, &args(&["install", "-g"])).is_empty());
    }

    #[test]
    fn adapts_npm_to_pnpm_and_uv_to_pipx() {
        let npm = InstallActionConfig {
            mode: crate::models::InstallMode::Manager,
            manager: Some("npm".to_string()),
            executable: None,
            args: vec![
                "install".to_string(),
                "-g".to_string(),
                "@scope/demo@1.0.0".to_string(),
                "--registry=https://example.com".to_string(),
            ],
            env: Vec::new(),
            config_file: None,
            path: Some(r"%APPDATA%\npm".to_string()),
            base_dir: None,
            backup: false,
            backup_dir: None,
        };
        let pnpm = adapt_action(&npm, ManagerKind::Pnpm).expect("npm 应可切换为 pnpm");
        assert_eq!(pnpm.manager.as_deref(), Some("pnpm"));
        assert_eq!(pnpm.args[0], "add");
        assert_eq!(pnpm.path.as_deref(), Some(r"%LOCALAPPDATA%\pnpm"));
        assert_eq!(
            derive_uninstall_args(ManagerKind::Pnpm, &pnpm.args),
            vec!["remove", "-g", "@scope/demo"]
        );
        assert!(adapt_action(&npm, ManagerKind::Uv).is_none());

        let uv = InstallActionConfig {
            manager: Some("uv".to_string()),
            args: vec![
                "tool".to_string(),
                "install".to_string(),
                "ruff".to_string(),
            ],
            ..npm.clone()
        };
        let pipx = adapt_action(&uv, ManagerKind::Pipx).expect("uv 应可切换为 pipx");
        assert_eq!(pipx.args, vec!["install".to_string(), "ruff".to_string()]);
        let back = adapt_action(&pipx, ManagerKind::Uv).expect("pipx 应可切换为 uv");
        assert_eq!(
            back.args,
            vec![
                "tool".to_string(),
                "install".to_string(),
                "ruff".to_string()
            ]
        );
        assert_eq!(
            manager_choices(ManagerKind::Npm),
            vec![ManagerKind::Npm, ManagerKind::Pnpm]
        );
    }
}
