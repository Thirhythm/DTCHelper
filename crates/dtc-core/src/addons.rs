//! 下载并安装工具的可选附加组件（如 Godot 导出模板）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::install::format_bytes;
use crate::models::{ToolAddon, ToolDefinition, render_template, version_variables};
use crate::tasks::{ErrorKind, TaskContext, TaskError};
use crate::win::archive;
use crate::win::download::DownloadClient;
use crate::win::hash;
use crate::win::path_utils;
use crate::win::paths::DataPaths;
use crate::win::process::{self, ProcessRequest};

/// 安装勾选的附加组件；单个组件失败只记录警告。
pub async fn install(
    downloads: &DownloadClient,
    tool: &ToolDefinition,
    mirror_base_url: &str,
    version: &str,
    install_dir: &str,
    selected: &[String],
    context: &TaskContext,
) -> Result<(), TaskError> {
    let addons: Vec<&ToolAddon> = tool
        .addons
        .iter()
        .filter(|addon| selected.iter().any(|id| id == &addon.id))
        .collect();
    if addons.is_empty() {
        return Ok(());
    }

    let mut variables = tool.builtin_variables();
    variables.push(("mirror".to_string(), path_utils::trim_url(mirror_base_url)));
    variables.push(("installDir".to_string(), install_dir.to_string()));
    variables.extend(version_variables(tool, version));

    let count = addons.len();
    for (index, addon) in addons.into_iter().enumerate() {
        context.check_canceled()?;
        let base = 0.9 + 0.04 * index as f64 / count as f64;
        let end = 0.9 + 0.04 * (index + 1) as f64 / count as f64;

        let mut addon_variables = variables.clone();
        let file_name = addon
            .file_name
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|template| render_template(template, &addon_variables))
            .transpose()
            .map_err(TaskError::failed)?;
        if let Some(file_name) = &file_name {
            addon_variables.push(("fileName".to_string(), file_name.clone()));
        }

        if addon.is_script() {
            match run_script(addon, &addon_variables, context, base).await {
                Ok(()) => {}
                Err(error) if error.canceled => return Err(error),
                Err(error) => context.warning(format!("{} 安装失败：{}", addon.name, error)),
            }
            continue;
        }

        let Some(url_template) = addon.url.as_deref() else {
            context.warning(format!("{} 缺少下载地址，跳过", addon.name));
            continue;
        };
        let url = match render_template(url_template, &addon_variables) {
            Ok(url) => url,
            Err(error) => {
                context.warning(format!("{} 安装失败：{error}", addon.name));
                continue;
            }
        };
        let archive_name = file_name
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| url_file_name(&url));
        if file_name.is_none() {
            addon_variables.push(("fileName".to_string(), archive_name.clone()));
        }
        let archive_path = DataPaths::downloads_dir().join(&archive_name);

        let outcome = install_archive(
            downloads,
            tool,
            addon,
            &url,
            &archive_path,
            &addon_variables,
            context,
            base,
            end,
        )
        .await;
        match outcome {
            Ok(()) => {}
            Err(error) if error.canceled => return Err(error),
            Err(error) => context.warning(format!("{} 安装失败：{}", addon.name, error)),
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn install_archive(
    downloads: &DownloadClient,
    tool: &ToolDefinition,
    addon: &ToolAddon,
    url: &str,
    archive_path: &Path,
    addon_variables: &[(String, String)],
    context: &TaskContext,
    base: f64,
    end: f64,
) -> Result<(), TaskError> {
    context.progress(Some(base), Some(&format!("下载 {}", addon.name)));
    context.log(format!("{} 下载地址：{url}", addon.name));

    let progress_context = context.clone();
    let addon_name = addon.name.clone();
    let reporter =
        Arc::new(
            move |received: u64, total: Option<u64>| match total.filter(|value| *value > 0) {
                Some(total) => progress_context.progress(
                    Some(base + (end - base) * (received as f64 / total as f64)),
                    Some(&format!(
                        "{} {} / {}",
                        addon_name,
                        format_bytes(received),
                        format_bytes(total)
                    )),
                ),
                None => progress_context.progress(
                    Some(base),
                    Some(&format!("{} {}", addon_name, format_bytes(received))),
                ),
            },
        );

    downloads
        .download(
            url,
            archive_path,
            Some(reporter),
            Some(context.cancel_flag()),
            Duration::from_secs(1800),
        )
        .await
        .map_err(TaskError::from)?;
    context.success(format!("下载完成：{}", archive_path.display()));
    context.check_canceled()?;

    if let Some(expected) =
        expected_addon_sha256(downloads, addon, addon_variables, archive_path, context).await?
    {
        verify_addon_file(archive_path, &expected, &addon.name, context).await?;
    }

    let staging = DataPaths::temp_dir().join(format!("{}_{}_{}", tool.id, addon.id, millis()));
    let result = async {
        let root = archive::extract(archive_path, &staging)?;
        let source = match addon.strip_root.as_deref().map(str::trim) {
            Some(strip) if !strip.is_empty() => root.join(strip),
            _ => root,
        };
        if !source.exists() {
            return Err(TaskError::failed(format!(
                "{} 解压目录不存在：{}",
                addon.name,
                source.display()
            )));
        }
        let target_template = addon.target.as_deref().unwrap_or_default();
        let target = path_utils::expand_environment(
            &render_template(target_template, addon_variables).map_err(TaskError::failed)?,
        );
        context.log(format!("安装 {} 到 {target}", addon.name));
        copy_directory(&source, Path::new(&target))?;
        context.success(format!("已安装 {}：{target}", addon.name));
        Ok(())
    }
    .await;
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// 执行脚本型附加组件（如 MSYS2 工具链），实时输出日志。
async fn run_script(
    addon: &ToolAddon,
    variables: &[(String, String)],
    context: &TaskContext,
    base: f64,
) -> Result<(), TaskError> {
    let script = render_template(addon.script.as_deref().unwrap_or_default(), variables)
        .map_err(TaskError::failed)?;
    context.progress(Some(base), Some(&format!("安装 {}", addon.name)));
    context.log(format!("执行 {} 安装脚本，可能需要较长时间", addon.name));

    let command = format!(
        "$ProgressPreference = \"SilentlyContinue\"; \
         [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
         $OutputEncoding = [System.Text.Encoding]::UTF8; {script}"
    );
    let mut request = ProcessRequest::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            command.as_str(),
        ])
        .timeout(Duration::from_secs(3600));
    request.extra_env = vec![
        (
            "DTC_TOOL_INSTALL_DIR".to_string(),
            variable_value(variables, "installDir"),
        ),
        (
            "DTC_TOOL_VERSION".to_string(),
            variable_value(variables, "version"),
        ),
    ];
    request.is_canceled = Some(context.cancel_flag());

    let log_context = context.clone();
    let warning_context = context.clone();
    request.on_line = Some(Arc::new(move |line: &str, is_stderr: bool| {
        if is_stderr {
            warning_context.warning(line);
        } else {
            log_context.log(line);
        }
    }));

    let output = process::run(request).await;
    if context.is_canceled() {
        return Err(TaskError::canceled());
    }
    if !output.ok() {
        return Err(TaskError::failed(format!(
            "{} 安装失败，退出码 {}",
            addon.name, output.exit_code
        )));
    }
    context.success(format!("已安装 {}", addon.name));
    Ok(())
}

