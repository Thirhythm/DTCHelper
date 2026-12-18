//! 包管理器适配：命令定位、常见安装目录与安装来源识别。

use std::path::{Path, PathBuf};

use crate::models::ManagerKind;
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
}
