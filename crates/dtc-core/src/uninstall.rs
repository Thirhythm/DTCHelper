//! 卸载编排：便携目录、注册表卸载项与管理器安装。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::detection::ToolDetector;
use crate::models::{
    InstallActionConfig, InstallMode, InstallScope, MANAGER_NAMES, ManagerKind, ToolDefinition,
    render_template,
};
use crate::package_manager;
use crate::tasks::{ErrorKind, TaskContext, TaskError};
use crate::win::env;
use crate::win::junction;
use crate::win::path_utils;
use crate::win::paths::DataPaths;
use crate::win::process::{self, ProcessRequest};

pub struct UninstallRequest<'a> {
    pub tool: &'a ToolDefinition,
    pub scope: InstallScope,
    pub version: Option<String>,
    /// 安装时实际使用的包管理器；为空时使用 YAML 默认管理器。
    pub manager: Option<ManagerKind>,
}

struct UninstallEntry {
    display_name: String,
    install_location: Option<String>,
    uninstall_string: String,
    quiet_uninstall_string: Option<String>,
    machine_wide: bool,
}

struct UninstallCommand {
    executable: String,
    arguments: String,
}

pub struct UninstallService;

impl UninstallService {
    pub async fn uninstall(
        request: UninstallRequest<'_>,
        context: &TaskContext,
    ) -> Result<(), TaskError> {
        let tool = request.tool;
        let scope = request.scope;
        let base_action = tool.install_for(scope).ok_or_else(|| {
            TaskError::failed(format!("{} 未配置{}安装方式", tool.name, scope.label()))
        })?;

        context.log(format!("开始卸载 {}（{}）", tool.name, scope.label()));
        context.progress(Some(0.05), Some("清理安装文件"));

        match base_action.mode {
            InstallMode::Portable => remove_portable(tool, context)?,
            InstallMode::Installer => {
                if has_script(tool) {
                    run_custom_uninstall(tool, context).await?;
                } else {
                    run_registered_uninstaller(&request, context).await?;
                }
            }
            InstallMode::Manager => {
                let Some(base_kind) = base_action.manager_kind() else {
                    return Err(TaskError::failed(format!(
                        "不支持的安装管理器：{}（可选 {}）",
                        base_action.manager.as_deref().unwrap_or("未指定"),
                        MANAGER_NAMES.join("/")
                    )));
                };
                let kind = request.manager.unwrap_or(base_kind);
                let Some(action) = package_manager::adapt_action(base_action, kind) else {
                    return Err(TaskError::failed(format!(
                        "不支持把安装管理器 {} 切换为 {}",
                        base_kind.as_str(),
                        kind.as_str()
                    )));
                };
                let switched = kind != base_kind;
                if kind == ManagerKind::Rustup {
                    remove_managed_install(&request, context).await?;
                } else if !switched && has_script(tool) {
                    run_custom_uninstall(tool, context).await?;
                } else {
                    run_manager_uninstall(&request, kind, &action, context).await?;
                }
            }
        }

        if let Some(config) = tool.shortcut.as_ref() {
            let name = config
                .name
                .clone()
                .unwrap_or_else(|| tool.name.clone())
                .trim()
                .to_string();
            if !name.is_empty() {
                context.progress(Some(0.8), Some("清理快捷方式"));
                crate::shortcut::remove(&name, context).await;
            }
        }

        context.progress(Some(0.85), Some("清理环境配置"));
        clean_user_environment(&request, context).await?;

        context.progress(Some(0.95), Some("刷新检测结果"));
        tokio::time::sleep(Duration::from_secs(1)).await;
        let info = ToolDetector::detect(tool).await;
        if info.is_installed() {
            context.warning(format!(
                "卸载后仍检测到 {}：{}",
                info.version.as_deref().unwrap_or("未知版本"),
                info.executable_path.unwrap_or_default()
            ));
        } else {
            context.success(format!("{} 已卸载", tool.name));
        }
        Ok(())
    }
}

