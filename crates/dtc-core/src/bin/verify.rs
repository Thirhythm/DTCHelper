//! 系统层验证命令行：在临时目录内验证下载、解压、目录联接、进程与环境变量。

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dtc_core::detection::ToolDetector;
use dtc_core::flow::{self, FlowEngine};
use dtc_core::install::InstallService;
use dtc_core::models::{InstallMode, InstallScope, ToolDefinition};
use dtc_core::registry::ToolRegistry;
use dtc_core::settings::Settings;
use dtc_core::tasks::{TaskQueue, TaskStatus};
use dtc_core::version::VersionResolver;
use dtc_core::win::{
    archive, download, env, hash, junction, path_utils, paths::DataPaths, process,
};

#[tokio::main]
async fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let command = arguments.first().map(String::as_str).unwrap_or("all");

    let code = match command {
        "paths" => check_paths(),
        "download" => check_download(&arguments).await,
        "checksum" => check_checksum(&arguments).await,
        "archive" => check_archive(&arguments),
        "archive-roundtrip" => check_archive_roundtrip(),
        "junction" => check_junction(),
        "process" => check_process().await,
        "env" => check_env(false).await,
        "env-write-test" => check_env(true).await,
        "detect" => check_detect(&arguments).await,
        "versions" => check_versions(&arguments).await,
        "settings" => check_settings(),
        "task" => check_task().await,
        "plan" => check_plan(&arguments),
        "flows" => check_flows().await,
        "flow" => check_flow(&arguments).await,
        "matrix" => check_matrix(&arguments).await,
        "health" => check_health(),
        "all" => {
            let mut code = 0;
            code |= check_paths();
            code |= check_archive_roundtrip();
            code |= check_junction();
            code |= check_process().await;
            code |= check_env(false).await;
            code |= check_flows().await;
            println!();
            println!("下载验证需联网，单独执行：dtc-verify download [url] [目录]");
            code
        }
        _ => {
            usage();
            2
        }
    };

    std::process::exit(code);
}

fn usage() {
    println!("用法：dtc-verify <命令>");
    println!("  paths              检查数据目录");
    println!("  archive-roundtrip  生成 zip、解压并校验内容");
    println!("  archive <zip> <目录>  解压指定压缩包");
    println!("  junction           创建、读取、删除临时目录联接");
    println!("  process            验证输出采集与超时终止进程树");
    println!("  env                只读检查环境变量与 PATH 合并");
    println!("  env-write-test     写入并删除测试环境变量（会修改用户环境变量）");
    println!("  download [url] [目录]  下载到临时目录（同源文件支持断点续传）");
    println!("  checksum <文件>    计算文件 SHA-256");
    println!("  detect [工具 id]   两阶段检测并打印结果");
    println!("  versions <工具 id> 解析最新版本与历史版本列表");
    println!("  settings           校验 settings.json 读写");
    println!("  plan [工具 id]     计算各工具安装包地址（不下载）");
    println!("  task               验证任务队列的日志、进度与取消");
    println!("  flows              校验内置流程样例与用户流程");
    println!(
        "  flow <文件> [--dry-run] [--var 名称=值]  运行指定 YAML 流程；--dry-run 仅预览不执行，--var 提供交互输入值"
    );
    println!("  matrix [工具 id] [--probe]  全量工具矩阵回归（依赖引用、版本解析、地址可达性）");
    println!("  health             环境体检：PATH、版本目录、入口联接与失效环境变量");
    println!("  all                执行除下载外的全部检查");
}

fn workspace() -> PathBuf {
    // 每次使用独立目录：残留的联接或占用不会影响下一次验证。
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_micros())
        .unwrap_or_default();
    let directory = DataPaths::temp_dir().join(format!("verify-{stamp}"));
    fs::create_dir_all(&directory).expect("创建验证目录失败");
    directory
}

fn report(name: &str, ok: bool, detail: &str) {
    let suffix = if detail.is_empty() {
        String::new()
    } else {
        format!("：{detail}")
    };
    println!("[{}] {name}{suffix}", if ok { "ok" } else { "fail" });
}

fn check_health() -> i32 {
    println!("== 环境体检 ==");
    let report = dtc_core::health::check();
    for issue in &report.issues {
        let level = match issue.level {
            dtc_core::health::HealthLevel::Error => "error",
            dtc_core::health::HealthLevel::Warning => "warn",
        };
        let action = issue
            .fix
            .as_ref()
            .map(|fix| format!("（可{}）", fix.label()))
            .unwrap_or_default();
        println!("[{level}] {}：{}{action}", issue.title, issue.detail);
    }
    println!("{}", report.summary());
    0
}

