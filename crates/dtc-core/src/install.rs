//! 安装编排：版本解析、下载、便携/安装器/管理器三种安装方式。

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::addons;
use crate::detection::{ToolDetector, expand_file_pattern};
use crate::extensions;
use crate::mirror_stats::{self, MirrorStat};
use crate::models::{
    ChecksumConfig, ConfigFileSpec, InstallActionConfig, InstallMode, InstallScope, MANAGER_NAMES,
    ManagerKind, MirrorOption, PackageSource, ToolDefinition, render_template, version_variables,
};
use crate::package_manager;
use crate::shortcut;
use crate::tasks::{ErrorKind, TaskContext, TaskError};
use crate::uninstall::{UninstallRequest, cleanup_partial_install};
use crate::version::{VersionDigest, VersionResolver, digest_for};
use crate::version_cache::{VersionCache, resolve_cached_with_version_base};
use crate::win::archive;
use crate::win::download::{DownloadClient, RetryHandler, RetryPolicy};
use crate::win::elevation;
use crate::win::env;
use crate::win::hash;
use crate::win::junction;
use crate::win::path_utils;
use crate::win::paths::DataPaths;
use crate::win::process::{self, ProcessRequest};

pub struct InstallRequest<'a> {
    pub tool: &'a ToolDefinition,
    pub scope: InstallScope,
    pub mirror_id: String,
    /// 用户指定版本；为空时从镜像解析最新版本。
    pub version: Option<String>,
    /// 版本目录携带的精确下载地址（无模板工具使用）。
    pub download_url: Option<String>,
    /// 版本目录/版本 API 携带的文件摘要，按安装包文件名匹配后使用。
    pub download_digests: Vec<VersionDigest>,
    /// 下载重试策略（次数与基础退避）。
    pub retry_policy: RetryPolicy,
    /// 用户在安装对话框中选择的包管理器；为空时使用 YAML 默认管理器。
    pub manager: Option<ManagerKind>,
    /// 自定义镜像地址；仅 `mirror_id` 为 `custom` 时使用。
    pub mirror_url: Option<String>,
    /// 自定义镜像单独指定的版本来源地址；为空时沿用 `mirror_url`。
    pub version_base_url: Option<String>,
    /// 用户自定义的镜像回退顺序（按镜像 id）；为空时按 YAML 顺序。
    pub mirror_order: Vec<String>,
    /// 安装后写入的包管理器软件源；为空表示不配置。
    pub package_source: Option<PackageSource>,
    /// 安装完成后需要额外安装的扩展标识。
    pub extensions: Vec<String>,
    /// 承接编辑器扩展的编辑器（安装非编辑器工具时选择）。
    pub editor: Option<&'a ToolDefinition>,
    /// 需要在编辑器中安装的扩展标识。
    pub editor_extensions: Vec<String>,
    /// 需要一并安装的附加组件标识（如导出模板）。
    pub addons: Vec<String>,
    /// 是否在桌面创建快捷方式（开始菜单快捷方式始终创建）。
    pub create_desktop_shortcut: bool,
}

struct Artifact {
    url: String,
    file_name: String,
    sha256: Option<String>,
    checksum_url: Option<String>,
    checksum_file: Option<String>,
}

/// 某个下载源准备好的版本与安装包。
struct PreparedArtifact {
    mirror: MirrorOption,
    version: String,
    installer: Option<PathBuf>,
}

pub struct InstallService;

impl InstallService {
    /// 只计算下载地址与文件名，不产生任何副作用（用于验证与界面预览）。
    pub fn plan(
        tool: &ToolDefinition,
        scope: InstallScope,
        mirror_id: &str,
        version: &str,
    ) -> Result<(String, String), TaskError> {
        let mirror = mirror_for(tool, mirror_id);
        let artifact = build_artifact(tool, scope, &mirror, version)?;
        Ok((artifact.url, artifact.file_name))
    }

    pub async fn install(
        downloads: &DownloadClient,
        request: InstallRequest<'_>,
        context: &TaskContext,
    ) -> Result<String, TaskError> {
        let tool = request.tool;
        let scope = request.scope;

        context.log(format!("开始安装 {}（{}）", tool.name, scope.label()));
        context.progress(Some(0.0), Some("解析版本"));

        let base_action = tool.install_for(scope).ok_or_else(|| {
            TaskError::failed(format!("{} 未配置{}安装方式", tool.name, scope.label()))
        })?;
        // 安装对话框可把 npm 切换为 pnpm、uv 切换为 pipx；按选择适配安装参数与 PATH。
        let action = adapt_install_action(base_action, request.manager)?;

        // 包管理器自行下载安装，跳过本应用的下载阶段。
        let manager_kind = if action.mode == InstallMode::Manager {
            Some(manager_kind_of(&action)?)
        } else {
            None
        };
        let package_install = manager_kind.is_some_and(|kind| kind.is_package_manager());

        let stats = mirror_stats::load();
        let candidates = mirror_candidates(
            tool,
            &request.mirror_id,
            request.mirror_url.as_deref(),
            &request.mirror_order,
            &stats,
        );
        let mut prepared: Option<PreparedArtifact> = None;
        let mut last_error: Option<TaskError> = None;
        let mut custom_failed = false;

        for (index, mirror) in candidates.iter().enumerate() {
            context.check_canceled()?;
            if index > 0 {
                context.warning(format!("切换下载源：{}", mirror.name));
            }
            // 版本列表给出的精确地址只对首选下载源有效，切源后按模板重建。
            let download_url = if index == 0 {
                request.download_url.clone()
            } else {
                None
            };
            match prepare_artifact(
                downloads,
                tool,
                scope,
                mirror,
                request.version.as_deref(),
                download_url,
                &request.download_digests,
                request.version_base_url.as_deref(),
                package_install,
                request.retry_policy,
                context,
            )
            .await
            {
                Ok(value) => {
                    record_mirror_outcome(mirror, true, context);
                    if custom_failed && mirror.id != "custom" {
                        context.warning(format!(
                            "自定义镜像不可用，已回退到 {}（{}）",
                            mirror.name, mirror.base_url
                        ));
                    }
                    prepared = Some(value);
                    break;
                }
                Err(error) if error.canceled || context.is_canceled() => return Err(error),
                Err(error) => {
                    record_mirror_outcome(mirror, false, context);
                    if mirror.id == "custom" {
                        custom_failed = true;
                    }
                    context.warning(format!("下载源 {} 失败：{error}", mirror.name));
                    last_error = Some(error);
                }
            }
        }

        let Some(prepared) = prepared else {
            return Err(last_error
                .unwrap_or_else(|| TaskError::new(ErrorKind::Network, "没有可用的下载源")));
        };
        let mirror = prepared.mirror;
        let version = prepared.version;
        let installer_path = prepared.installer;

        match action.mode {
            InstallMode::Portable => {
                let archive_path = installer_path
                    .as_deref()
                    .ok_or_else(|| TaskError::failed("缺少安装包"))?;
                install_portable(&request, &mirror, &version, archive_path, context).await?;
            }
            InstallMode::Installer => {
                let installer = installer_path
                    .as_deref()
                    .ok_or_else(|| TaskError::failed("缺少安装包"))?;
                run_installer(&request, &mirror, &version, installer, context).await?;
            }
            InstallMode::Manager => {
                let kind = manager_kind.ok_or_else(|| TaskError::failed("缺少安装管理器配置"))?;
                install_with_manager(
                    &request,
                    &mirror,
                    &version,
                    kind,
                    installer_path.as_deref(),
                    context,
                )
                .await?;
            }
        }

        for warning in &tool.install_warnings {
            context.warning(warning.clone());
        }

        let install_dir = match scope {
            InstallScope::User => DataPaths::tool_current_dir(&tool.id),
            InstallScope::System => addons::system_tool_current_dir(&tool.id),
        }
        .display()
        .to_string();
        if !request.addons.is_empty() {
            addons::install(
                downloads,
                tool,
                &mirror.base_url,
                &version,
                &install_dir,
                &request.addons,
                context,
            )
            .await?;
        }

        if !request.extensions.is_empty() {
            extensions::install(tool, &request.extensions, context).await?;
        }

        if let Some(editor) = request.editor {
            if !request.editor_extensions.is_empty() {
                context.log(format!("在 {} 中安装语言扩展", editor.name));
                extensions::install(editor, &request.editor_extensions, context).await?;
            }
        }

        if let Some(source) = &request.package_source {
            configure_package_source(tool, &mirror.base_url, source, &version, context).await?;
        }

        if tool.shortcut.is_some() {
            create_shortcuts(&request, context).await;
        }

        let installed_version =
            if matches!(action.mode, InstallMode::Installer | InstallMode::Manager) {
                let info = ToolDetector::detect(tool).await;
                match info.version.filter(|value| !value.is_empty()) {
                    Some(version) => version,
                    None => version.clone(),
                }
            } else {
                version.clone()
            };

        context.progress(Some(1.0), Some("安装完成"));
        context.success(format!("{} 安装流程结束", tool.name));
        Ok(installed_version)
    }
}

async fn configure_package_source(
    tool: &ToolDefinition,
    mirror_base_url: &str,
    source: &PackageSource,
    version: &str,
    context: &TaskContext,
) -> Result<(), TaskError> {
    context.log(format!("配置 {} 软件源：{}", tool.name, source.name));
    let variables = install_variables(tool, mirror_base_url, version, "", None);
    let keys = source
        .env
        .iter()
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    let snapshot = EnvSnapshot::capture(InstallScope::User, &keys);
    let outcome = async {
        for (key, template) in &source.env {
            let value = render_template(template, &variables).map_err(TaskError::failed)?;
            env::set_variable(key, &value, InstallScope::User).await?;
            context.log(format!("{key}={value}"));
        }
        Ok::<(), TaskError>(())
    }
    .await;
    if outcome.is_err() {
        context.warning("软件源配置失败，正在恢复原环境变量");
        restore_env_snapshot(&snapshot, context).await;
    }
    outcome
}

/// 为桌面程序创建开始菜单快捷方式，并按需创建桌面快捷方式。
async fn create_shortcuts(request: &InstallRequest<'_>, context: &TaskContext) {
    let Some(config) = request.tool.shortcut.as_ref() else {
        return;
    };
    let name = config
        .name
        .clone()
        .unwrap_or_else(|| request.tool.name.clone())
        .trim()
        .to_string();
    if name.is_empty() {
        return;
    }

    context.progress(Some(0.97), Some("创建快捷方式"));
    let Some(target) = resolve_shortcut_target(request).await else {
        context.warning("未找到快捷方式目标程序，跳过创建快捷方式");
        return;
    };

    shortcut::create(
        &name,
        &target,
        &config.args,
        request.create_desktop_shortcut,
        context,
    )
    .await;
}