/// 安装失败后的残留清理：只调用安装器/包管理器自身的卸载能力，
/// 不处理快捷方式、PATH 与软件源环境变量（由安装回滚单独恢复）。
pub async fn cleanup_partial_install(
    request: UninstallRequest<'_>,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let scope = request.scope;
    let base_action = tool.install_for(scope).ok_or_else(|| {
        TaskError::failed(format!("{} 未配置{}安装方式", tool.name, scope.label()))
    })?;

    match base_action.mode {
        InstallMode::Portable => Ok(()),
        InstallMode::Installer => {
            if has_script(tool) {
                run_custom_uninstall(tool, context).await
            } else {
                match run_registered_uninstaller(&request, context).await {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        context.log(format!("跳过残留清理：{error}"));
                        Ok(())
                    }
                }
            }
        }
        InstallMode::Manager => {
            let Some(base_kind) = base_action.manager_kind() else {
                context.log("未知的安装管理器，跳过残留清理");
                return Ok(());
            };
            let kind = request.manager.unwrap_or(base_kind);
            if kind == ManagerKind::Rustup {
                return Ok(());
            }
            let Some(action) = package_manager::adapt_action(base_action, kind) else {
                context.log(format!(
                    "不支持把安装管理器 {} 切换为 {}，跳过残留清理",
                    base_kind.as_str(),
                    kind.as_str()
                ));
                return Ok(());
            };
            if kind == base_kind && has_script(tool) {
                run_custom_uninstall(tool, context).await
            } else {
                match run_manager_uninstall(&request, kind, &action, context).await {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        context.log(format!("跳过残留清理：{error}"));
                        Ok(())
                    }
                }
            }
        }
    }
}

fn has_script(tool: &ToolDefinition) -> bool {
    tool.uninstall
        .as_ref()
        .and_then(|spec| spec.script.as_deref())
        .map(|script| !script.trim().is_empty())
        .unwrap_or(false)
}

fn remove_portable(tool: &ToolDefinition, context: &TaskContext) -> Result<(), TaskError> {
    let base = DataPaths::toolchains_dir().join(&tool.id);
    let current = DataPaths::tool_current_dir(&tool.id);
    if current.exists() || junction::exists(&current) {
        context.log(format!("移除版本链接 {}", current.display()));
        remove_path(&current)?;
    }
    if base.exists() {
        std::fs::remove_dir_all(&base)
            .map_err(|error| TaskError::failed(format!("删除安装目录失败：{error}")))?;
        context.success(format!("已删除安装目录 {}", base.display()));
    } else {
        context.log(format!("未找到安装目录 {}", base.display()));
    }
    Ok(())
}

fn remove_path(path: &Path) -> Result<(), TaskError> {
    if junction::exists(path) {
        junction::remove(path).map_err(TaskError::from)?;
        return Ok(());
    }
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

async fn run_custom_uninstall(
    tool: &ToolDefinition,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let Some(spec) = tool.uninstall.as_ref() else {
        return Ok(());
    };
    let Some(script) = spec
        .script
        .as_deref()
        .filter(|item| !item.trim().is_empty())
    else {
        return Ok(());
    };

    let mut variables = tool.builtin_variables();
    variables.push((
        "toolDir".to_string(),
        DataPaths::toolchains_dir()
            .join(&tool.id)
            .display()
            .to_string(),
    ));
    variables.push((
        "installDir".to_string(),
        DataPaths::tool_current_dir(&tool.id).display().to_string(),
    ));
    let script = render_template(script, &variables).map_err(TaskError::failed)?;

    context.progress(Some(0.3), Some("清理安装文件"));
    context.log("执行自定义卸载脚本");
    let output = process::powershell(
        &format!("$ErrorActionPreference = 'Stop'\n{script}"),
        Duration::from_secs(600),
    )
    .await;
    if !output.ok() {
        let detail = output.combined();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!("：{detail}")
        };
        return Err(TaskError::failed(format!(
            "卸载脚本执行失败，退出码 {}{suffix}",
            output.exit_code
        )));
    }
    context.success(format!("已清理 {} 安装文件", tool.name));
    Ok(())
}