fn check_paths() -> i32 {
    println!("== 数据目录 ==");
    let started = Instant::now();
    let created = DataPaths::ensure();
    report(
        "创建数据目录",
        created.is_ok(),
        &format!("{} ms", started.elapsed().as_millis()),
    );

    for (name, path) in [
        ("根目录", DataPaths::root()),
        ("设置文件", DataPaths::settings_file()),
        ("下载缓存", DataPaths::downloads_dir()),
        ("日志目录", DataPaths::logs_dir()),
        ("配置覆盖目录", DataPaths::tool_configs_dir()),
        ("安装目录", DataPaths::toolchains_dir()),
        ("临时目录", DataPaths::temp_dir()),
    ] {
        println!("  {name}：{}", path.display());
    }
    println!("  缓存占用：{} 字节", DataPaths::downloads_cache_size());
    if created.is_ok() { 0 } else { 1 }
}

fn check_archive_roundtrip() -> i32 {
    println!("== zip 解压 ==");
    let root = workspace();
    let zip_path = root.join("sample.zip");
    let entries = vec![
        (
            "demo/readme.txt".to_string(),
            "第一行\n第二行\n".as_bytes().to_vec(),
        ),
        ("demo/bin/demo.exe".to_string(), vec![0x4D, 0x5A, 0x90]),
    ];

    if let Err(error) = archive::create_zip(&zip_path, &entries) {
        report("生成测试压缩包", false, &error.to_string());
        return 1;
    }
    report("生成测试压缩包", true, "");

    let started = Instant::now();
    let extracted = match archive::extract(&zip_path, &root.join("out")) {
        Ok(path) => path,
        Err(error) => {
            report("解压", false, &error.to_string());
            return 1;
        }
    };
    report(
        "解压",
        true,
        &format!(
            "{} ms → {}",
            started.elapsed().as_millis(),
            extracted.display()
        ),
    );

    let readme = extracted.join("readme.txt");
    let content = fs::read_to_string(&readme).unwrap_or_default();
    let ok = content.contains("第一行") && extracted.join("bin").join("demo.exe").exists();
    report(
        "校验解压内容与单根目录",
        ok,
        &content.trim().replace('\n', " / "),
    );
    if ok { 0 } else { 1 }
}

fn check_archive(arguments: &[String]) -> i32 {
    let Some(archive_path) = arguments.get(1) else {
        println!("缺少压缩包路径");
        return 2;
    };
    let destination = arguments
        .get(2)
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace().join("extracted"));
    match archive::extract(&PathBuf::from(archive_path), &destination) {
        Ok(path) => {
            report("解压", true, &path.display().to_string());
            0
        }
        Err(error) => {
            report("解压", false, &error.to_string());
            1
        }
    }
}

fn check_junction() -> i32 {
    println!("== 目录联接 ==");
    let root = workspace();
    let target = root.join("target");
    let link = root.join("current");

    if let Err(error) = fs::create_dir_all(&target) {
        report("创建目标目录", false, &error.to_string());
        return 1;
    }
    let _ = fs::write(target.join("marker.txt"), "junction-ok");

    if let Err(error) = junction::create(&target, &link) {
        report("创建联接", false, &error.to_string());
        return 1;
    }
    report("创建联接", true, &link.display().to_string());

    let content = fs::read_to_string(link.join("marker.txt")).unwrap_or_default();
    report("通过联接读取文件", content == "junction-ok", &content);

    let resolved = junction::read_target(&link);
    let ok = resolved
        .as_ref()
        .map(|path| path_utils::equals(&path.display().to_string(), &target.display().to_string()))
        .unwrap_or(false);
    report(
        "解析联接目标",
        ok,
        &resolved
            .map(|path| path.display().to_string())
            .unwrap_or_else(|error| error.to_string()),
    );

    let removed = junction::remove(&link);
    report(
        "删除联接",
        removed.is_ok() && !junction::exists(&link) && target.exists(),
        "",
    );
    if removed.is_ok() && !junction::exists(&link) {
        0
    } else {
        1
    }
}

async fn check_process() -> i32 {
    println!("== 进程执行 ==");
    let output = process::run(
        process::ProcessRequest::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                "Write-Output '第一行'; Write-Output '第二行'; [Console]::Error.WriteLine('错误行')",
            ])
            .timeout(Duration::from_secs(30)),
    )
    .await;
    let ok = output.ok()
        && output.stdout.contains("第一行")
        && output.stdout.contains("第二行")
        && output.stderr.contains("错误行");
    report(
        "采集标准输出与错误输出",
        ok,
        &format!("退出码 {}", output.exit_code),
    );

    let started = Instant::now();
    let timed = process::run(
        process::ProcessRequest::new("powershell.exe")
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
            .timeout(Duration::from_secs(2)),
    )
    .await;
    let elapsed = started.elapsed();
    let timeout_ok = timed.exit_code == -1 && elapsed < Duration::from_secs(8);
    report(
        "超时终止进程树",
        timeout_ok,
        &format!("{} ms，退出码 {}", elapsed.as_millis(), timed.exit_code),
    );

    if ok && timeout_ok { 0 } else { 1 }
}