/// 解析快捷方式目标：绝对路径，或已安装程序目录中的文件名。
async fn resolve_shortcut_target(request: &InstallRequest<'_>) -> Option<String> {
    let config = request.tool.shortcut.as_ref()?;
    let raw = path_utils::expand_environment(config.target.trim());
    if raw.is_empty() {
        return None;
    }

    let install_dir = match request.scope {
        InstallScope::User => DataPaths::tool_current_dir(&request.tool.id),
        InstallScope::System => addons::system_tool_current_dir(&request.tool.id),
    };
    let mut base_dirs = vec![if request.tool.managed_bin_relative.is_empty() {
        install_dir
    } else {
        install_dir.join(&request.tool.managed_bin_relative)
    }];
    if let Some(detected) = ToolDetector::detect(request.tool).await.executable_path {
        if let Some(parent) = Path::new(&detected).parent() {
            base_dirs.push(parent.to_path_buf());
        }
    }

    let mut candidates: Vec<String> = Vec::new();
    if Path::new(&raw).is_absolute() {
        candidates.push(raw.clone());
    }
    for directory in base_dirs {
        candidates.push(directory.join(&raw).display().to_string());
    }

    for candidate in candidates {
        if candidate.contains('*') {
            if let Some(first) = expand_file_pattern(&candidate).into_iter().next() {
                return Some(path_utils::normalize(&first));
            }
            continue;
        }
        if Path::new(&candidate).is_file() {
            return Some(path_utils::normalize(&candidate));
        }
    }
    None
}

fn mirror_for(tool: &ToolDefinition, mirror_id: &str) -> MirrorOption {
    tool.mirrors
        .iter()
        .find(|mirror| mirror.id == mirror_id)
        .cloned()
        .unwrap_or_else(|| tool.default_mirror())
}

/// 下载源候选：首选用户指定的镜像，失败后按失败率（同分按用户回退顺序 /
/// YAML 顺序）自动排列其余镜像。
fn mirror_candidates(
    tool: &ToolDefinition,
    mirror_id: &str,
    mirror_url: Option<&str>,
    mirror_order: &[String],
    stats: &BTreeMap<String, MirrorStat>,
) -> Vec<MirrorOption> {
    let custom_url = mirror_url.map(str::trim).filter(|value| !value.is_empty());
    let selected = match custom_url {
        Some(url) if mirror_id == "custom" => MirrorOption {
            id: "custom".to_string(),
            name: "自定义镜像".to_string(),
            base_url: url.to_string(),
            note: None,
            artifacts: Vec::new(),
        },
        _ => mirror_for(tool, mirror_id),
    };

    let mut candidates = vec![selected];
    candidates.extend(ordered_mirrors(
        &tool.mirrors,
        mirror_order,
        &candidates,
        stats,
    ));
    candidates
}

/// 按平滑失败率排列剩余镜像；同分时按用户配置顺序，未配置则保持 YAML 顺序。
fn ordered_mirrors(
    mirrors: &[MirrorOption],
    order: &[String],
    selected: &[MirrorOption],
    stats: &BTreeMap<String, MirrorStat>,
) -> Vec<MirrorOption> {
    let mut rest: Vec<MirrorOption> = Vec::new();
    for mirror in mirrors {
        let duplicated = selected
            .iter()
            .chain(rest.iter())
            .any(|item| item.base_url.eq_ignore_ascii_case(&mirror.base_url));
        if !duplicated {
            rest.push(mirror.clone());
        }
    }
    let position = |id: &str| {
        order
            .iter()
            .position(|item| item.trim().eq_ignore_ascii_case(id))
            .unwrap_or(usize::MAX)
    };
    rest.sort_by(|left, right| {
        let left_score = mirror_stats::score_for(stats, &left.base_url);
        let right_score = mirror_stats::score_for(stats, &right.base_url);
        left_score
            .total_cmp(&right_score)
            .then_with(|| position(&left.id).cmp(&position(&right.id)))
    });
    rest
}

/// 记录镜像尝试结果，并在失败时把累计失败率写进任务日志。
fn record_mirror_outcome(mirror: &MirrorOption, success: bool, context: &TaskContext) {
    let Some(stat) = mirror_stats::record(&mirror.id, &mirror.name, &mirror.base_url, success)
    else {
        return;
    };
    if !success {
        context.log(format!(
            "下载源 {} 累计失败 {} 次 / 共 {} 次（失败率 {:.0}%）",
            mirror.name,
            stat.failures,
            stat.attempts(),
            stat.failure_rate() * 100.0
        ));
    }
}

/// 在当前下载源上解析版本、生成地址、下载并校验；失败由调用方切换下一个源。
#[allow(clippy::too_many_arguments)]
async fn prepare_artifact(
    downloads: &DownloadClient,
    tool: &ToolDefinition,
    scope: InstallScope,
    mirror: &MirrorOption,
    requested_version: Option<&str>,
    download_url: Option<String>,
    download_digests: &[VersionDigest],
    version_base_url: Option<&str>,
    skip_download: bool,
    retry_policy: RetryPolicy,
    context: &TaskContext,
) -> Result<PreparedArtifact, TaskError> {
    context.log(format!("使用下载源 {}", mirror.name));
    let mut download_url = download_url;
    let mut api_digests: Vec<VersionDigest> = download_digests.to_vec();
    let version = match requested_version
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(requested) => {
            context.log(format!("使用指定版本 {requested}"));
            requested.to_string()
        }
        None => {
            let resolved = resolve_cached_with_version_base(
                downloads,
                &VersionCache::default_cache(),
                tool,
                &mirror.id,
                &mirror.base_url,
                version_base_url,
            )
            .await
            .map_err(TaskError::failed)?;
            if download_url.is_none() {
                download_url = resolved.download_url.clone();
            }
            if !resolved.digests.is_empty() {
                api_digests = resolved.digests.clone();
            }
            if resolved.from_fallback {
                context.warning(format!(
                    "{}，使用内置版本 {}",
                    resolved.note.as_deref().unwrap_or("无法获取在线版本"),
                    resolved.version
                ));
            } else {
                context.log(format!("镜像解析到版本 {}", resolved.version));
            }
            resolved.version
        }
    };

    if skip_download {
        context.log("使用包管理器安装，跳过下载");
        return Ok(PreparedArtifact {
            mirror: mirror.clone(),
            version,
            installer: None,
        });
    }

    let mut artifact = match download_url {
        Some(url) => artifact_from_url(&url),
        None => match build_artifact(tool, scope, mirror, &version) {
            Ok(artifact) => artifact,
            Err(error) => {
                let url = lookup_download_url(downloads, tool, mirror, &version).await;
                match url {
                    Some(url) => artifact_from_url(&url),
                    None => return Err(error),
                }
            }
        },
    };
    apply_checksum(&mut artifact, tool, scope, mirror, &version)?;
    if artifact.sha256.is_none() {
        if let Some(digest) = digest_for(&api_digests, &artifact.file_name) {
            context.log(format!(
                "使用版本 API 提供的 SHA-256 摘要：{}",
                artifact.file_name
            ));
            artifact.sha256 = Some(digest);
        }
    }

    context.log(format!("下载地址：{}", artifact.url));
    context.log(format!("镜像源：{}", mirror.name));

    let destination = DataPaths::downloads_dir().join(&artifact.file_name);
    let expected = expected_sha256(downloads, &artifact, context).await?;

    let reused = if destination.is_file() {
        match expected.as_deref() {
            Some(expected) => {
                context.log(format!("检查下载缓存：{}", destination.display()));
                match cached_file_matches(&destination, expected).await {
                    Ok(true) => {
                        let part = PathBuf::from(format!("{}.part", destination.display()));
                        let marker = PathBuf::from(format!("{}.part.url", destination.display()));
                        let _ = tokio::fs::remove_file(&part).await;
                        let _ = tokio::fs::remove_file(&marker).await;
                        context.success(format!(
                            "复用下载缓存：{}（{}）",
                            destination.display(),
                            format_bytes(
                                tokio::fs::metadata(&destination)
                                    .await
                                    .map(|metadata| metadata.len())
                                    .unwrap_or(0)
                            )
                        ));
                        true
                    }
                    Ok(false) => {
                        context.warning("缓存文件 SHA-256 不匹配，重新下载");
                        let _ = tokio::fs::remove_file(&destination).await;
                        false
                    }
                    Err(error) => {
                        context.warning(format!("缓存文件读取失败：{error}，重新下载"));
                        let _ = tokio::fs::remove_file(&destination).await;
                        false
                    }
                }
            }
            None => {
                context.log("未配置 SHA-256 校验，不复用下载缓存");
                false
            }
        }
    } else {
        false
    };

    if !reused {
        context.progress(Some(0.02), Some(&format!("下载 {}", artifact.file_name)));

        let cancel_flag = context.cancel_flag();
        let progress_context = context.clone();
        let reporter = std::sync::Arc::new(move |received: u64, total: Option<u64>| {
            match total.filter(|value| *value > 0) {
                Some(total) => progress_context.progress(
                    Some(0.05 + 0.7 * (received as f64 / total as f64)),
                    Some(&format!(
                        "下载中 {} / {}",
                        format_bytes(received),
                        format_bytes(total)
                    )),
                ),
                None => progress_context
                    .progress(None, Some(&format!("下载中 {}", format_bytes(received)))),
            }
        });

        let retry_context = context.clone();
        let on_retry: RetryHandler = std::sync::Arc::new(move |attempt, reason| {
            retry_context.warning(format!("下载中断，第 {attempt} 次重试：{reason}"));
        });
        downloads
            .download_with_policy(
                &artifact.url,
                &destination,
                Some(reporter),
                Some(cancel_flag),
                Duration::from_secs(1800),
                Some(on_retry),
                retry_policy,
            )
            .await
            .map_err(TaskError::from)?;
        context.success(format!("下载完成：{}", destination.display()));
        context.check_canceled()?;
        if let Some(expected) = expected.as_deref() {
            verify_file(&destination, expected, context).await?;
        }
    }

    Ok(PreparedArtifact {
        mirror: mirror.clone(),
        version,
        installer: Some(destination),
    })
}

/// 把 YAML 中的校验配置渲染为具体值；镜像级安装包配置优先于工具级配置。
fn apply_checksum(
    artifact: &mut Artifact,
    tool: &ToolDefinition,
    scope: InstallScope,
    mirror: &MirrorOption,
    version: &str,
) -> Result<(), TaskError> {
    let (sha256_template, checksums) = artifact_checksum_config(tool, scope, mirror);
    let mut variables = install_variables(tool, &mirror.base_url, version, "", None);
    variables.push(("fileName".to_string(), artifact.file_name.clone()));

    if let Some(template) = sha256_template {
        let rendered = render_template(template, &variables).map_err(TaskError::failed)?;
        let trimmed = rendered.trim();
        let lower = trimmed.to_ascii_lowercase();
        let value = lower.strip_prefix("sha256:").unwrap_or(&lower).trim();
        if !value.is_empty() {
            if !hash::is_sha256(value) {
                return Err(TaskError::failed(format!(
                    "{} 的 SHA-256 配置无效（需要 64 位十六进制）：{trimmed}",
                    tool.name
                )));
            }
            artifact.sha256 = Some(value.to_string());
        }
    }

    if let Some(config) = checksums {
        let url = render_template(&config.url, &variables).map_err(TaskError::failed)?;
        artifact.checksum_url = Some(url);
        artifact.checksum_file = match config
            .file
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(template) => {
                Some(render_template(template, &variables).map_err(TaskError::failed)?)
            }
            None => Some(artifact.file_name.clone()),
        };
    }

    Ok(())
}

