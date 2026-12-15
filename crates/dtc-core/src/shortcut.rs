//! 开始菜单/桌面快捷方式创建与删除。
//!
//! 安装与卸载共用同一套脚本，避免两处逻辑不一致。

use std::path::Path;
use std::time::Duration;

use crate::tasks::TaskContext;
use crate::win::process;

/// 创建开始菜单快捷方式，并按需创建桌面快捷方式。
pub async fn create(
    name: &str,
    target: &str,
    args: &[String],
    create_desktop: bool,
    context: &TaskContext,
) {
    let file_name = process::ps_quote(&format!("{name}.lnk"));
    let working_directory = Path::new(target)
        .parent()
        .map(|item| item.display().to_string())
        .unwrap_or_default();
    let desktop_block = if create_desktop {
        format!(
            "$desktop = [Environment]::GetFolderPath('Desktop')\n\
             $desktopState = New-Shortcut (Join-Path $desktop {file_name})\n\
             Write-Output ('DESKTOP=' + $desktopState)\n"
        )
    } else {
        String::new()
    };

    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         $shell = New-Object -ComObject WScript.Shell\n\
         function New-Shortcut([string]$path) {{\n\
           if (Test-Path -LiteralPath $path) {{ return 'exists' }}\n\
           $lnk = $shell.CreateShortcut($path)\n\
           $lnk.TargetPath = {target}\n\
           $lnk.WorkingDirectory = {working_directory}\n\
           $lnk.Arguments = {arguments}\n\
           $lnk.IconLocation = {icon}\n\
           $lnk.Save()\n\
           return 'created'\n\
         }}\n\
         $programs = Join-Path ([Environment]::GetFolderPath('StartMenu')) 'Programs'\n\
         $startState = New-Shortcut (Join-Path $programs {file_name})\n\
         Write-Output ('START=' + $startState)\n\
         {desktop_block}",
        target = process::ps_quote(target),
        working_directory = process::ps_quote(&working_directory),
        arguments = process::ps_quote(&args.join(" ")),
        icon = process::ps_quote(&format!("{target},0")),
    );

    let output = process::powershell(&script, Duration::from_secs(60)).await;
    if !output.ok() {
        context.warning(format!("创建快捷方式失败：{}", output.combined()));
        return;
    }

    let text = output.stdout.to_uppercase();
    if text.contains("START=CREATED") {
        context.success(format!("已创建开始菜单快捷方式：{name}"));
    } else if text.contains("START=EXISTS") {
        context.log(format!("开始菜单快捷方式已存在：{name}"));
    }
    if !create_desktop {
        return;
    }
    if text.contains("DESKTOP=CREATED") {
        context.success(format!("已创建桌面快捷方式：{name}"));
    } else if text.contains("DESKTOP=EXISTS") {
        context.log(format!("桌面快捷方式已存在：{name}"));
    }
}

/// 删除开始菜单与桌面快捷方式（不存在时静默跳过）。
pub async fn remove(name: &str, context: &TaskContext) {
    let file_name = process::ps_quote(&format!("{name}.lnk"));
    let script = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\n\
         $targets = @(\n\
           (Join-Path (Join-Path ([Environment]::GetFolderPath('StartMenu')) 'Programs') {file_name}),\n\
           (Join-Path ([Environment]::GetFolderPath('Desktop')) {file_name})\n\
         )\n\
         foreach ($target in $targets) {{\n\
           if (Test-Path -LiteralPath $target) {{\n\
             Remove-Item -LiteralPath $target -Force\n\
             Write-Output ('REMOVED=' + $target)\n\
           }}\n\
         }}\n"
    );

    let output = process::powershell(&script, Duration::from_secs(30)).await;
    if !output.ok() {
        context.warning(format!("清理快捷方式失败：{}", output.combined()));
        return;
    }
    if output.stdout.contains("REMOVED=") {
        context.log(format!("已删除 {name} 快捷方式"));
    }
}