async fn check_env(write_test: bool) -> i32 {
    println!("== 环境变量 ==");
    let user_path = env::get_path(InstallScope::User);
    let system_path = env::get_path(InstallScope::System);
    let user_entries = path_utils::split_path(&user_path);
    let system_entries = path_utils::split_path(&system_path);

    report(
        "读取用户 PATH",
        !user_entries.is_empty(),
        &format!("{} 项", user_entries.len()),
    );
    report(
        "读取系统 PATH",
        !system_entries.is_empty(),
        &format!("{} 项", system_entries.len()),
    );

    let variables = env::build_environment(&[]);
    let path_value = variables
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("Path"))
        .map(|(_, value)| value.clone())
        .unwrap_or_default();
    let merged = path_utils::split_path(&path_value);
    let mut unique: Vec<String> = Vec::new();
    for entry in &merged {
        if !unique.iter().any(|item| path_utils::equals(item, entry)) {
            unique.push(entry.clone());
        }
    }
    report(
        "合并 PATH（去重）",
        !merged.is_empty() && merged.len() == unique.len(),
        &format!("{} 项", merged.len()),
    );

    if !write_test {
        println!("  提示：env-write-test 会写入并删除 DTC_HELPER_VERIFY 用户变量");
        return 0;
    }

    const NAME: &str = "DTC_HELPER_VERIFY";
    let mut ok = true;
    if let Err(error) = env::set_variable(NAME, "1", InstallScope::User).await {
        report("写入测试变量", false, &error.to_string());
        ok = false;
    } else {
        let read = env::get_variable(NAME, InstallScope::User);
        report(
            "写入测试变量",
            read.as_deref() == Some("1"),
            &format!("{read:?}"),
        );
        ok &= read.as_deref() == Some("1");
    }
    if let Err(error) = env::remove_variable(NAME, InstallScope::User).await {
        report("删除测试变量", false, &error.to_string());
        ok = false;
    } else {
        let read = env::get_variable(NAME, InstallScope::User);
        report("删除测试变量", read.is_none(), &format!("{read:?}"));
        ok &= read.is_none();
    }

    if ok { 0 } else { 1 }
}

async fn check_download(arguments: &[String]) -> i32 {
    println!("== 下载 ==");
    let url = arguments
        .get(1)
        .cloned()
        .unwrap_or_else(|| "https://nodejs.org/dist/index.json".to_string());
    let directory = arguments
        .get(2)
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace().join("downloads"));

    let client = match download::DownloadClient::new() {
        Ok(client) => client,
        Err(error) => {
            report("初始化下载客户端", false, &error.to_string());
            return 1;
        }
    };

    let proxy = client.system_proxy();
    if proxy.enabled {
        println!("  系统代理：{}", proxy.label());
    } else {
        println!("  系统代理：未启用（直连）");
    }

    let destination = download::default_destination(&url, &directory);
    let last_bucket = Arc::new(AtomicU64::new(u64::MAX));
    let progress_bucket = last_bucket.clone();
    let progress = Arc::new(move |received: u64, total: Option<u64>| {
        let bucket = match total {
            Some(total) if total > 0 => received * 10 / total,
            _ => received / 1_048_576,
        };
        let previous = progress_bucket.swap(bucket, Ordering::Relaxed);
        if previous != bucket {
            match total {
                Some(total) if total > 0 => {
                    println!("  {}% ({received} / {total} 字节)", bucket * 10);
                }
                _ => println!("  {received} 字节"),
            }
        }
    });

    let started = Instant::now();
    match client
        .download(
            &url,
            &destination,
            Some(progress),
            None,
            Duration::from_secs(60),
        )
        .await
    {
        Ok(path) => {
            let size = fs::metadata(&path).map(|item| item.len()).unwrap_or(0);
            report(
                "下载文件",
                size > 0,
                &format!(
                    "{} 字节，{} ms → {}",
                    size,
                    started.elapsed().as_millis(),
                    path.display()
                ),
            );
            let part_removed = !PathBuf::from(format!("{}.part", path.display())).exists();
            report("清理临时文件", part_removed, "");
            if size > 0 && part_removed { 0 } else { 1 }
        }
        Err(error) => {
            report("下载文件", false, &error.to_string());
            1
        }
    }
}

async fn check_checksum(arguments: &[String]) -> i32 {
    println!("== SHA-256 校验 ==");
    let Some(path) = arguments.get(1) else {
        println!("用法：dtc-verify checksum <文件>");
        return 2;
    };
    let started = Instant::now();
    let path = PathBuf::from(path);
    match hash::sha256_file(&path).await {
        Ok(digest) => {
            report(
                "计算 SHA-256",
                true,
                &format!("{digest}（{} ms）", started.elapsed().as_millis()),
            );
            0
        }
        Err(error) => {
            report("计算 SHA-256", false, &error.to_string());
            1
        }
    }
}

fn assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("toolchains")
}