fn artifact_checksum_config<'a>(
    tool: &'a ToolDefinition,
    scope: InstallScope,
    mirror: &'a MirrorOption,
) -> (Option<&'a str>, Option<&'a ChecksumConfig>) {
    let base = tool.artifact_for(scope);
    let over = mirror
        .artifacts
        .iter()
        .find(|(item, _)| *item == scope)
        .map(|(_, artifact)| artifact);
    let sha256 = over
        .and_then(|artifact| artifact.sha256.as_deref())
        .or_else(|| base.and_then(|artifact| artifact.sha256.as_deref()));
    let checksums = over
        .and_then(|artifact| artifact.checksums.as_ref())
        .or_else(|| base.and_then(|artifact| artifact.checksums.as_ref()));
    (sha256, checksums)
}

/// 解析期望的 SHA-256：优先使用直接配置的哈希，其次读取校验文件。
async fn expected_sha256(
    downloads: &DownloadClient,
    artifact: &Artifact,
    context: &TaskContext,
) -> Result<Option<String>, TaskError> {
    if let Some(value) = artifact.sha256.as_deref().filter(|value| !value.is_empty()) {
        return Ok(Some(value.to_string()));
    }
    let Some(url) = artifact.checksum_url.as_deref() else {
        context.log("未配置 SHA-256 校验，跳过完整性校验");
        return Ok(None);
    };

    context.log(format!("获取校验文件：{url}"));
    let text = downloads
        .get_string(url, Duration::from_secs(30))
        .await
        .map_err(|error| {
            let mut task_error = TaskError::from(error);
            task_error.message = format!("校验文件获取失败：{}", task_error.message);
            task_error
        })?;
    let name = artifact
        .checksum_file
        .as_deref()
        .unwrap_or(&artifact.file_name);
    match hash::find_sha256(&text, name) {
        Some(value) => Ok(Some(value)),
        None => Err(TaskError::new(
            ErrorKind::Integrity,
            format!("校验文件中没有 {name} 的 SHA-256"),
        )),
    }
}

async fn cached_file_matches(path: &Path, expected: &str) -> Result<bool, hash::HashError> {
    let actual = hash::sha256_file(path).await?;
    Ok(actual.eq_ignore_ascii_case(expected))
}

/// 校验下载产物；不匹配时删除文件，交给上层切换下载源重试。
async fn verify_file(path: &Path, expected: &str, context: &TaskContext) -> Result<(), TaskError> {
    context.log(format!("校验 SHA-256：{expected}"));
    let actual = hash::sha256_file(path)
        .await
        .map_err(|error| TaskError::failed(format!("计算 SHA-256 失败：{error}")))?;
    if !actual.eq_ignore_ascii_case(expected) {
        let _ = tokio::fs::remove_file(path).await;
        return Err(TaskError::new(
            ErrorKind::Integrity,
            format!(
                "SHA-256 校验失败（期望 {expected}，实际 {actual}），已删除下载文件；请更换下载源重试"
            ),
        ));
    }
    context.success("SHA-256 校验通过");
    Ok(())
}

fn artifact_from_url(url: &str) -> Artifact {
    let name = reqwest::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            parsed
                .path_segments()
                .and_then(|segments| segments.rev().find(|item| !item.is_empty()))
                .map(str::to_string)
        })
        .unwrap_or_else(|| "download.bin".to_string());
    Artifact {
        url: url.to_string(),
        file_name: name,
        sha256: None,
        checksum_url: None,
        checksum_file: None,
    }
}

fn build_artifact(
    tool: &ToolDefinition,
    scope: InstallScope,
    mirror: &MirrorOption,
    version: &str,
) -> Result<Artifact, TaskError> {
    let base = tool.artifact_for(scope);
    let override_artifact = mirror
        .artifacts
        .iter()
        .find(|(item, _)| *item == scope)
        .map(|(_, artifact)| artifact);

    if base.is_none() && override_artifact.is_none() {
        return Err(TaskError::failed(format!(
            "{} 未配置{}安装包",
            tool.name,
            scope.label()
        )));
    }

    let file_name_template = override_artifact
        .and_then(|artifact| artifact.file_name.clone())
        .or_else(|| base.and_then(|artifact| artifact.file_name.clone()));
    let url_template = override_artifact
        .and_then(|artifact| artifact.url.clone())
        .or_else(|| base.and_then(|artifact| artifact.url.clone()));

    let Some(url_template) = url_template.filter(|item| !item.is_empty()) else {
        return Err(TaskError::failed(format!(
            "{} 未配置{}下载地址",
            tool.name,
            scope.label()
        )));
    };

    let mut variables = install_variables(tool, &mirror.base_url, version, "", None);
    let file_name = match file_name_template.filter(|item| !item.is_empty()) {
        Some(template) => render_template(&template, &variables).map_err(TaskError::failed)?,
        None => {
            let url = render_template(&url_template, &variables).map_err(TaskError::failed)?;
            artifact_from_url(&url).file_name
        }
    };
    variables.push(("fileName".to_string(), file_name.clone()));
    let url = render_template(&url_template, &variables).map_err(TaskError::failed)?;

    Ok(Artifact {
        url,
        file_name,
        sha256: None,
        checksum_url: None,
        checksum_file: None,
    })
}

async fn lookup_download_url(
    downloads: &DownloadClient,
    tool: &ToolDefinition,
    mirror: &MirrorOption,
    version: &str,
) -> Option<String> {
    if !tool.has_version_list() {
        return None;
    }
    let resolver = VersionResolver::new(downloads);
    let entries = resolver
        .list_versions(tool, &mirror.id, &mirror.base_url)
        .await;
    entries
        .into_iter()
        .find(|entry| entry.version == version)
        .and_then(|entry| entry.download_url)
}

/// 便携式安装的旧状态，失败时用于回滚。
struct PortableRollback {
    staging: PathBuf,
    backup: PathBuf,
    version_dir: PathBuf,
    current_path: PathBuf,
    current_file: PathBuf,
    previous_target: Option<PathBuf>,
    previous_version: Option<String>,
    previous_path: String,
    previous_env: Vec<(String, Option<String>)>,
}

async fn install_portable(
    request: &InstallRequest<'_>,
    mirror: &MirrorOption,
    version: &str,
    archive_path: &Path,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let tool_dir = DataPaths::toolchains_dir().join(&tool.id);
    std::fs::create_dir_all(&tool_dir)?;

    let stamp = millis();
    let staging = tool_dir.join(format!(".staging_{stamp}"));
    let backup = tool_dir.join(format!(".backup_{stamp}"));
    let current_path = DataPaths::tool_current_dir(&tool.id);
    let current_file = DataPaths::tool_current_file(&tool.id);
    let version_dir = DataPaths::tool_version_dir(&tool.id, &version_dir_name(version));

    let action = tool
        .install_for(request.scope)
        .ok_or_else(|| TaskError::failed("缺少安装动作配置"))?;
    let rollback = PortableRollback {
        staging: staging.clone(),
        backup: backup.clone(),
        version_dir: version_dir.clone(),
        current_path: current_path.clone(),
        current_file,
        previous_target: junction::read_target(&current_path)
            .ok()
            .filter(|path| path.exists()),
        previous_version: ToolDetector::managed_version(&tool.id),
        previous_path: env::get_path(InstallScope::User),
        previous_env: action
            .env
            .iter()
            .map(|(key, _)| (key.clone(), env::get_variable(key, InstallScope::User)))
            .collect(),
    };

    let outcome = install_portable_steps(
        request,
        mirror,
        version,
        archive_path,
        &tool_dir,
        &rollback,
        context,
    )
    .await;

    match outcome {
        Ok(()) => {
            if backup.exists() {
                match std::fs::remove_dir_all(&backup) {
                    Ok(()) => context.log(format!("已删除旧版本备份 {}", backup.display())),
                    Err(error) => {
                        context.warning(format!("无法删除旧版本备份 {}：{error}", backup.display()))
                    }
                }
            }
            prune_versions(&tool_dir, &version_dir, context);
            Ok(())
        }
        Err(error) => {
            if error.canceled {
                context.warning("安装已取消，正在清理临时文件并恢复原版本");
            } else {
                context.warning(format!("安装失败，回滚到原有版本：{error}"));
            }
            rollback_portable(&rollback, context).await;
            Err(error)
        }
    }
}

async fn install_portable_steps(
    request: &InstallRequest<'_>,
    mirror: &MirrorOption,
    version: &str,
    archive_path: &Path,
    tool_dir: &Path,
    state: &PortableRollback,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;

    context.progress(Some(0.8), Some("解压安装包"));
    context.log(format!("解压到 {}", state.staging.display()));
    let root = archive::extract(archive_path, &state.staging)?;
    context.check_canceled()?;

    // 先保留旧版本目录，只有安装完全成功后才删除。
    if state.version_dir.exists() {
        context.log(format!("备份旧版本目录 {}", state.version_dir.display()));
        std::fs::rename(&state.version_dir, &state.backup)?;
    }
    if path_utils::equals(
        &root.display().to_string(),
        &state.staging.display().to_string(),
    ) {
        std::fs::rename(&state.staging, &state.version_dir)?;
    } else {
        std::fs::rename(&root, &state.version_dir)?;
        if state.staging.exists() {
            let _ = std::fs::remove_dir_all(&state.staging);
        }
    }

    context.log(format!("切换入口 {}", state.current_path.display()));
    junction::create(&state.version_dir, &state.current_path)?;
    std::fs::write(&state.current_file, version)?;

    let bin_dir = if tool.managed_bin_relative.is_empty() {
        state.current_path.clone()
    } else {
        state.current_path.join(&tool.managed_bin_relative)
    };
    context.log(format!("配置用户 PATH：{}", bin_dir.display()));
    let tool_dir_text = tool_dir.display().to_string();
    env::remove_from_path(
        |entry| path_utils::is_inside(entry, &tool_dir_text),
        InstallScope::User,
    )
    .await?;
    env::add_to_path(&[bin_dir.display().to_string()], InstallScope::User).await?;

    let variables = install_variables(
        tool,
        &mirror.base_url,
        version,
        &state.current_path.display().to_string(),
        None,
    );
    let action = tool
        .install_for(request.scope)
        .ok_or_else(|| TaskError::failed("缺少安装动作配置"))?;
    for (key, template) in &action.env {
        let value = render_template(template, &variables).map_err(TaskError::failed)?;
        env::set_variable(key, &value, InstallScope::User).await?;
        context.success(format!("已设置 {key}={value}"));
    }

    apply_config_file(
        action.config_file.as_ref(),
        &state.version_dir.display().to_string(),
        &variables,
        context,
    );

    let executable = bin_dir.join(&tool.executable);
    verify(tool, &executable, &bin_dir, context, &[]).await;
    context.success(format!(
        "{} {version} 已安装到 {}",
        tool.name,
        state.version_dir.display()
    ));
    Ok(())
}