/// 通过包管理器自身卸载工具（`uninstall.args` 为渲染后的管理器参数）。
async fn run_manager_uninstall(
    request: &UninstallRequest<'_>,
    kind: ManagerKind,
    action: &InstallActionConfig,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let base_kind = tool
        .install_for(request.scope)
        .and_then(|item| item.manager_kind());
    let switched = base_kind != Some(kind);
    let mut raw_args = if switched {
        Vec::new()
    } else {
        tool.uninstall
            .as_ref()
            .map(|spec| spec.args.clone())
            .unwrap_or_default()
    };
    if raw_args.is_empty() {
        raw_args = package_manager::derive_uninstall_args(kind, &action.args);
    }
    if raw_args.is_empty() {
        return Err(TaskError::failed(format!(
            "{} 未配置 {} 卸载方式，且无法从安装参数推断；请填写 uninstall.script 或 uninstall.args",
            tool.name,
            kind.as_str()
        )));
    }
    let Some(manager) = package_manager::find_command(kind) else {
        return Err(TaskError::new(
            ErrorKind::NotFound,
            package_manager::missing_hint(kind),
        ));
    };

    let mut variables = tool.builtin_variables();
    variables.push((
        "mirror".to_string(),
        path_utils::trim_url(&tool.default_mirror().base_url),
    ));
    if let Some(version) = request.version.as_deref().filter(|item| !item.is_empty()) {
        variables.push(("version".to_string(), version.to_string()));
    }
    let args = raw_args
        .iter()
        .map(|argument| render_template(argument, &variables).map_err(TaskError::failed))
        .collect::<Result<Vec<_>, _>>()?;

    context.progress(
        Some(0.3),
        Some(&format!("{} 卸载 {}", kind.as_str(), tool.name)),
    );
    context.log(format!("执行：{manager} {}", args.join(" ")));
    let lower = manager.to_lowercase();
    let mut process_request = ProcessRequest::new(manager)
        .args(args)
        .timeout(Duration::from_secs(900));
    process_request.run_in_shell = lower.ends_with(".cmd") || lower.ends_with(".bat");
    let output = process::run(process_request).await;
    if !output.ok() {
        let detail = output.combined();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!("：{detail}")
        };
        return Err(TaskError::failed(format!(
            "{} 卸载失败，退出码 {}{suffix}",
            kind.as_str(),
            output.exit_code
        )));
    }
    context.success(format!("{} 已卸载 {}", kind.as_str(), tool.name));
    Ok(())
}