async fn check_detect(arguments: &[String]) -> i32 {
    println!("== 工具链检测 ==");
    let filter = arguments.get(1).map(|item| item.to_lowercase());
    let registry = ToolRegistry::load(&assets_dir(), Some(&DataPaths::tool_configs_dir()));
    if let Some(issue) = registry.issues().first() {
        println!("  配置问题：{issue}");
    }
    let mut tools = registry.tools().to_vec();
    if let Some(filter) = &filter {
        tools.retain(|tool| tool.id.contains(filter.as_str()));
    }
    if tools.is_empty() {
        report("加载配置", false, "未找到匹配的工具");
        return 1;
    }

    let started = Instant::now();
    let results = ToolDetector::detect_all(&tools, None).await;
    let elapsed = started.elapsed();

    let mut installed = 0;
    for info in &results {
        if info.is_installed() {
            installed += 1;
        }
        println!(
            "  {:<18} {:<10} {:<18} {}",
            info.tool.id,
            info.state.as_str(),
            info.version.clone().unwrap_or_else(|| "-".to_string()),
            info.executable_path
                .clone()
                .unwrap_or_else(|| "-".to_string())
        );
    }
    report(
        "检测完成",
        true,
        &format!(
            "{}/{} 已安装，{} ms",
            installed,
            results.len(),
            elapsed.as_millis()
        ),
    );
    0
}

async fn check_versions(arguments: &[String]) -> i32 {
    println!("== 版本解析 ==");
    let Some(id) = arguments.get(1) else {
        println!("缺少工具 id");
        return 2;
    };
    let registry = ToolRegistry::load(&assets_dir(), None);
    let Some(tool) = registry.by_id(id) else {
        report("查找工具", false, id);
        return 1;
    };

    let mirror = tool.default_mirror();
    println!("  镜像：{}（{}）", mirror.name, mirror.base_url);
    let client = match download::DownloadClient::new() {
        Ok(client) => client,
        Err(error) => {
            report("初始化下载客户端", false, &error.to_string());
            return 1;
        }
    };
    let resolver = VersionResolver::new(&client);

    let started = Instant::now();
    match resolver.resolve(tool, &mirror.id, &mirror.base_url).await {
        Ok(resolved) => {
            report(
                "解析最新版本",
                !resolved.version.is_empty(),
                &format!(
                    "{}（{} ms，{}）",
                    resolved.version,
                    started.elapsed().as_millis(),
                    if resolved.from_fallback {
                        "内置回退"
                    } else {
                        "在线解析"
                    }
                ),
            );
        }
        Err(error) => {
            report("解析最新版本", false, &error);
            return 1;
        }
    }

    if tool.has_version_list() {
        let started = Instant::now();
        let entries = resolver
            .list_versions(tool, &mirror.id, &mirror.base_url)
            .await;
        let preview: Vec<String> = entries
            .iter()
            .take(6)
            .map(|entry| entry.version.clone())
            .collect();
        report(
            "版本列表",
            !entries.is_empty(),
            &format!(
                "{} 项，{} ms：{}",
                entries.len(),
                started.elapsed().as_millis(),
                preview.join(", ")
            ),
        );
    } else {
        println!("  该工具未配置历史版本列表");
    }
    0
}

fn check_settings() -> i32 {
    println!("== 设置读写 ==");
    let path = DataPaths::settings_file();
    let existing = Settings::load(&path);
    report(
        "读取 settings.json",
        true,
        &format!(
            "{} 条安装记录（{}）",
            existing.installs.len(),
            path.display()
        ),
    );

    let mut settings = existing.clone();
    settings.record_install("dtc-verify", InstallScope::User, Some("0.0.0"));
    // 写在工程 target 目录：应用环境下的 %LOCALAPPDATA% 写入可能被沙箱重定向。
    let temporary = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("settings-roundtrip.json");
    if let Err(error) = settings.save(&temporary) {
        report("写入临时设置", false, &error.to_string());
        return 1;
    }
    let reloaded = Settings::load(&temporary);
    let record = reloaded.install_of("dtc-verify");
    let ok = record
        .map(|item| item.version.as_deref() == Some("0.0.0") && item.scope == InstallScope::User)
        .unwrap_or(false);
    report(
        "写入并回读",
        ok,
        &format!(
            "installedAt={}",
            record
                .map(|item| item.installed_at.clone())
                .unwrap_or_default()
        ),
    );
    let _ = std::fs::remove_file(&temporary);

    // 验证与 Flutter 版字段兼容：默认设置应写回同样结构。
    if ok { 0 } else { 1 }
}