/// 恢复旧版本目录、入口联接、版本记录、PATH 与环境变量。
async fn rollback_portable(state: &PortableRollback, context: &TaskContext) {
    if state.staging.exists() {
        let _ = std::fs::remove_dir_all(&state.staging);
    }

    let same_version_dir = state
        .previous_target
        .as_ref()
        .map(|path| {
            path_utils::equals(
                &path.display().to_string(),
                &state.version_dir.display().to_string(),
            )
        })
        .unwrap_or(false);
    // 同版本重装且尚未备份时，version_dir 仍是正在使用的旧目录，不能删除。
    if state.version_dir.exists() && (state.backup.exists() || !same_version_dir) {
        if let Err(error) = std::fs::remove_dir_all(&state.version_dir) {
            context.warning(format!(
                "回滚时无法删除新版本目录 {}：{error}",
                state.version_dir.display()
            ));
        }
    }
    if state.backup.exists() {
        if let Err(error) = std::fs::rename(&state.backup, &state.version_dir) {
            context.warning(format!(
                "回滚时无法恢复旧版本目录 {}：{error}",
                state.backup.display()
            ));
        }
    }

    let current_target = junction::read_target(&state.current_path).ok();
    let current_unchanged = match (&current_target, &state.previous_target) {
        (Some(current), Some(previous)) => path_utils::equals(
            &current.display().to_string(),
            &previous.display().to_string(),
        ),
        (None, None) => true,
        _ => false,
    };
    if !current_unchanged {
        let _ = junction::remove(&state.current_path);
        match &state.previous_target {
            Some(target) if target.exists() => {
                if let Err(error) = junction::create(target, &state.current_path) {
                    context.warning(format!("回滚时无法恢复入口联接：{error}"));
                }
            }
            Some(target) => {
                context.warning(format!("旧版本目录已不存在：{}", target.display()));
            }
            None => {}
        }
    }

    match &state.previous_version {
        Some(value) => {
            let _ = std::fs::write(&state.current_file, value);
        }
        None => {
            let _ = std::fs::remove_file(&state.current_file);
        }
    }

    if env::get_path(InstallScope::User) != state.previous_path {
        if let Err(error) = env::set_path(&state.previous_path, InstallScope::User).await {
            context.warning(format!("回滚 PATH 失败：{error}"));
        }
    }
    for (key, value) in &state.previous_env {
        if env::get_variable(key, InstallScope::User) == *value {
            continue;
        }
        match value {
            Some(value) => {
                if let Err(error) = env::set_variable(key, value, InstallScope::User).await {
                    context.warning(format!("回滚环境变量 {key} 失败：{error}"));
                }
            }
            None => {
                let _ = env::remove_variable(key, InstallScope::User).await;
            }
        }
    }
}

/// 安装前环境变量快照；非便携模式失败时用于恢复 PATH 与环境变量。
#[derive(Debug, Clone)]
struct EnvSnapshot {
    scope: InstallScope,
    path: String,
    variables: Vec<(String, Option<String>)>,
}

impl EnvSnapshot {
    fn capture(scope: InstallScope, keys: &[String]) -> Self {
        let mut unique: Vec<String> = Vec::new();
        for key in keys {
            if key.eq_ignore_ascii_case("Path") {
                continue;
            }
            if !unique.iter().any(|item| item.eq_ignore_ascii_case(key)) {
                unique.push(key.clone());
            }
        }
        let variables = unique
            .into_iter()
            .map(|key| {
                let value = env::get_variable(&key, scope);
                (key, value)
            })
            .collect();
        Self {
            scope,
            path: env::get_path(scope),
            variables,
        }
    }
}

async fn restore_env_snapshot(snapshot: &EnvSnapshot, context: &TaskContext) {
    let label = snapshot.scope.label();
    if env::get_path(snapshot.scope) != snapshot.path {
        match env::set_path(&snapshot.path, snapshot.scope).await {
            Ok(()) => context.log(format!("已恢复{label} PATH")),
            Err(error) => context.warning(format!("回滚{label} PATH 失败：{error}")),
        }
    }
    for (key, previous) in &snapshot.variables {
        if env::get_variable(key, snapshot.scope) == *previous {
            continue;
        }
        match previous {
            Some(value) => {
                if let Err(error) = env::set_variable(key, value, snapshot.scope).await {
                    context.warning(format!("回滚{label}环境变量 {key} 失败：{error}"));
                }
            }
            None => {
                if let Err(error) = env::remove_variable(key, snapshot.scope).await {
                    context.warning(format!("回滚{label}环境变量 {key} 失败：{error}"));
                }
            }
        }
    }
}

/// 记录若干目录在安装前是否存在，回滚时只清理本次新建的目录。
#[derive(Debug, Clone)]
struct DirectorySnapshot {
    entries: Vec<(PathBuf, bool)>,
}

impl DirectorySnapshot {
    fn capture(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut entries: Vec<(PathBuf, bool)> = Vec::new();
        for path in paths {
            let key = path.display().to_string();
            if entries
                .iter()
                .any(|(existing, _)| path_utils::equals(&existing.display().to_string(), &key))
            {
                continue;
            }
            let existed = path.exists();
            entries.push((path, existed));
        }
        Self { entries }
    }

    fn created_paths_deepest_first(&self) -> Vec<PathBuf> {
        let mut paths = self
            .entries
            .iter()
            .filter(|(_, existed)| !existed)
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        paths.sort_by_key(|path| Reverse(path.components().count()));
        paths
    }

    fn cleanup_created(&self, context: &TaskContext) {
        for path in self.created_paths_deepest_first() {
            if !path.exists() {
                continue;
            }
            match std::fs::remove_dir_all(&path) {
                Ok(()) => context.log(format!("已清理本次安装创建的目录 {}", path.display())),
                Err(error) => {
                    context.warning(format!("回滚时无法删除目录 {}：{error}", path.display()))
                }
            }
        }
    }
}

/// 安装器模式的回滚状态。
struct InstallerRollback {
    env: EnvSnapshot,
    previous_location: Option<String>,
    dir_backup: Option<DirectoryBackup>,
}

impl InstallerRollback {
    fn capture(
        tool: &ToolDefinition,
        scope: InstallScope,
        action: &InstallActionConfig,
        variables: &[(String, String)],
        context: &TaskContext,
    ) -> Self {
        let keys = action
            .env
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        let previous_location = ToolDetector::installed_location(tool);
        let dir_backup = if action.backup || action.backup_dir.is_some() {
            installer_backup_root(action, variables, previous_location.as_deref())
                .and_then(|root| DirectoryBackup::capture(&root, &tool.id, context))
        } else {
            None
        };
        Self {
            env: EnvSnapshot::capture(scope, &keys),
            previous_location,
            dir_backup,
        }
    }

    fn previously_installed(&self) -> bool {
        self.previous_location.is_some()
    }

    fn discard_backup(&self, context: &TaskContext) {
        if let Some(backup) = &self.dir_backup {
            backup.discard(context);
        }
    }
}

/// 安装器失败时恢复的安装目录备份。
struct DirectoryBackup {
    original: PathBuf,
    backup: PathBuf,
}

impl DirectoryBackup {
    fn capture(original: &Path, tool_id: &str, context: &TaskContext) -> Option<Self> {
        Self::capture_in(
            original,
            tool_id,
            &DataPaths::temp_dir().join("installer-backup"),
            context,
        )
    }

    fn capture_in(
        original: &Path,
        tool_id: &str,
        backup_directory: &Path,
        context: &TaskContext,
    ) -> Option<Self> {
        if !original.is_dir() {
            context.warning(format!(
                "待备份的安装目录不存在，跳过目录级备份：{}",
                original.display()
            ));
            return None;
        }
        let backup = backup_directory.join(format!("{tool_id}-{}", millis()));
        if backup.exists() {
            let _ = std::fs::remove_dir_all(&backup);
        }
        if let Err(error) = copy_directory_recursive(original, &backup) {
            context.warning(format!(
                "备份安装目录失败（{}）：{error}",
                original.display()
            ));
            let _ = std::fs::remove_dir_all(&backup);
            return None;
        }
        context.log(format!(
            "已备份安装目录 {} → {}",
            original.display(),
            backup.display()
        ));
        Some(Self {
            original: original.to_path_buf(),
            backup,
        })
    }

    fn restore(&self, context: &TaskContext) {
        if !self.backup.is_dir() {
            context.warning(format!(
                "安装目录备份已不存在，无法恢复：{}",
                self.backup.display()
            ));
            return;
        }
        if self.original.exists() {
            if let Err(error) = std::fs::remove_dir_all(&self.original) {
                context.warning(format!(
                    "恢复安装目录前无法清理 {}：{error}",
                    self.original.display()
                ));
                return;
            }
        }
        if let Some(parent) = self.original.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::rename(&self.backup, &self.original)
            .or_else(|_| copy_directory_recursive(&self.backup, &self.original))
        {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&self.backup);
                context.success(format!("已从备份恢复安装目录 {}", self.original.display()));
            }
            Err(error) => context.warning(format!(
                "恢复安装目录失败（备份位于 {}）：{error}",
                self.backup.display()
            )),
        }
    }

    fn discard(&self, context: &TaskContext) {
        if self.backup.exists() {
            match std::fs::remove_dir_all(&self.backup) {
                Ok(()) => context.log(format!("已删除安装目录备份 {}", self.backup.display())),
                Err(error) => context.warning(format!(
                    "无法删除安装目录备份 {}：{error}",
                    self.backup.display()
                )),
            }
        }
    }
}

fn copy_directory_recursive(source: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(target)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let destination = target.join(entry.file_name());
        if file_type.is_dir() {
            copy_directory_recursive(&entry.path(), &destination)?;
        } else if file_type.is_file() {
            std::fs::copy(entry.path(), &destination)?;
        }
    }
    Ok(())
}

/// 解析 installer 目录级备份的根目录：优先 `backupDir` 模板，否则按已检测到的
/// 可执行文件目录推断（`bin` / `cmd` / `sbin` 子目录回退到上一级）。
fn installer_backup_root(
    action: &InstallActionConfig,
    variables: &[(String, String)],
    previous_location: Option<&str>,
) -> Option<PathBuf> {
    if let Some(template) = action
        .backup_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let rendered = render_template(template, variables).ok()?;
        let expanded = path_utils::expand_environment(&rendered);
        let normalized = path_utils::normalize(&expanded);
        return (!normalized.is_empty()).then(|| PathBuf::from(normalized));
    }
    if !action.backup {
        return None;
    }
    let executable = PathBuf::from(previous_location?);
    let parent = executable.parent()?.to_path_buf();
    let lower = parent
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let root = if matches!(lower.as_str(), "bin" | "cmd" | "sbin") {
        parent.parent()?.to_path_buf()
    } else {
        parent
    };
    // 不备份磁盘根目录之类的危险路径。
    root.parent()?;
    Some(root)
}