async fn run_registered_uninstaller(
    request: &UninstallRequest<'_>,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let entries = find_uninstall_entries(tool, context).await;
    if entries.is_empty() {
        return Err(TaskError::failed(format!(
            "未找到 {} 的卸载程序，请在系统“应用和功能”中手动卸载",
            tool.name
        )));
    }

    let entry = pick_entry(entries, request, context).await?;
    let quiet = entry
        .quiet_uninstall_string
        .clone()
        .filter(|item| !item.trim().is_empty());
    let command_text = quiet
        .clone()
        .unwrap_or_else(|| entry.uninstall_string.clone());
    let mut command = parse_command(&command_text).ok_or_else(|| {
        TaskError::failed(format!("无法解析卸载命令：{}", entry.uninstall_string))
    })?;

    context.log(format!("卸载项：{}", entry.display_name));
    if quiet.is_none() {
        let extra = tool
            .uninstall
            .as_ref()
            .map(|spec| spec.args.clone())
            .unwrap_or_default();
        command = with_silent_args(command, &extra);
    }

    context.progress(Some(0.4), Some("运行卸载程序"));
    let code = if entry.machine_wide {
        crate::win::elevation::run(
            &command.executable,
            &command.arguments,
            Duration::from_secs(1800),
        )
        .await
        .map_err(TaskError::from)?
    } else {
        process::run(
            ProcessRequest::new(command.executable.clone())
                .args(split_command_line(&command.arguments))
                .timeout(Duration::from_secs(1800)),
        )
        .await
        .exit_code
    };

    if code == 3010 || code == 1641 {
        context.warning("卸载完成，需要重启系统生效");
    } else if code == 1605 {
        context.log("卸载项已不存在");
    } else if code != 0 {
        return Err(TaskError::failed(format!("卸载程序退出码 {code}")));
    } else {
        context.success("卸载程序执行完成");
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    Ok(())
}

async fn find_uninstall_entries(
    tool: &ToolDefinition,
    context: &TaskContext,
) -> Vec<UninstallEntry> {
    let needle = tool
        .uninstall
        .as_ref()
        .and_then(|spec| spec.display_name.clone())
        .unwrap_or_else(|| tool.name.clone())
        .trim()
        .to_lowercase();

    let script = format!(
        "$keys = @(\n  \
           'HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*',\n  \
           'HKLM:\\SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*',\n  \
           'HKCU:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\*'\n\
         )\n\
         Get-ItemProperty -Path $keys -ErrorAction SilentlyContinue |\n  \
           Where-Object {{ $_.DisplayName -and -not $_.SystemComponent -and $_.UninstallString -and $_.DisplayName.ToString().Trim().ToLower().StartsWith({needle}) }} |\n  \
           Select-Object DisplayName, InstallLocation, UninstallString, QuietUninstallString, PSPath |\n  \
           ConvertTo-Json -Compress -Depth 3\n",
        needle = process::ps_quote(&needle)
    );

    let output = process::powershell(&script, Duration::from_secs(30)).await;
    let text = output.stdout.trim().to_string();
    if !output.ok() || text.is_empty() {
        if !output.ok() {
            context.warning(format!("读取卸载项失败：{}", output.combined()));
        }
        return Vec::new();
    }

    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        // 单个对象时包装成数组。
        if let Ok(value) = serde_json::from_str::<Value>(&text) {
            if value.is_object() {
                return entries_from_values(vec![value]);
            }
        }
        context.warning("卸载项解析失败");
        return Vec::new();
    };
    entries_from_values(items)
}

fn entries_from_values(items: Vec<Value>) -> Vec<UninstallEntry> {
    let mut entries = Vec::new();
    for item in items {
        let display_name = text_field(&item, "DisplayName");
        let uninstall_string = text_field(&item, "UninstallString");
        if display_name.is_empty() || uninstall_string.is_empty() {
            continue;
        }
        let install_location = text_field(&item, "InstallLocation");
        let quiet = text_field(&item, "QuietUninstallString");
        let pspath = text_field(&item, "PSPath").to_lowercase();
        entries.push(UninstallEntry {
            display_name,
            install_location: if install_location.is_empty() {
                None
            } else {
                Some(install_location)
            },
            uninstall_string,
            quiet_uninstall_string: if quiet.is_empty() { None } else { Some(quiet) },
            machine_wide: pspath.contains("hkey_local_machine"),
        });
    }
    entries
}

fn text_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .map(|item| match item {
            Value::String(text) => text.trim().to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        })
        .unwrap_or_default()
}