/// 解析附加组件期望的 SHA-256：优先使用直接配置的哈希，其次读取校验文件。
async fn expected_addon_sha256(
    downloads: &DownloadClient,
    addon: &ToolAddon,
    variables: &[(String, String)],
    archive_path: &Path,
    context: &TaskContext,
) -> Result<Option<String>, TaskError> {
    if let Some(template) = addon
        .sha256
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let rendered = render_template(template, variables).map_err(TaskError::failed)?;
        let trimmed = rendered.trim();
        let lower = trimmed.to_ascii_lowercase();
        let value = lower.strip_prefix("sha256:").unwrap_or(&lower).trim();
        if !hash::is_sha256(value) {
            return Err(TaskError::failed(format!(
                "{} 的 SHA-256 配置无效（需要 64 位十六进制）：{trimmed}",
                addon.name
            )));
        }
        return Ok(Some(value.to_string()));
    }

    let Some(config) = addon.checksums.as_ref() else {
        context.log(format!(
            "{} 未配置 SHA-256 校验，跳过完整性校验",
            addon.name
        ));
        return Ok(None);
    };
    let url = render_template(&config.url, variables).map_err(TaskError::failed)?;
    context.log(format!("获取 {} 校验文件：{url}", addon.name));
    let text = downloads
        .get_string(&url, Duration::from_secs(30))
        .await
        .map_err(|error| {
            let mut task_error = TaskError::from(error);
            task_error.message = format!("校验文件获取失败：{}", task_error.message);
            task_error
        })?;
    let name = match config
        .file
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(template) => render_template(template, variables).map_err(TaskError::failed)?,
        None => archive_path
            .file_name()
            .and_then(|item| item.to_str())
            .unwrap_or_default()
            .to_string(),
    };
    match hash::find_sha256(&text, &name) {
        Some(value) => Ok(Some(value)),
        None => Err(TaskError::new(
            ErrorKind::Integrity,
            format!("校验文件中没有 {name} 的 SHA-256"),
        )),
    }
}

/// 校验附加组件下载产物；不匹配时删除文件，交由上层决定是否继续。
async fn verify_addon_file(
    path: &Path,
    expected: &str,
    name: &str,
    context: &TaskContext,
) -> Result<(), TaskError> {
    context.log(format!("校验 {} SHA-256：{expected}", name));
    let actual = hash::sha256_file(path)
        .await
        .map_err(|error| TaskError::failed(format!("计算 SHA-256 失败：{error}")))?;
    if !actual.eq_ignore_ascii_case(expected) {
        let _ = tokio::fs::remove_file(path).await;
        return Err(TaskError::new(
            ErrorKind::Integrity,
            format!("{name} SHA-256 校验失败（期望 {expected}，实际 {actual}），已删除下载文件"),
        ));
    }
    context.success(format!("{name} SHA-256 校验通过"));
    Ok(())
}

fn variable_value(variables: &[(String, String)], key: &str) -> String {
    variables
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .unwrap_or_default()
}

fn url_file_name(url: &str) -> String {
    url.rsplit('/')
        .next()
        .map(|value| value.split('?').next().unwrap_or(value))
        .filter(|value| !value.is_empty())
        .unwrap_or("download.bin")
        .to_string()
}

fn copy_directory(source: &Path, target: &Path) -> Result<(), TaskError> {
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name() else {
            continue;
        };
        let destination = target.join(name);
        if path.is_dir() {
            copy_directory(&path, &destination)?;
        } else if path.is_file() {
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&path, &destination)?;
        }
    }
    Ok(())
}

fn millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis())
        .unwrap_or_default()
}

/// Managed directory for system-scope installs (consistent with the uninstall logic).
pub fn system_tool_current_dir(tool_id: &str) -> PathBuf {
    let program_files =
        std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".to_string());
    PathBuf::from(program_files)
        .join("DTCHelper")
        .join("toolchains")
        .join(tool_id)
        .join("current")
}