/// 管理器模式的回滚状态。
struct ManagerRollback {
    env: EnvSnapshot,
    previous_location: Option<String>,
    dirs: DirectorySnapshot,
}

impl ManagerRollback {
    fn capture(
        tool: &ToolDefinition,
        scope: InstallScope,
        keys: &[String],
        dirs: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        Self {
            env: EnvSnapshot::capture(scope, keys),
            previous_location: ToolDetector::installed_location(tool),
            dirs: DirectorySnapshot::capture(dirs),
        }
    }

    fn previously_installed(&self) -> bool {
        self.previous_location.is_some()
    }
}

/// 安装步骤失败；`changed` 为 false 表示在产生副作用前中止（如取消 UAC），无需回滚。
struct StepFailure {
    error: TaskError,
    changed: bool,
}

impl StepFailure {
    fn changed(error: TaskError) -> Self {
        Self {
            error,
            changed: true,
        }
    }

    fn unchanged(error: TaskError) -> Self {
        Self {
            error,
            changed: false,
        }
    }
}

impl From<TaskError> for StepFailure {
    fn from(error: TaskError) -> Self {
        Self::changed(error)
    }
}

/// rustup 管理器安装涉及的目录。
#[derive(Debug, Clone)]
struct RustupPaths {
    base_dir: Option<PathBuf>,
    rustup_home: PathBuf,
    cargo_home: PathBuf,
    bin_dir: PathBuf,
}

impl RustupPaths {
    fn tracked_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(base) = &self.base_dir {
            dirs.push(base.clone());
        }
        dirs.extend([
            self.rustup_home.clone(),
            self.cargo_home.clone(),
            self.bin_dir.clone(),
        ]);
        dirs
    }
}

fn rollback_env_keys(action: &InstallActionConfig, extra: &[&str]) -> Vec<String> {
    let mut keys = action
        .env
        .iter()
        .map(|(key, _)| key.clone())
        .collect::<Vec<_>>();
    keys.extend(extra.iter().map(|key| (*key).to_string()));
    keys
}

fn user_rustup_paths(
    action: &InstallActionConfig,
    variables: &[(String, String)],
) -> Result<RustupPaths, TaskError> {
    let root = PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default());
    let rustup_home = root.join(".rustup");
    let cargo_home = root.join(".cargo");
    let bin_dir = match action.path.as_deref().filter(|item| !item.is_empty()) {
        Some(template) => {
            let rendered = render_template(template, variables).map_err(TaskError::failed)?;
            PathBuf::from(path_utils::expand_environment(&rendered))
        }
        None => cargo_home.join("bin"),
    };
    Ok(RustupPaths {
        base_dir: None,
        rustup_home,
        cargo_home,
        bin_dir,
    })
}

fn system_rustup_paths(
    action: &InstallActionConfig,
    variables: &[(String, String)],
) -> Result<RustupPaths, TaskError> {
    let base_dir = path_utils::expand_environment(
        &render_template(
            action
                .base_dir
                .as_deref()
                .unwrap_or(r"%ProgramData%\DTCHelper\rust"),
            variables,
        )
        .map_err(TaskError::failed)?,
    );
    let base = PathBuf::from(base_dir);
    let rustup_home = base.join("rustup");
    let cargo_home = base.join("cargo");
    let bin_dir = cargo_home.join("bin");
    Ok(RustupPaths {
        base_dir: Some(base),
        rustup_home,
        cargo_home,
        bin_dir,
    })
}

fn log_rollback_start(error: &TaskError, previous_location: Option<&str>, context: &TaskContext) {
    if error.canceled {
        context.warning("安装已取消，正在恢复安装前状态");
    } else {
        context.warning(format!("安装失败，正在回滚到安装前状态：{error}"));
    }
    if let Some(location) = previous_location {
        context.warning(format!(
            "安装前已检测到该工具（{location}），保留现有安装不执行卸载清理"
        ));
    }
}

async fn rollback_installer(
    request: &InstallRequest<'_>,
    state: &InstallerRollback,
    error: &TaskError,
    context: &TaskContext,
) {
    log_rollback_start(error, state.previous_location.as_deref(), context);
    if !state.previously_installed() {
        context.log(format!("尝试清理 {} 的残留安装", request.tool.name));
        if let Err(cleanup) = cleanup_partial_install(
            UninstallRequest {
                tool: request.tool,
                scope: request.scope,
                version: request.version.clone(),
                manager: request.manager,
            },
            context,
        )
        .await
        {
            context.warning(format!("清理安装残留失败：{cleanup}"));
        }
    }
    restore_env_snapshot(&state.env, context).await;
    if let Some(backup) = &state.dir_backup {
        backup.restore(context);
    }
}

async fn rollback_package_manager(
    request: &InstallRequest<'_>,
    kind: ManagerKind,
    state: &ManagerRollback,
    error: &TaskError,
    context: &TaskContext,
) {
    log_rollback_start(error, state.previous_location.as_deref(), context);
    if !state.previously_installed() {
        context.log(format!("尝试清理 {} 安装残留", kind.as_str()));
        if let Err(cleanup) = cleanup_partial_install(
            UninstallRequest {
                tool: request.tool,
                scope: request.scope,
                version: request.version.clone(),
                manager: request.manager,
            },
            context,
        )
        .await
        {
            context.warning(format!("清理 {} 安装残留失败：{cleanup}", kind.as_str()));
        }
        state.dirs.cleanup_created(context);
    }
    restore_env_snapshot(&state.env, context).await;
}

async fn rollback_rustup_user(
    state: &ManagerRollback,
    paths: &RustupPaths,
    error: &TaskError,
    context: &TaskContext,
) {
    log_rollback_start(error, state.previous_location.as_deref(), context);
    if !state.previously_installed() {
        let rustup_exe = paths.bin_dir.join("rustup.exe");
        if rustup_exe.is_file() {
            context.log(format!(
                "清理未完成的 Rust 安装：{} self uninstall",
                rustup_exe.display()
            ));
            let mut request = ProcessRequest::new(rustup_exe.display().to_string())
                .args(["self", "uninstall", "-y"])
                .timeout(Duration::from_secs(300));
            request.extra_env = vec![
                (
                    "RUSTUP_HOME".to_string(),
                    paths.rustup_home.display().to_string(),
                ),
                (
                    "CARGO_HOME".to_string(),
                    paths.cargo_home.display().to_string(),
                ),
            ];
            let output = process::run(request).await;
            if !output.ok() {
                let detail = output.combined();
                let suffix = if detail.is_empty() {
                    String::new()
                } else {
                    format!("：{detail}")
                };
                context.warning(format!(
                    "rustup 清理失败，退出码 {}{suffix}",
                    output.exit_code
                ));
            }
        }
        state.dirs.cleanup_created(context);
    }
    restore_env_snapshot(&state.env, context).await;
}

fn rustup_system_rollback_script(state: &ManagerRollback, paths: &RustupPaths) -> String {
    let mut lines = vec!["$ErrorActionPreference = 'Continue'".to_string()];
    if !state.previously_installed() {
        let rustup_exe = paths.bin_dir.join("rustup.exe");
        lines.push(format!(
            "$env:RUSTUP_HOME = {}",
            process::ps_quote(&paths.rustup_home.display().to_string())
        ));
        lines.push(format!(
            "$env:CARGO_HOME = {}",
            process::ps_quote(&paths.cargo_home.display().to_string())
        ));
        let exe = process::ps_quote(&rustup_exe.display().to_string());
        lines.push(format!(
            "if (Test-Path -LiteralPath {exe}) {{ try {{ & {exe} self uninstall -y | Out-Null }} catch {{ }} }}"
        ));
        for path in state.dirs.created_paths_deepest_first() {
            let quoted = process::ps_quote(&path.display().to_string());
            lines.push(format!(
                "if (Test-Path -LiteralPath {quoted}) {{ Remove-Item -LiteralPath {quoted} -Recurse -Force -ErrorAction SilentlyContinue }}"
            ));
        }
    }
    lines.push(format!(
        "[Environment]::SetEnvironmentVariable('Path', {}, 'Machine')",
        process::ps_quote(&state.env.path)
    ));
    for (key, previous) in &state.env.variables {
        let value = match previous {
            Some(value) => process::ps_quote(value),
            None => "$null".to_string(),
        };
        lines.push(format!(
            "[Environment]::SetEnvironmentVariable({}, {}, 'Machine')",
            process::ps_quote(key),
            value
        ));
    }
    lines.join("\n")
}

async fn rollback_rustup_system(
    state: &ManagerRollback,
    paths: &RustupPaths,
    error: &TaskError,
    context: &TaskContext,
) {
    log_rollback_start(error, state.previous_location.as_deref(), context);
    let script = rustup_system_rollback_script(state, paths);
    context.log("正在请求管理员权限恢复系统环境变量并清理残留");
    match elevation::run_powershell(&script, Duration::from_secs(600)).await {
        Ok(0) => context.log("已恢复安装前的系统环境并清理残留"),
        Ok(code) => context.warning(format!(
            "回滚系统级更改失败，退出码 {code}，请手动检查 PATH、RUSTUP_HOME、CARGO_HOME"
        )),
        Err(error) => context.warning(format!(
            "回滚系统级更改失败：{error}，请手动检查 PATH、RUSTUP_HOME、CARGO_HOME"
        )),
    }
}

async fn run_installer(
    request: &InstallRequest<'_>,
    mirror: &MirrorOption,
    version: &str,
    installer: &Path,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let scope = request.scope;
    let action = tool
        .install_for(scope)
        .ok_or_else(|| TaskError::failed("缺少安装动作配置"))?;

    let variables = install_variables(
        tool,
        &mirror.base_url,
        version,
        "",
        Some(&installer.display().to_string()),
    );
    let args: Vec<String> = action
        .args
        .iter()
        .map(|argument| render_template(argument, &variables))
        .collect::<Result<_, _>>()
        .map_err(TaskError::failed)?;

    let executable_template = action
        .executable
        .clone()
        .unwrap_or_else(|| "installer".to_string());
    let mut executable =
        render_template(&executable_template, &variables).map_err(TaskError::failed)?;
    if executable == "installer" {
        executable = installer.display().to_string();
    } else if executable.eq_ignore_ascii_case("msiexec") {
        executable = "msiexec.exe".to_string();
    }

    let mut extra_env: Vec<(String, String)> = Vec::new();
    for (key, template) in &action.env {
        let value = render_template(template, &variables).map_err(TaskError::failed)?;
        extra_env.push((key.clone(), value));
    }

    let rollback = InstallerRollback::capture(tool, scope, action, &variables, context);
    let outcome = run_installer_steps(scope, &executable, &args, &extra_env, context).await;
    match outcome {
        Ok(()) => {
            rollback.discard_backup(context);
            verify_after_installer(tool, context).await;
            Ok(())
        }
        Err(failure) => {
            if failure.changed {
                rollback_installer(request, &rollback, &failure.error, context).await;
            } else {
                rollback.discard_backup(context);
            }
            Err(failure.error)
        }
    }
}