async fn pick_entry(
    entries: Vec<UninstallEntry>,
    request: &UninstallRequest<'_>,
    context: &TaskContext,
) -> Result<UninstallEntry, TaskError> {
    if entries.len() == 1 {
        return Ok(entries.into_iter().next().expect("已确认长度为 1"));
    }

    let detected = ToolDetector::detect(request.tool).await;
    if let Some(executable) = detected.executable_path.map(|item| item.to_lowercase()) {
        for entry in &entries {
            if let Some(location) = entry
                .install_location
                .as_ref()
                .map(|item| item.to_lowercase())
            {
                if !location.is_empty() && executable.starts_with(&location) {
                    return Ok(UninstallEntry {
                        display_name: entry.display_name.clone(),
                        install_location: entry.install_location.clone(),
                        uninstall_string: entry.uninstall_string.clone(),
                        quiet_uninstall_string: entry.quiet_uninstall_string.clone(),
                        machine_wide: entry.machine_wide,
                    });
                }
            }
        }
    }

    if let Some(version) = request.version.as_deref().filter(|item| !item.is_empty()) {
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.display_name.contains(version))
        {
            return Ok(UninstallEntry {
                display_name: entry.display_name.clone(),
                install_location: entry.install_location.clone(),
                uninstall_string: entry.uninstall_string.clone(),
                quiet_uninstall_string: entry.quiet_uninstall_string.clone(),
                machine_wide: entry.machine_wide,
            });
        }
    }

    context.log(format!(
        "多个匹配卸载项：{}",
        entries
            .iter()
            .map(|entry| entry.display_name.clone())
            .collect::<Vec<_>>()
            .join("、")
    ));
    Err(TaskError::failed(format!(
        "找到多个匹配的 {} 卸载项，请在系统“应用和功能”中手动卸载",
        request.tool.name
    )))
}

async fn remove_managed_install(
    request: &UninstallRequest<'_>,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let action = tool
        .install_for(request.scope)
        .ok_or_else(|| TaskError::failed("缺少安装动作配置"))?;
    if action.manager_kind() != Some(ManagerKind::Rustup) {
        return Err(TaskError::failed(format!(
            "不支持的安装管理器：{}",
            action.manager.as_deref().unwrap_or("未指定")
        )));
    }

    if request.scope == InstallScope::User {
        let cargo_bin = path_utils::expand_environment(
            action
                .path
                .as_deref()
                .unwrap_or(r"%USERPROFILE%\.cargo\bin"),
        );
        let rustup = Path::new(&cargo_bin).join("rustup.exe");
        if rustup.is_file() {
            context.progress(Some(0.3), Some("运行 rustup self uninstall"));
            let output = process::run(
                ProcessRequest::new(rustup.display().to_string())
                    .args(["self", "uninstall", "-y"])
                    .timeout(Duration::from_secs(600)),
            )
            .await;
            if output.ok() {
                context.success("rustup 已卸载");
            } else {
                context.warning(format!("rustup 卸载失败：{}", output.combined()));
            }
        } else {
            context.warning("未找到 rustup，可手动删除 ~/.rustup 与 ~/.cargo");
        }
        return Ok(());
    }

    let base = path_utils::expand_environment(
        action
            .base_dir
            .as_deref()
            .unwrap_or(r"%ProgramData%\DTCHelper\rust"),
    );
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         $base = {base}\n\
         $env:RUSTUP_HOME = Join-Path $base 'rustup'\n\
         $env:CARGO_HOME = Join-Path $base 'cargo'\n\
         $rustup = Join-Path $env:CARGO_HOME 'bin\\rustup.exe'\n\
         if (Test-Path -LiteralPath $rustup) {{\n  \
           try {{ & $rustup self uninstall -y | Out-Null }} catch {{ }}\n\
         }}\n\
         if (Test-Path -LiteralPath $base) {{ Remove-Item -LiteralPath $base -Recurse -Force }}\n\
         $prefix = $base.ToLower()\n\
         $entries = @([Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';' | Where-Object {{ $_ -and $_.Trim() -ne '' -and -not $_.Trim().ToLower().StartsWith($prefix) }})\n\
         [Environment]::SetEnvironmentVariable('Path', ($entries -join ';'), 'Machine')\n\
         [Environment]::SetEnvironmentVariable('RUSTUP_HOME', $null, 'Machine')\n\
         [Environment]::SetEnvironmentVariable('CARGO_HOME', $null, 'Machine')\n",
        base = process::ps_quote(&base)
    );

    context.progress(Some(0.3), Some("删除 Rust 工具链（需要管理员权限）"));
    let code = crate::win::elevation::run_powershell(&script, Duration::from_secs(1200))
        .await
        .map_err(TaskError::from)?;
    if code != 0 {
        return Err(TaskError::failed(format!(
            "{} {} 卸载失败，退出码 {code}",
            InstallScope::System.label(),
            tool.name
        )));
    }
    context.success(format!("已删除 {base}"));
    Ok(())
}