async fn check_task() -> i32 {
    println!("== 任务队列 ==");
    let queue = TaskQueue::new(None);
    let (status, snapshot) = queue
        .run("verify", "验证任务", |context| async move {
            context.log("第一行日志");
            context.progress(Some(0.5), Some("处理中"));
            context.success("第二行日志");
            Ok(())
        })
        .await;
    report(
        "执行任务",
        status == TaskStatus::Succeeded,
        &snapshot.message,
    );
    report(
        "日志采集",
        snapshot.logs.len() >= 2
            && snapshot
                .logs
                .iter()
                .any(|entry| entry.message == "第一行日志"),
        &format!("{} 行（含收尾日志）", snapshot.logs.len()),
    );

    let queue = std::sync::Arc::new(TaskQueue::new(None));
    let runner = {
        let queue = queue.clone();
        tokio::spawn(async move {
            queue
                .run("slow", "取消验证", |context| async move {
                    for _ in 0..100 {
                        context.check_canceled()?;
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Ok(())
                })
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    queue.cancel("slow");
    let (status, _) = runner.await.unwrap_or((TaskStatus::Failed, snapshot));
    report("取消任务", status == TaskStatus::Canceled, status.as_str());

    if status == TaskStatus::Canceled { 0 } else { 1 }
}

fn check_plan(arguments: &[String]) -> i32 {
    println!("== 安装计划（只计算地址）==");
    let registry = ToolRegistry::load(&assets_dir(), None);
    let filter = arguments.get(1).map(|item| item.to_lowercase());
    let mut tools = registry.tools().to_vec();
    if let Some(filter) = &filter {
        tools.retain(|tool| tool.id.contains(filter.as_str()));
    }
    if tools.is_empty() {
        report("加载配置", false, "未找到匹配的工具");
        return 1;
    }

    let mut planned = 0;
    let mut online_only = 0;
    let mut failed = 0;
    let mut samples: Vec<String> = Vec::new();
    for tool in &tools {
        let version = tool.fallback_version().unwrap_or("0.0.0").to_string();
        let mirror = tool.default_mirror();
        for scope in tool.install_scopes() {
            let manager_only = tool
                .install_for(scope)
                .map(|action| action.mode == InstallMode::Manager)
                .unwrap_or(false);
            if manager_only {
                continue;
            }

            // 没有下载地址模板的工具（如 MinGW）从版本目录取精确地址。
            let has_template = tool.artifact_for(scope).is_some()
                || mirror.artifacts.iter().any(|(item, _)| *item == scope);
            if !has_template {
                if tool.has_version_list() {
                    online_only += 1;
                    if filter.is_some() {
                        println!(
                            "  {:<18} {:<7} 从版本目录取地址（需联网）",
                            tool.id,
                            scope.as_str()
                        );
                    }
                } else {
                    failed += 1;
                    println!(
                        "  [fail] {:<18} {:<7} 既无下载地址模板也无版本目录",
                        tool.id,
                        scope.as_str()
                    );
                }
                continue;
            }

            match InstallService::plan(tool, scope, &mirror.id, &version) {
                Ok((url, file_name)) => {
                    planned += 1;
                    if filter.is_some() {
                        println!(
                            "  {:<18} {:<7} {}  <-  {}",
                            tool.id,
                            scope.as_str(),
                            file_name,
                            url
                        );
                    } else if samples.len() < 5 {
                        samples.push(format!("{} {}", tool.id, file_name));
                    }
                }
                Err(error) => {
                    failed += 1;
                    println!("  [fail] {:<18} {:<7} {}", tool.id, scope.as_str(), error);
                }
            }
        }
    }
    if !samples.is_empty() {
        println!("  示例：{}", samples.join("、"));
    }
    report(
        "生成安装计划",
        failed == 0,
        &format!(
            "{} 个模板地址，{} 个依赖版本目录，{} 个失败",
            planned, online_only, failed
        ),
    );
    if failed == 0 { 0 } else { 1 }
}

async fn check_flows() -> i32 {
    println!("== 流程样例 ==");
    let flows = flow::builtin_flows();
    let mut failed = 0;
    for item in &flows {
        let ok = !item.has_errors();
        if !ok {
            failed += 1;
        }
        report(&item.name, ok, &format!("{} 个步骤", item.steps.len()));
        for issue in item.issues.iter().filter(|issue| issue.is_error) {
            println!("    {}", issue.message);
        }
    }

    let directory = DataPaths::flows_dir();
    let user_flows: Vec<_> = flow::load_flows(&directory)
        .into_iter()
        .filter(|item| !item.builtin)
        .collect();
    println!(
        "  用户流程：{} 个（{}）",
        user_flows.len(),
        directory.display()
    );
    for item in user_flows.iter().filter(|item| item.has_errors()) {
        println!("  [fail] {}：{}", item.name, item.error_text());
    }

    report(
        "内置流程校验",
        failed == 0,
        &format!("{}/{} 通过", flows.len() - failed, flows.len()),
    );
    if failed == 0 { 0 } else { 1 }
}

async fn check_flow(arguments: &[String]) -> i32 {
    println!("== 流程执行 ==");
    let dry_run = arguments.iter().any(|argument| argument == "--dry-run");
    let mut overrides: Vec<(String, String)> = Vec::new();
    let mut paths: Vec<&String> = Vec::new();
    let mut index = 1;
    while index < arguments.len() {
        let argument = &arguments[index];
        if argument == "--var" {
            if let Some(pair) = arguments.get(index + 1) {
                if let Some((name, value)) = pair.split_once('=') {
                    overrides.push((name.trim().to_string(), value.to_string()));
                }
            }
            index += 1;
        } else if !argument.starts_with("--") {
            paths.push(argument);
        }
        index += 1;
    }
    let Some(path) = paths.first().copied() else {
        println!("缺少流程文件路径");
        return 2;
    };
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            report("读取流程文件", false, &error.to_string());
            return 1;
        }
    };
    let config = flow::parse(&content, path, Some(std::path::Path::new(path)), false);
    for (index, step) in config.steps.iter().enumerate() {
        println!(
            "  {}. {}（{}）：{}",
            index + 1,
            step.name,
            step.kind,
            step.summary()
        );
    }
    if config.has_errors() {
        for issue in config.issues.iter().filter(|issue| issue.is_error) {
            println!("  [fail] {}", issue.message);
        }
        report("流程校验", false, &config.error_text());
        return 1;
    }
    report("流程校验", true, &format!("{} 个步骤", config.steps.len()));

    if dry_run {
        let plan = flow::plan_with_variables(&config, &overrides);
        for line in plan.preview_text().lines() {
            println!("  {line}");
        }
        report(
            "流程预览",
            plan.error.is_none(),
            &format!("{} 个步骤（未执行）", plan.steps.len()),
        );
        return if plan.error.is_none() { 0 } else { 1 };
    }

    let registry = ToolRegistry::load(&assets_dir(), None);
    let tools = registry.tools().to_vec();
    let client = match download::DownloadClient::new() {
        Ok(client) => client,
        Err(error) => {
            report("初始化下载客户端", false, &error.to_string());
            return 1;
        }
    };
    let engine = FlowEngine::new(&client, &tools);
    let queue = TaskQueue::new(None);
    let input_overrides = overrides.clone();
    let (status, snapshot) = queue
        .run(
            "flow",
            &format!("流程：{}", config.name),
            move |context| async move {
                engine
                    .run_with_variables(&config, &context, &input_overrides)
                    .await
            },
        )
        .await;
    for entry in &snapshot.logs {
        println!("  {} {}", entry.time, entry.message);
    }
    report("流程执行", status == TaskStatus::Succeeded, status.as_str());
    if status == TaskStatus::Succeeded {
        0
    } else {
        1
    }
}

#[derive(Clone)]
struct MatrixVersion {
    version: String,
    from_fallback: bool,
    millis: u128,
    error: Option<String>,
}

struct ProbeTarget {
    scope: String,
    url: String,
    status: Option<u16>,
    error: Option<String>,
}

/// 全量工具矩阵回归：结构引用、只读检测、在线版本解析与地址可达性。
async fn check_matrix(arguments: &[String]) -> i32 {
    println!("== 工具矩阵回归 ==");
    let filter = arguments
        .iter()
        .skip(1)
        .find(|argument| !argument.starts_with("--"))
        .map(|item| item.to_lowercase());
    let probe = arguments.iter().any(|item| item == "--probe");

    let registry = ToolRegistry::load(&assets_dir(), Some(&DataPaths::tool_configs_dir()));
    let all_tools = registry.tools().to_vec();
    let known: std::collections::HashSet<String> =
        all_tools.iter().map(|tool| tool.id.clone()).collect();
    let mut tools = all_tools.clone();
    if let Some(filter) = &filter {
        tools.retain(|tool| tool.id.contains(filter.as_str()));
    }
    if tools.is_empty() {
        report("加载配置", false, "未找到匹配的工具");
        return 1;
    }

    // 1. 结构校验：配置问题、依赖引用、扩展适用的工具链引用、安装包来源。
    let mut structure_failures = 0;
    for issue in registry.issues() {
        structure_failures += 1;
        println!("  [fail] 配置无效：{issue}");
    }
    let mut template_scopes = 0;
    let mut lookup_scopes = 0;
    let mut editor_links = 0;
    for tool in &tools {
        for id in &tool.requires {
            if !known.contains(id) {
                structure_failures += 1;
                println!("  [fail] {} 的 requires 引用了不存在的工具 {id}", tool.id);
            }
        }
        for extension in &tool.extensions {
            for id in &extension.languages {
                if !known.contains(id) {
                    structure_failures += 1;
                    println!(
                        "  [fail] {} 的扩展 {} 引用了不存在的工具 {id}",
                        tool.id, extension.id
                    );
                }
            }
            if extension.is_language_pack() && tool.locale_file.is_none() {
                structure_failures += 1;
                println!(
                    "  [fail] {} 的扩展 {} 声明了 locale，但未配置 localeFile",
                    tool.id, extension.id
                );
            }
        }
        if !tool.requires.is_empty() {
            println!("  [note] {} 依赖：{}", tool.id, tool.requires.join("、"));
        }
        for editor in &all_tools {
            if editor.is_editor() && !editor.editor_extensions_for(&tool.id).is_empty() {
                editor_links += 1;
            }
        }

        let scopes = tool.install_scopes();
        if scopes.is_empty() {
            structure_failures += 1;
            println!("  [fail] {} 未配置安装范围", tool.id);
            continue;
        }
        for scope in scopes {
            let mode = tool
                .install_for(scope)
                .map(|action| action.mode)
                .unwrap_or(InstallMode::Portable);
            if mode == InstallMode::Manager {
                continue;
            }
            let mirror = tool.default_mirror();
            let has_template = tool.artifact_for(scope).is_some()
                || mirror.artifacts.iter().any(|(item, _)| *item == scope);
            if has_template {
                let version = tool.fallback_version().unwrap_or("0.0.0");
                match InstallService::plan(tool, scope, &mirror.id, version) {
                    Ok(_) => template_scopes += 1,
                    Err(error) => {
                        structure_failures += 1;
                        println!(
                            "  [fail] {} {} 安装包模板不可用：{error}",
                            tool.id,
                            scope.as_str()
                        );
                    }
                }
            } else if tool.has_version_list() {
                lookup_scopes += 1;
            } else {
                structure_failures += 1;
                println!(
                    "  [fail] {} {} 既无安装包模板也无版本目录",
                    tool.id,
                    scope.as_str()
                );
            }
        }
    }
    report(
        "结构校验",
        structure_failures == 0,
        &format!(
            "{} 个工具，{} 个模板地址，{} 个版本目录地址，{} 处问题，{} 个编辑器联动组合",
            tools.len(),
            template_scopes,
            lookup_scopes,
            structure_failures,
            editor_links
        ),
    );

    // 2. 只读检测。
    let started = Instant::now();
    let infos = ToolDetector::detect_all(&tools, None).await;
    let installed = infos.iter().filter(|info| info.is_installed()).count();
    report(
        "只读检测",
        true,
        &format!(
            "{}/{} 已安装，{} ms",
            installed,
            infos.len(),
            started.elapsed().as_millis()
        ),
    );

    // 3. 在线版本解析。
    let client = match download::DownloadClient::new() {
        Ok(client) => Arc::new(client),
        Err(error) => {
            report("初始化下载客户端", false, &error.to_string());
            return 1;
        }
    };
    let started = Instant::now();
    let versions = resolve_matrix_versions(tools.clone(), client.clone()).await;
    let mut resolved = 0;
    let mut fallback = 0;
    let mut failed = 0;
    let mut limited = 0;
    for tool in &tools {
        match versions.get(&tool.id) {
            Some(entry) if entry.error.is_none() => {
                resolved += 1;
                if entry.from_fallback {
                    fallback += 1;
                    println!("  [note] {} 使用内置回退版本 {}", tool.id, entry.version);
                }
            }
            Some(entry) => {
                let detail = entry.error.clone().unwrap_or_default();
                // 403 来自 GitHub 接口限流，属环境因素，不计入失败。
                if detail.contains("403") {
                    limited += 1;
                    println!("  [note] {} 版本解析受接口限流影响：{detail}", tool.id);
                } else {
                    failed += 1;
                    println!("  [fail] {} 版本解析失败：{detail}", tool.id);
                }
            }
            None => {
                failed += 1;
                println!("  [fail] {} 未返回版本结果", tool.id);
            }
        }
    }
    for tool in &tools {
        if let Some(entry) = versions.get(&tool.id) {
            if entry.error.is_none() && filter.is_some() {
                println!(
                    "  {:<18} {:<14} {}（{} ms）",
                    tool.id,
                    entry.version,
                    if entry.from_fallback {
                        "内置回退"
                    } else {
                        "在线解析"
                    },
                    entry.millis
                );
            }
        }
    }
    report(
        "版本解析",
        failed == 0,
        &format!(
            "{} 成功（{} 内置回退），{} 受限，{} 失败，{} ms",
            resolved,
            fallback,
            limited,
            failed,
            started.elapsed().as_millis()
        ),
    );
    if limited > 0 {
        println!(
            "  提示：GitHub 接口未认证限流 60 次/小时，返回 403 时基于 GitHub 的版本来源会失败，可稍后重试"
        );
    }

    // 4. 安装包地址可达性（可选，HEAD 请求）。
    let mut probe_failures = 0;
    let mut probe_unreachable = 0;
    if probe {
        let started = Instant::now();
        let targets = probe_matrix_targets(tools.clone(), versions.clone(), client.clone()).await;
        let mut checked = 0;
        for tool in &tools {
            let Some(items) = targets.get(&tool.id) else {
                continue;
            };
            for item in items {
                checked += 1;
                match (item.status, &item.error) {
                    (Some(status), _) if (200..400).contains(&status) => {
                        if filter.is_some() {
                            println!(
                                "  {:<18} {:<7} {} {}",
                                tool.id, item.scope, status, item.url
                            );
                        }
                    }
                    (Some(404), None) | (Some(410), None) => {
                        probe_failures += 1;
                        println!(
                            "  [fail] {} {} 地址不存在（HTTP {}）：{}",
                            tool.id,
                            item.scope,
                            item.status.unwrap_or_default(),
                            item.url
                        );
                    }
                    (_, Some(error)) => {
                        probe_unreachable += 1;
                        println!(
                            "  [note] {} {} 网络不可达（环境因素）：{error}（{}）",
                            tool.id, item.scope, item.url
                        );
                    }
                    (status, None) => {
                        probe_unreachable += 1;
                        println!(
                            "  [note] {} {} 返回 {:?}（可能拒绝 HEAD）：{}",
                            tool.id, item.scope, status, item.url
                        );
                    }
                }
            }
        }
        report(
            "地址可达性",
            probe_failures == 0,
            &format!(
                "{} 个地址，{} 个地址错误，{} 个网络受限，{} ms",
                checked,
                probe_failures,
                probe_unreachable,
                started.elapsed().as_millis()
            ),
        );
    } else {
        println!("  提示：附加 --probe 可 HEAD 校验安装包地址（需联网，耗时较长）");
    }

    if structure_failures == 0 && failed == 0 && probe_failures == 0 {
        0
    } else {
        1
    }
}

/// 并发（4）解析每个工具的最新版本。
async fn resolve_matrix_versions(
    tools: Vec<ToolDefinition>,
    client: Arc<download::DownloadClient>,
) -> HashMap<String, MatrixVersion> {
    use tokio::task::JoinSet;

    let mut results: HashMap<String, MatrixVersion> = HashMap::new();
    let mut pending = tools.into_iter();
    let mut set: JoinSet<(String, MatrixVersion)> = JoinSet::new();
    loop {
        while set.len() < 4 {
            let Some(tool) = pending.next() else {
                break;
            };
            let client = client.clone();
            set.spawn(async move {
                let mirror = tool.default_mirror();
                let started = Instant::now();
                let resolver = VersionResolver::new(&client);
                let outcome = resolver.resolve(&tool, &mirror.id, &mirror.base_url).await;
                let entry = match outcome {
                    Ok(resolved) => MatrixVersion {
                        version: resolved.version,
                        from_fallback: resolved.from_fallback,
                        millis: started.elapsed().as_millis(),
                        error: None,
                    },
                    Err(error) => MatrixVersion {
                        version: String::new(),
                        from_fallback: false,
                        millis: started.elapsed().as_millis(),
                        error: Some(error),
                    },
                };
                (tool.id.clone(), entry)
            });
        }
        if set.is_empty() {
            break;
        }
        if let Some(Ok((id, entry))) = set.join_next().await {
            results.insert(id, entry);
        }
    }
    results
}

/// 计算每个工具的安装包地址并 HEAD 探测（工具级并发 4）。
async fn probe_matrix_targets(
    tools: Vec<ToolDefinition>,
    versions: HashMap<String, MatrixVersion>,
    client: Arc<download::DownloadClient>,
) -> HashMap<String, Vec<ProbeTarget>> {
    use tokio::task::JoinSet;

    let mut results: HashMap<String, Vec<ProbeTarget>> = HashMap::new();
    let mut pending = tools.into_iter();
    let mut set: JoinSet<(String, Vec<ProbeTarget>)> = JoinSet::new();
    loop {
        while set.len() < 4 {
            let Some(tool) = pending.next() else {
                break;
            };
            let version = versions
                .get(&tool.id)
                .map(|entry| entry.version.clone())
                .unwrap_or_default();
            let client = client.clone();
            set.spawn(async move {
                let mirror = tool.default_mirror();
                let mut targets: Vec<(String, String)> = Vec::new();
                let mut lookup: Option<Vec<dtc_core::version::VersionEntry>> = None;
                for scope in tool.install_scopes() {
                    let mode = tool
                        .install_for(scope)
                        .map(|action| action.mode)
                        .unwrap_or(InstallMode::Portable);
                    if mode == InstallMode::Manager {
                        continue;
                    }
                    match InstallService::plan(&tool, scope, &mirror.id, &version) {
                        Ok((url, _)) => targets.push((scope.as_str().to_string(), url)),
                        Err(_) => {
                            if tool.has_version_list() {
                                if lookup.is_none() {
                                    let resolver = VersionResolver::new(&client);
                                    lookup = Some(
                                        resolver
                                            .list_versions(&tool, &mirror.id, &mirror.base_url)
                                            .await,
                                    );
                                }
                                if let Some(url) = lookup.as_ref().and_then(|entries| {
                                    entries
                                        .iter()
                                        .find(|entry| entry.version == version)
                                        .and_then(|entry| entry.download_url.clone())
                                }) {
                                    targets.push((scope.as_str().to_string(), url));
                                }
                            }
                        }
                    }
                }

                let mut items = Vec::with_capacity(targets.len());
                for (scope, url) in targets {
                    let outcome = client.probe(&url, Duration::from_secs(20)).await;
                    let (status, error) = match outcome {
                        Ok(status) => (Some(status), None),
                        Err(error) => (None, Some(error.to_string())),
                    };
                    items.push(ProbeTarget {
                        scope,
                        url,
                        status,
                        error,
                    });
                }
                (tool.id.clone(), items)
            });
        }
        if set.is_empty() {
            break;
        }
        if let Some(Ok((id, items))) = set.join_next().await {
            results.insert(id, items);
        }
    }
    results
}