async fn run_installer_steps(
    scope: InstallScope,
    executable: &str,
    args: &[String],
    extra_env: &[(String, String)],
    context: &TaskContext,
) -> Result<(), StepFailure> {
    context.progress(
        Some(0.85),
        Some(if scope == InstallScope::System {
            "等待管理员授权"
        } else {
            "运行安装程序"
        }),
    );

    if scope == InstallScope::User {
        let mut request = ProcessRequest::new(executable.to_string())
            .args(args.to_vec())
            .timeout(Duration::from_secs(1800));
        request.extra_env = extra_env.to_vec();
        let output = process::run(request).await;
        let spawned = !(output.exit_code == -1 && output.stderr.contains("启动进程失败"));
        match handle_installer_exit(&output, context) {
            Ok(()) => context.success("安装程序执行完成"),
            Err(error) => {
                return Err(if spawned {
                    StepFailure::changed(error)
                } else {
                    StepFailure::unchanged(error)
                });
            }
        }
    } else {
        context.log("将请求管理员权限，请在弹出的 UAC 窗口确认");
        let code = elevation::run(executable, &join_args(args), Duration::from_secs(1800))
            .await
            .map_err(|error| StepFailure::unchanged(TaskError::from(error)))?;
        if code == 3010 || code == 1641 {
            context.warning("安装完成，需要重启系统生效");
        } else if code != 0 {
            return Err(StepFailure::changed(TaskError::failed(format!(
                "{} 安装失败，安装程序退出码 {code}",
                InstallScope::System.label()
            ))));
        }
        context.success(format!("{} 安装程序执行完成", InstallScope::System.label()));
    }
    Ok(())
}

fn handle_installer_exit(
    output: &process::ProcessOutput,
    context: &TaskContext,
) -> Result<(), TaskError> {
    if output.exit_code == 3010 || output.exit_code == 1641 {
        context.warning("安装完成，需要重启系统生效");
        return Ok(());
    }
    if !output.ok() {
        let detail = output.combined();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!("：{detail}")
        };
        return Err(TaskError::failed(format!(
            "安装程序退出码 {}{suffix}",
            output.exit_code
        )));
    }
    Ok(())
}

fn manager_kind_of(action: &InstallActionConfig) -> Result<ManagerKind, TaskError> {
    action.manager_kind().ok_or_else(|| {
        TaskError::failed(format!(
            "不支持的安装管理器：{}（可选 {}）",
            action.manager.as_deref().unwrap_or("未指定"),
            MANAGER_NAMES.join("/")
        ))
    })
}

/// 按安装对话框中选择的包管理器适配动作；未选择时沿用 YAML 默认管理器。
fn adapt_install_action(
    base: &InstallActionConfig,
    target: Option<ManagerKind>,
) -> Result<InstallActionConfig, TaskError> {
    if base.mode != InstallMode::Manager {
        return Ok(base.clone());
    }
    let base_kind = manager_kind_of(base)?;
    let kind = target.unwrap_or(base_kind);
    package_manager::adapt_action(base, kind).ok_or_else(|| {
        TaskError::failed(format!(
            "不支持把安装管理器 {} 切换为 {}",
            base_kind.as_str(),
            kind.as_str()
        ))
    })
}

async fn install_with_manager(
    request: &InstallRequest<'_>,
    mirror: &MirrorOption,
    version: &str,
    kind: ManagerKind,
    installer: Option<&Path>,
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let base_action = tool
        .install_for(request.scope)
        .ok_or_else(|| TaskError::failed("缺少安装动作配置"))?;
    let action_owned = adapt_install_action(base_action, Some(kind))?;
    let action = &action_owned;

    let variables = install_variables(
        tool,
        &mirror.base_url,
        version,
        "",
        installer.map(|path| path.display().to_string()).as_deref(),
    );
    let args: Vec<String> = action
        .args
        .iter()
        .map(|argument| render_template(argument, &variables))
        .collect::<Result<_, _>>()
        .map_err(TaskError::failed)?;
    let mut extra_env: Vec<(String, String)> = Vec::new();
    for (key, template) in &action.env {
        let value = render_template(template, &variables).map_err(TaskError::failed)?;
        extra_env.push((key.clone(), value));
    }

    if kind.is_package_manager() {
        return install_with_package_manager(
            request,
            mirror,
            version,
            kind,
            &action.args,
            &args,
            &extra_env,
            context,
        )
        .await;
    }

    let rustup_installer = installer.ok_or_else(|| TaskError::failed("缺少 rustup 安装程序"))?;

    let paths = if request.scope == InstallScope::User {
        user_rustup_paths(action, &variables)?
    } else {
        system_rustup_paths(action, &variables)?
    };
    let keys = rollback_env_keys(action, &["RUSTUP_HOME", "CARGO_HOME"]);
    let rollback = ManagerRollback::capture(tool, request.scope, &keys, paths.tracked_dirs());

    let outcome = if request.scope == InstallScope::User {
        install_rustup_user(
            tool,
            rustup_installer,
            action,
            &paths,
            &args,
            &extra_env,
            context,
        )
        .await
    } else {
        install_rustup_system(tool, rustup_installer, &paths, &args, &extra_env, context).await
    };
    match outcome {
        Ok(()) => {
            context.success(format!("{} {version} 安装完成", tool.name));
            Ok(())
        }
        Err(failure) => {
            if failure.changed {
                if request.scope == InstallScope::User {
                    rollback_rustup_user(&rollback, &paths, &failure.error, context).await;
                } else {
                    rollback_rustup_system(&rollback, &paths, &failure.error, context).await;
                }
            }
            Err(failure.error)
        }
    }
}

async fn install_rustup_user(
    tool: &ToolDefinition,
    rustup_installer: &Path,
    action: &InstallActionConfig,
    paths: &RustupPaths,
    args: &[String],
    extra_env: &[(String, String)],
    context: &TaskContext,
) -> Result<(), StepFailure> {
    context.progress(Some(0.85), Some(&format!("下载 {} 工具链", tool.name)));
    let mut process_request = ProcessRequest::new(rustup_installer.display().to_string())
        .args(args.to_vec())
        .timeout(Duration::from_secs(2400));
    process_request.extra_env = extra_env.to_vec();
    let output = process::run(process_request).await;
    if !output.ok() {
        let spawned = !(output.exit_code == -1 && output.stderr.contains("启动进程失败"));
        let detail = output.combined();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!("：{detail}")
        };
        let error = TaskError::failed(format!(
            "rustup 安装失败，退出码 {}{suffix}",
            output.exit_code
        ));
        return Err(if spawned {
            StepFailure::changed(error)
        } else {
            StepFailure::unchanged(error)
        });
    }

    if action.path.as_deref().is_some_and(|item| !item.is_empty()) {
        let bin_dir = paths.bin_dir.display().to_string();
        context.log(format!("配置用户 PATH：{bin_dir}"));
        env::add_to_path(std::slice::from_ref(&bin_dir), InstallScope::User)
            .await
            .map_err(TaskError::from)?;
        let executable = paths.bin_dir.join(&tool.executable);
        verify(tool, &executable, &paths.bin_dir, context, extra_env).await;
    }
    Ok(())
}

async fn install_rustup_system(
    tool: &ToolDefinition,
    rustup_installer: &Path,
    paths: &RustupPaths,
    args: &[String],
    extra_env: &[(String, String)],
    context: &TaskContext,
) -> Result<(), StepFailure> {
    let argument_list = args
        .iter()
        .map(|argument| process::ps_quote(argument))
        .collect::<Vec<_>>()
        .join(",");
    let server = find_env(extra_env, "RUSTUP_DIST_SERVER").unwrap_or_default();
    let update_root = find_env(extra_env, "RUSTUP_UPDATE_ROOT").unwrap_or_default();
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n\
         $env:RUSTUP_HOME = {rustup_home}\n\
         $env:CARGO_HOME = {cargo_home}\n\
         $env:RUSTUP_DIST_SERVER = {server}\n\
         $env:RUSTUP_UPDATE_ROOT = {update_root}\n\
         New-Item -ItemType Directory -Force -Path $env:RUSTUP_HOME, $env:CARGO_HOME | Out-Null\n\
         $p = Start-Process -FilePath {installer} -ArgumentList @({arguments}) -Wait -PassThru -NoNewWindow\n\
         if ($p.ExitCode -ne 0) {{ exit $p.ExitCode }}\n\
         [Environment]::SetEnvironmentVariable('RUSTUP_HOME', $env:RUSTUP_HOME, 'Machine')\n\
         [Environment]::SetEnvironmentVariable('CARGO_HOME', $env:CARGO_HOME, 'Machine')\n\
         $binDir = {bin_dir}\n\
         $entries = @([Environment]::GetEnvironmentVariable('Path', 'Machine') -split ';' | Where-Object {{ $_ -and $_.Trim() -ne '' -and $_.Trim().ToLower() -ne $binDir.ToLower() }})\n\
         $newPath = (@($binDir) + $entries) -join ';'\n\
         [Environment]::SetEnvironmentVariable('Path', $newPath, 'Machine')\n",
        rustup_home = process::ps_quote(&paths.rustup_home.display().to_string()),
        cargo_home = process::ps_quote(&paths.cargo_home.display().to_string()),
        server = process::ps_quote(&server),
        update_root = process::ps_quote(&update_root),
        installer = process::ps_quote(&rustup_installer.display().to_string()),
        arguments = argument_list,
        bin_dir = process::ps_quote(&paths.bin_dir.display().to_string()),
    );

    context.progress(
        Some(0.85),
        Some(&format!("下载 {} 工具链（需要管理员权限）", tool.name)),
    );
    let code = elevation::run_powershell(&script, Duration::from_secs(2700))
        .await
        .map_err(|error| StepFailure::unchanged(TaskError::from(error)))?;
    if code != 0 {
        return Err(StepFailure::changed(TaskError::failed(format!(
            "{} {} 安装失败，退出码 {code}",
            InstallScope::System.label(),
            tool.name
        ))));
    }

    let mut verify_env = vec![
        (
            "RUSTUP_HOME".to_string(),
            paths.rustup_home.display().to_string(),
        ),
        (
            "CARGO_HOME".to_string(),
            paths.cargo_home.display().to_string(),
        ),
    ];
    verify_env.extend(extra_env.to_vec());
    let executable = paths.bin_dir.join(&tool.executable);
    verify(tool, &executable, &paths.bin_dir, context, &verify_env).await;
    Ok(())
}

fn find_env(env: &[(String, String)], key: &str) -> Option<String> {
    env.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
}