async fn clean_user_environment(
    request: &UninstallRequest<'_>,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let action = tool
        .install_for(request.scope)
        .ok_or_else(|| TaskError::failed("缺少安装动作配置"))?;
    let toolchains = DataPaths::toolchains_dir().display().to_string();
    let mut prefixes: Vec<String> = Vec::new();

    if request.scope == InstallScope::User {
        match action.mode {
            InstallMode::Portable => {
                prefixes.push(
                    DataPaths::toolchains_dir()
                        .join(&tool.id)
                        .display()
                        .to_string(),
                );
            }
            InstallMode::Manager => {
                // 包管理器的全局目录由多个工具共用，卸载时保留 PATH 条目；仅 rustup 使用独立目录。
                let shared = action
                    .manager_kind()
                    .is_some_and(|kind| kind.is_package_manager());
                if !shared {
                    if let Some(path) = action.path.as_deref().filter(|item| !item.is_empty()) {
                        prefixes.push(path_utils::expand_environment(path));
                    }
                }
            }
            InstallMode::Installer => {
                if has_script(tool) {
                    prefixes.push(
                        DataPaths::toolchains_dir()
                            .join(&tool.id)
                            .display()
                            .to_string(),
                    );
                }
            }
        }
    }

    if !prefixes.is_empty() {
        let current = env::get_path(InstallScope::User);
        let remaining: Vec<String> = path_utils::split_path(&current)
            .into_iter()
            .filter(|entry| {
                !prefixes
                    .iter()
                    .any(|prefix| path_utils::is_inside(entry, prefix))
            })
            .collect();
        let value = remaining.join(";");
        if value != current {
            env::set_path(&value, InstallScope::User).await?;
            context.log(format!("已从用户 PATH 移除 {} 条目", tool.name));
        }
    }

    if action.mode == InstallMode::Portable {
        for key in action.env.iter().map(|(key, _)| key) {
            let Some(value) = env::get_variable(key, InstallScope::User) else {
                continue;
            };
            if !path_utils::is_inside(&value, &toolchains) {
                continue;
            }
            env::remove_variable(key, InstallScope::User).await?;
            context.log(format!("已删除用户环境变量 {key}"));
        }
    }

    // 收集所有软件源声明的环境变量取值，兼容带 {{mirror}} 的模板。
    let mut candidates: Vec<(String, Vec<String>)> = Vec::new();
    for source in &tool.package_sources {
        for (key, template) in &source.env {
            let position = match candidates.iter().position(|(name, _)| name == key) {
                Some(position) => position,
                None => {
                    candidates.push((key.clone(), Vec::new()));
                    candidates.len() - 1
                }
            };
            let values = &mut candidates[position].1;
            if !values.contains(&template.trim().to_string()) {
                values.push(template.trim().to_string());
            }
            for mirror in &tool.mirrors {
                let mut variables = tool.builtin_variables();
                variables.push(("mirror".to_string(), path_utils::trim_url(&mirror.base_url)));
                if let Ok(rendered) = render_template(template, &variables) {
                    let rendered = rendered.trim().to_string();
                    if !values.contains(&rendered) {
                        values.push(rendered);
                    }
                }
            }
        }
    }

    for (key, values) in candidates {
        let Some(value) = env::get_variable(&key, InstallScope::User) else {
            continue;
        };
        if !values.iter().any(|item| item.trim() == value.trim()) {
            continue;
        }
        env::remove_variable(&key, InstallScope::User).await?;
        context.log(format!("已删除用户环境变量 {key}"));
    }

    if request.scope == InstallScope::User {
        let keys = tool
            .uninstall
            .as_ref()
            .map(|spec| spec.env_keys.clone())
            .unwrap_or_default();
        for key in keys {
            let Some(value) = env::get_variable(&key, InstallScope::User) else {
                continue;
            };
            // 仅清理指向本应用工具目录的值，避免覆盖用户原有配置。
            if !path_utils::is_inside(&value, &toolchains) {
                continue;
            }
            env::remove_variable(&key, InstallScope::User).await?;
            context.log(format!("已删除用户环境变量 {key}"));
        }
    }

    Ok(())
}