#[allow(clippy::too_many_arguments)]
async fn install_with_package_manager(
    request: &InstallRequest<'_>,
    mirror: &MirrorOption,
    version: &str,
    kind: ManagerKind,
    raw_args: &[String],
    args: &[String],
    extra_env: &[(String, String)],
    context: &TaskContext,
) -> Result<(), TaskError> {
    let tool = request.tool;
    let Some(manager) = package_manager::find_command(kind) else {
        return Err(TaskError::new(
            ErrorKind::NotFound,
            package_manager::missing_hint(kind),
        ));
    };
    context.log(format!("使用 {}：{manager}", kind.as_str()));
    let action = tool
        .install_for(request.scope)
        .ok_or_else(|| TaskError::failed("缺少安装动作配置"))?;
    let variables = install_variables(tool, &mirror.base_url, version, "", None);
    let bin_dir = match action.path.as_deref().filter(|item| !item.is_empty()) {
        Some(template) => {
            let rendered = render_template(template, &variables).map_err(TaskError::failed)?;
            Some(PathBuf::from(path_utils::expand_environment(&rendered)))
        }
        None => None,
    };
    let keys = rollback_env_keys(action, &[]);
    let rollback = ManagerRollback::capture(tool, request.scope, &keys, bin_dir.iter().cloned());

    let outcome = run_package_manager(
        tool,
        kind,
        &manager,
        version,
        raw_args,
        args,
        extra_env,
        bin_dir.as_deref(),
        context,
    )
    .await;
    match outcome {
        Ok(()) => Ok(()),
        Err(failure) => {
            if failure.changed {
                rollback_package_manager(request, kind, &rollback, &failure.error, context).await;
            }
            Err(failure.error)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_package_manager(
    tool: &ToolDefinition,
    kind: ManagerKind,
    manager: &str,
    version: &str,
    raw_args: &[String],
    args: &[String],
    extra_env: &[(String, String)],
    bin_dir: Option<&Path>,
    context: &TaskContext,
) -> Result<(), StepFailure> {
    context.progress(
        Some(0.85),
        Some(&format!("{} 安装 {}", kind.as_str(), tool.name)),
    );
    context.log(format!("执行：{manager} {}", raw_args.join(" ")));
    let lower = manager.to_lowercase();
    let mut process_request = ProcessRequest::new(manager.to_string())
        .args(args.to_vec())
        .timeout(Duration::from_secs(1200));
    process_request.extra_env = extra_env.to_vec();
    process_request.run_in_shell = lower.ends_with(".cmd") || lower.ends_with(".bat");
    let output = process::run(process_request).await;
    if !output.ok() {
        let spawned = !(output.exit_code == -1 && output.stderr.contains("启动进程失败"));
        let detail = output.combined();
        let suffix = if detail.is_empty() {
            String::new()
        } else {
            format!("：{detail}")
        };
        let error = TaskError::failed(format!(
            "{} 安装失败，退出码 {}{suffix}",
            kind.as_str(),
            output.exit_code
        ));
        return Err(if spawned {
            StepFailure::changed(error)
        } else {
            StepFailure::unchanged(error)
        });
    }

    if let Some(bin_dir) = bin_dir {
        let bin_text = bin_dir.display().to_string();
        context.log(format!("配置用户 PATH：{bin_text}"));
        env::add_to_path(std::slice::from_ref(&bin_text), InstallScope::User)
            .await
            .map_err(TaskError::from)?;
        let executable = bin_dir.join(&tool.executable);
        verify(tool, &executable, bin_dir, context, extra_env).await;
    }
    context.success(format!("{} {version} 安装完成", tool.name));
    Ok(())
}

async fn verify(
    tool: &ToolDefinition,
    executable: &Path,
    bin_dir: &Path,
    context: &TaskContext,
    extra_env: &[(String, String)],
) {
    let resolved = resolve_executable(executable);
    let Some(resolved) = resolved else {
        context.warning(format!(
            "未找到安装后的可执行文件：{}",
            executable.display()
        ));
        return;
    };

    let mut environment = env::build_environment(&[bin_dir.display().to_string()]);
    for (key, value) in extra_env {
        environment.retain(|(name, _)| name != key);
        environment.push((key.clone(), value.clone()));
    }
    let lower = resolved.to_lowercase();
    let mut request = ProcessRequest::new(resolved)
        .args(tool.version_args.clone())
        .timeout(Duration::from_secs(20));
    request.extra_env = environment;
    request.run_in_shell = lower.ends_with(".cmd") || lower.ends_with(".bat");

    let output = process::run(request).await;
    if output.ok() || !output.combined().is_empty() {
        let first_line = output
            .combined()
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        context.success(format!("验证：{first_line}"));
    } else {
        context.warning(format!(
            "安装完成，但版本验证失败（退出码 {}）",
            output.exit_code
        ));
    }
}

fn resolve_executable(executable: &Path) -> Option<String> {
    let text = executable.display().to_string();
    if text.contains('*') {
        return expand_file_pattern(&text).into_iter().next();
    }
    if executable.is_file() {
        Some(text)
    } else {
        None
    }
}

async fn verify_after_installer(tool: &ToolDefinition, context: &TaskContext) {
    context.log("等待安装结果生效…");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let info = ToolDetector::detect(tool).await;
    if info.is_installed() {
        match info.version.as_deref() {
            Some(version) => context.success(format!(
                "验证：{version}（{}）",
                info.executable_path.unwrap_or_default()
            )),
            None => context.success(format!(
                "验证：已安装（{}）",
                info.executable_path.unwrap_or_default()
            )),
        }
    } else {
        context.warning(format!(
            "安装程序已结束，但未检测到 {}，请点击刷新检测确认",
            tool.name
        ));
    }
}

fn prune_versions(tool_dir: &Path, keep: &Path, context: &TaskContext) {
    let Ok(entries) = std::fs::read_dir(tool_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = path
            .file_name()
            .map(|item| item.to_string_lossy().to_string())
            .unwrap_or_default();
        if name == "current" || name.starts_with('.') {
            continue;
        }
        if path_utils::equals(&path.display().to_string(), &keep.display().to_string()) {
            continue;
        }
        match std::fs::remove_dir_all(&path) {
            Ok(()) => context.log(format!("已删除旧版本目录 {}", path.display())),
            Err(_) => context.warning(format!("无法删除旧版本目录 {}", path.display())),
        }
    }
}

fn apply_config_file(
    spec: Option<&ConfigFileSpec>,
    directory: &str,
    variables: &[(String, String)],
    context: &TaskContext,
) {
    let Some(spec) = spec else {
        return;
    };
    let (Ok(from), Ok(to)) = (
        render_template(&spec.from, variables),
        render_template(&spec.to, variables),
    ) else {
        return;
    };
    let target = Path::new(directory).join(&to);
    if target.exists() {
        return;
    }
    let source = Path::new(directory).join(&from);
    if source.exists() && std::fs::copy(&source, &target).is_ok() {
        context.log(format!("已根据 {from} 生成 {to}"));
    }
}

fn install_variables(
    tool: &ToolDefinition,
    mirror_base_url: &str,
    version: &str,
    install_dir: &str,
    installer: Option<&str>,
) -> Vec<(String, String)> {
    let mut variables = tool.builtin_variables();
    variables.push(("mirror".to_string(), path_utils::trim_url(mirror_base_url)));
    variables.push(("installDir".to_string(), install_dir.to_string()));
    variables.extend(version_variables(tool, version));
    if let Some(installer) = installer {
        variables.push(("installer".to_string(), installer.to_string()));
    }
    variables
}

fn version_dir_name(version: &str) -> String {
    let sanitized: String = version
        .trim()
        .chars()
        .map(|character| {
            if matches!(
                character,
                '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            ) {
                '_'
            } else {
                character
            }
        })
        .collect();
    if sanitized.is_empty() {
        "unknown".to_string()
    } else {
        sanitized
    }
}

fn millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_millis())
        .unwrap_or_default()
}

fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|argument| {
            if argument.is_empty() || argument.contains(' ') || argument.contains('\t') {
                format!("\"{}\"", argument.replace('"', "\\\""))
            } else {
                argument.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 字节数转可读文本。
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::TaskQueue;
    use std::fs;

    fn test_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_micros())
            .unwrap_or_default();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("test-tmp")
            .join(format!("install-{name}-{stamp}"));
        fs::create_dir_all(&directory).expect("创建测试目录失败");
        directory
    }

    #[tokio::test]
    async fn rollback_restores_backup_and_removes_staging() {
        let base = test_dir("rollback");
        let tool_dir = base.join("demo");
        let staging = tool_dir.join(".staging_1");
        let backup = tool_dir.join(".backup_1");
        let version_dir = tool_dir.join("2.0.0");
        fs::create_dir_all(&staging).expect("创建 staging 失败");
        fs::write(staging.join("partial.txt"), "partial").expect("写入 staging 失败");
        fs::create_dir_all(&backup).expect("创建 backup 失败");
        fs::write(backup.join("old.txt"), "old").expect("写入 backup 失败");
        fs::create_dir_all(&version_dir).expect("创建版本目录失败");
        fs::write(version_dir.join("new.txt"), "new").expect("写入新版本失败");
        let current_file = tool_dir.join("current.txt");
        fs::write(&current_file, "2.0.0").expect("写入版本记录失败");

        let state = PortableRollback {
            staging: staging.clone(),
            backup: backup.clone(),
            version_dir: version_dir.clone(),
            current_path: tool_dir.join("current"),
            current_file: current_file.clone(),
            previous_target: None,
            previous_version: Some("1.0.0".to_string()),
            previous_path: env::get_path(InstallScope::User),
            previous_env: Vec::new(),
        };

        TaskQueue::new(None)
            .run("rollback", "rollback", |context| async move {
                rollback_portable(&state, &context).await;
                Ok::<(), TaskError>(())
            })
            .await;

        assert!(!staging.exists(), "staging 应被清理");
        assert!(!backup.exists(), "备份应被恢复");
        assert!(version_dir.join("old.txt").is_file(), "旧版本内容应恢复");
        assert!(!version_dir.join("new.txt").exists(), "新版本内容应删除");
        assert_eq!(
            fs::read_to_string(&current_file).unwrap_or_default(),
            "1.0.0"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn cached_file_matches_expected_hash() {
        let base = test_dir("cache");
        let file = base.join("demo.bin");
        fs::write(&file, b"abc").expect("写入测试文件失败");

        assert!(
            cached_file_matches(
                &file,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            )
            .await
            .unwrap_or(false)
        );
        assert!(
            !cached_file_matches(&file, &"0".repeat(64))
                .await
                .unwrap_or(true)
        );

        let _ = fs::remove_dir_all(&base);
    }

    fn demo_mirror(id: &str) -> MirrorOption {
        MirrorOption {
            id: id.to_string(),
            name: id.to_string(),
            base_url: format!("https://{id}.example/dist"),
            note: None,
            artifacts: Vec::new(),
        }
    }

    #[test]
    fn orders_fallback_mirrors_by_user_preference() {
        let mirrors = vec![
            demo_mirror("official"),
            demo_mirror("tuna"),
            demo_mirror("npmmirror"),
        ];
        let selected = vec![demo_mirror("official")];

        let ordered = ordered_mirrors(
            &mirrors,
            &["npmmirror".to_string(), "tuna".to_string()],
            &selected,
            &BTreeMap::new(),
        );
        assert_eq!(
            ordered
                .iter()
                .map(|mirror| mirror.id.as_str())
                .collect::<Vec<_>>(),
            vec!["npmmirror", "tuna"]
        );

        // 未配置顺序时保持 YAML 顺序；已选镜像不会重复出现。
        let ordered = ordered_mirrors(&mirrors, &[], &selected, &BTreeMap::new());
        assert_eq!(
            ordered
                .iter()
                .map(|mirror| mirror.id.as_str())
                .collect::<Vec<_>>(),
            vec!["tuna", "npmmirror"]
        );
    }

    #[test]
    fn reorders_fallback_mirrors_by_failure_rate() {
        let mirrors = vec![
            demo_mirror("official"),
            demo_mirror("tuna"),
            demo_mirror("npmmirror"),
        ];
        let selected = vec![demo_mirror("official")];
        let mut stats = BTreeMap::new();
        let npmmirror = demo_mirror("npmmirror");
        let tuna = demo_mirror("tuna");
        stats.insert(
            mirror_stats::stat_key("npmmirror", &npmmirror.base_url),
            MirrorStat {
                id: npmmirror.id.clone(),
                name: npmmirror.name.clone(),
                base_url: npmmirror.base_url.clone(),
                successes: 0,
                failures: 3,
                last_updated: 0,
            },
        );
        stats.insert(
            mirror_stats::stat_key("tuna", &tuna.base_url),
            MirrorStat {
                id: tuna.id.clone(),
                name: tuna.name.clone(),
                base_url: tuna.base_url.clone(),
                successes: 3,
                failures: 0,
                last_updated: 0,
            },
        );

        // 用户配置顺序为 npmmirror 优先，但失败率自动把更稳定的 tuna 提前。
        let ordered = ordered_mirrors(
            &mirrors,
            &["npmmirror".to_string(), "tuna".to_string()],
            &selected,
            &stats,
        );
        assert_eq!(
            ordered
                .iter()
                .map(|mirror| mirror.id.as_str())
                .collect::<Vec<_>>(),
            vec!["tuna", "npmmirror"]
        );

        // 未被选中的官方源仍保持首位为当前选择，且重复项被过滤。
        let candidates = mirror_candidates(
            &ToolDefinition {
                id: "demo".to_string(),
                name: "Demo".to_string(),
                description: String::new(),
                category: crate::models::Category::Runtime,
                icon_asset: String::new(),
                executable: String::new(),
                version_args: Vec::new(),
                version_regex: None,
                detect_version: false,
                known_paths: Vec::new(),
                managed_bin_relative: String::new(),
                homepage: String::new(),
                mirrors: mirrors.clone(),
                default_mirror_id: None,
                version: Default::default(),
                artifacts: Vec::new(),
                install: Vec::new(),
                uninstall: None,
                package_sources: Vec::new(),
                extensions: Vec::new(),
                addons: Vec::new(),
                extension_args: Vec::new(),
                locale_file: None,
                install_warnings: Vec::new(),
                shortcut: None,
                supports_version_input: false,
                variables: Vec::new(),
                requires: Vec::new(),
                order: 0,
                source_path: None,
            },
            "official",
            None,
            &[],
            &stats,
        );
        assert_eq!(
            candidates
                .iter()
                .map(|mirror| mirror.id.as_str())
                .collect::<Vec<_>>(),
            vec!["official", "tuna", "npmmirror"]
        );
    }

    #[test]
    fn env_snapshot_deduplicates_keys_and_skips_path() {
        let snapshot = EnvSnapshot::capture(
            InstallScope::User,
            &[
                "DTC_HELPER_TEST_KEY".to_string(),
                "dtc_helper_test_key".to_string(),
                "Path".to_string(),
            ],
        );
        assert_eq!(snapshot.variables.len(), 1);
        assert_eq!(snapshot.variables[0].0, "DTC_HELPER_TEST_KEY");
        assert_eq!(snapshot.path, env::get_path(InstallScope::User));
    }

    #[tokio::test]
    async fn directory_snapshot_removes_only_new_directories() {
        let base = test_dir("dir-snapshot");
        let existing = base.join("existing");
        let created_root = base.join("created");
        let created_child = created_root.join("child");
        fs::create_dir_all(&existing).expect("创建已有目录失败");
        fs::write(existing.join("keep.txt"), "keep").expect("写入标记失败");

        let snapshot = DirectorySnapshot::capture([
            existing.clone(),
            created_root.clone(),
            created_child.clone(),
        ]);
        assert_eq!(
            snapshot.created_paths_deepest_first(),
            vec![created_child.clone(), created_root.clone()]
        );

        fs::create_dir_all(&created_child).expect("创建新目录失败");
        fs::write(created_child.join("partial.txt"), "partial").expect("写入新目录文件失败");

        TaskQueue::new(None)
            .run("dir-rollback", "dir-rollback", |context| async move {
                snapshot.cleanup_created(&context);
                Ok::<(), TaskError>(())
            })
            .await;

        assert!(existing.join("keep.txt").is_file(), "已有目录应保留");
        assert!(!created_root.exists(), "本次新建目录应被清理");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn rustup_system_rollback_script_restores_environment_and_cleans_new_dirs() {
        let base = test_dir("rustup-script");
        let base_dir = base.join("rust");
        let rustup_home = base_dir.join("rustup");
        let cargo_home = base_dir.join("cargo");
        let bin_dir = cargo_home.join("bin");
        fs::create_dir_all(&cargo_home).expect("创建已有 cargo 目录失败");

        let dirs = DirectorySnapshot::capture([
            base_dir.clone(),
            rustup_home.clone(),
            cargo_home.clone(),
            bin_dir.clone(),
        ]);
        let state = ManagerRollback {
            env: EnvSnapshot {
                scope: InstallScope::System,
                path: r"C:\Windows\system32;C:\Old".to_string(),
                variables: vec![
                    ("RUSTUP_HOME".to_string(), None),
                    ("CARGO_HOME".to_string(), Some(r"C:\OldCargo".to_string())),
                ],
            },
            previous_location: None,
            dirs,
        };
        let paths = RustupPaths {
            base_dir: Some(base_dir.clone()),
            rustup_home: rustup_home.clone(),
            cargo_home: cargo_home.clone(),
            bin_dir: bin_dir.clone(),
        };

        let script = rustup_system_rollback_script(&state, &paths);
        assert!(script.contains("self uninstall -y"), "{script}");
        assert!(
            script.contains(&format!(
                "Remove-Item -LiteralPath '{}'",
                rustup_home.display()
            )),
            "{script}"
        );
        assert!(
            script.contains(&format!("Remove-Item -LiteralPath '{}'", bin_dir.display())),
            "{script}"
        );
        assert!(
            script.contains(
                "SetEnvironmentVariable('Path', 'C:\\Windows\\system32;C:\\Old', 'Machine')"
            ),
            "{script}"
        );
        assert!(
            script.contains("SetEnvironmentVariable('RUSTUP_HOME', $null, 'Machine')"),
            "{script}"
        );
        assert!(
            script.contains("SetEnvironmentVariable('CARGO_HOME', 'C:\\OldCargo', 'Machine')"),
            "{script}"
        );
        // 安装前已存在的目录不能被脚本删除。
        assert!(
            !script.contains(&format!(
                "Remove-Item -LiteralPath '{}'",
                base_dir.display()
            )),
            "{script}"
        );
        assert!(
            !script.contains(&format!(
                "Remove-Item -LiteralPath '{}'",
                cargo_home.display()
            )),
            "{script}"
        );

        let installed = ManagerRollback {
            env: EnvSnapshot {
                scope: InstallScope::System,
                path: r"C:\Windows\system32".to_string(),
                variables: Vec::new(),
            },
            previous_location: Some(r"C:\Program Files\Rust\bin\rustc.exe".to_string()),
            dirs: DirectorySnapshot::capture([base_dir.clone()]),
        };
        let installed_script = rustup_system_rollback_script(&installed, &paths);
        assert!(
            !installed_script.contains("self uninstall"),
            "{installed_script}"
        );
        assert!(
            !installed_script.contains("Remove-Item"),
            "{installed_script}"
        );
        assert!(
            installed_script
                .contains("SetEnvironmentVariable('Path', 'C:\\Windows\\system32', 'Machine')"),
            "{installed_script}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn installer_directory_backup_restores_old_install() {
        let base = test_dir("installer-dir-backup");
        let original = base.join("app");
        fs::create_dir_all(original.join("sub")).expect("创建安装目录失败");
        fs::write(original.join("old.txt"), "old").expect("写入旧文件失败");
        fs::write(original.join("sub").join("deep.txt"), "deep").expect("写入旧文件失败");

        let original_for_task = original.clone();
        let backups_for_task = base.join("backups");
        TaskQueue::new(None)
            .run("dir-backup", "dir-backup", move |context| {
                let original = original_for_task.clone();
                let backups = backups_for_task.clone();
                async move {
                    let backup = DirectoryBackup::capture_in(&original, "demo", &backups, &context)
                        .expect("应创建目录备份");
                    fs::write(original.join("old.txt"), "changed").expect("覆盖失败");
                    fs::write(original.join("added.txt"), "new").expect("写入新文件失败");
                    fs::remove_dir_all(original.join("sub")).expect("删除旧子目录失败");
                    backup.restore(&context);
                    Ok::<(), TaskError>(())
                }
            })
            .await;

        assert_eq!(
            fs::read_to_string(original.join("old.txt")).unwrap_or_default(),
            "old"
        );
        assert_eq!(
            fs::read_to_string(original.join("sub").join("deep.txt")).unwrap_or_default(),
            "deep"
        );
        assert!(!original.join("added.txt").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn installer_backup_root_prefers_template_and_falls_back_to_detected_dir() {
        let base = InstallActionConfig {
            mode: InstallMode::Installer,
            manager: None,
            executable: None,
            args: Vec::new(),
            env: Vec::new(),
            config_file: None,
            path: None,
            base_dir: None,
            backup: true,
            backup_dir: None,
        };
        let derived = installer_backup_root(&base, &[], Some(r"C:\Apps\Demo\bin\demo.exe"))
            .expect("应从已检测位置推断备份目录");
        assert_eq!(derived.to_string_lossy().to_lowercase(), r"c:\apps\demo");

        let templated = InstallActionConfig {
            backup_dir: Some(r"{{installDir}}\sub".to_string()),
            ..base.clone()
        };
        let variables = vec![("installDir".to_string(), r"C:\Apps\Demo".to_string())];
        let root = installer_backup_root(&templated, &variables, None).expect("应渲染备份模板");
        assert_eq!(root.to_string_lossy().to_lowercase(), r"c:\apps\demo\sub");

        let disabled = InstallActionConfig {
            backup: false,
            backup_dir: None,
            ..base
        };
        assert!(installer_backup_root(&disabled, &[], Some(r"C:\Apps\Demo\demo.exe")).is_none());
    }
}