fn with_silent_args(command: UninstallCommand, args: &[String]) -> UninstallCommand {
    let name = Path::new(&command.executable)
        .file_name()
        .map(|item| item.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name == "msiexec.exe" {
        if let Ok(regex) = regex::Regex::new(r"\{[A-Fa-f0-9-]+\}") {
            if let Some(found) = regex.find(&command.arguments) {
                return UninstallCommand {
                    executable: command.executable,
                    arguments: format!("/X{} /qn /norestart", found.as_str()),
                };
            }
        }
    }
    if args.is_empty() {
        return command;
    }
    let joined = args.join(" ");
    let arguments = if command.arguments.is_empty() {
        joined
    } else {
        format!("{} {}", command.arguments, joined)
    };
    UninstallCommand {
        executable: command.executable,
        arguments,
    }
}

fn parse_command(raw: &str) -> Option<UninstallCommand> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix('"') {
        let end = rest.find('"')?;
        if end == 0 {
            return None;
        }
        let executable = rest[..end].to_string();
        let arguments = rest[end + 1..].trim().to_string();
        return Some(UninstallCommand {
            executable,
            arguments,
        });
    }
    match text.find(' ') {
        None => Some(UninstallCommand {
            executable: text.to_string(),
            arguments: String::new(),
        }),
        Some(index) => Some(UninstallCommand {
            executable: text[..index].to_string(),
            arguments: text[index + 1..].trim().to_string(),
        }),
    }
}

fn split_command_line(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut buffer = String::new();
    let mut in_quotes = false;
    for character in raw.chars() {
        if character == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && (character == ' ' || character == '\t') {
            if !buffer.is_empty() {
                args.push(std::mem::take(&mut buffer));
            }
            continue;
        }
        buffer.push(character);
    }
    if !buffer.is_empty() {
        args.push(buffer);
    }
    args
}

/// 供界面展示的路径（保留占位，避免未使用告警）。
#[allow(dead_code)]
fn tool_dir(tool_id: &str) -> PathBuf {
    DataPaths::toolchains_dir().join(tool_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_plain_commands() {
        let quoted = parse_command(r#""C:\Program Files\App\uninst.exe" /S"#).expect("应解析");
        assert_eq!(quoted.executable, r"C:\Program Files\App\uninst.exe");
        assert_eq!(quoted.arguments, "/S");

        let plain = parse_command("C:\\App\\unins000.exe").expect("应解析");
        assert_eq!(plain.executable, "C:\\App\\unins000.exe");
        assert!(plain.arguments.is_empty());
        assert!(parse_command("   ").is_none());
    }

    #[test]
    fn rewrites_msi_uninstall_to_quiet() {
        let command = parse_command(r#"MsiExec.exe /I{12345678-1234-1234-1234-1234567890AB}"#)
            .expect("应解析");
        let rewritten = with_silent_args(command, &["/S".to_string()]);
        assert_eq!(
            rewritten.arguments,
            "/X{12345678-1234-1234-1234-1234567890AB} /qn /norestart"
        );
    }

    #[test]
    fn appends_silent_args_when_missing() {
        let command = parse_command(r#""C:\App\uninst.exe" /currentuser"#).expect("应解析");
        let rewritten = with_silent_args(command, &["/S".to_string(), "/NORESTART".to_string()]);
        assert_eq!(rewritten.arguments, "/currentuser /S /NORESTART");
    }

    #[test]
    fn splits_command_line_with_quotes() {
        let args = split_command_line(r#"/S "/D=C:\Program Files\App" /NORESTART"#);
        assert_eq!(
            args,
            vec![
                "/S".to_string(),
                r"/D=C:\Program Files\App".to_string(),
                "/NORESTART".to_string()
            ]
        );
    }
}
