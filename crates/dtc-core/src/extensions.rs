//! 调用工具自身命令行安装扩展，并写入显示语言配置。

use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use crate::detection::ToolDetector;
use crate::models::{ToolDefinition, render_template};
use crate::tasks::{TaskContext, TaskError};
use crate::win::env;
use crate::win::path_utils;
use crate::win::process::{self, ProcessRequest};

/// 安装工具声明的扩展；单个扩展失败只记录警告，不中断整体安装。
pub async fn install(
    tool: &ToolDefinition,
    extension_ids: &[String],
    context: &TaskContext,
) -> Result<(), TaskError> {
    if extension_ids.is_empty() {
        return Ok(());
    }

    let info = ToolDetector::detect(tool).await;
    let Some(executable) = info.executable_path else {
        context.warning(format!(
            "未找到 {} 可执行文件，跳过扩展安装",
            tool.name
        ));
        return Ok(());
    };
    if !Path::new(&executable).is_file() {
        context.warning(format!(
            "未找到 {} 可执行文件，跳过扩展安装",
            tool.name
        ));
        return Ok(());
    }

    let environment = env::build_environment(&[]);
    let template: Vec<String> = if tool.extension_args.is_empty() {
        vec![
            "--install-extension".to_string(),
            "{{id}}".to_string(),
            "--force".to_string(),
        ]
    } else {
        tool.extension_args.clone()
    };
    let lower = executable.to_lowercase();
    let run_in_shell = lower.ends_with(".bat") || lower.ends_with(".cmd");

    for id in extension_ids {
        context.check_canceled()?;
        context.progress(Some(0.96), Some(&format!("安装扩展 {id}")));

        let variables = vec![("id".to_string(), id.clone())];
        let mut args = Vec::with_capacity(template.len());
        let mut render_error = None;
        for argument in &template {
            match render_template(argument, &variables) {
                Ok(value) => args.push(value),
                Err(error) => {
                    render_error = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = render_error {
            context.warning(format!("扩展 {id} 安装失败：{error}"));
            continue;
        }

        let mut request = ProcessRequest::new(&executable)
            .args(args)
            .timeout(Duration::from_secs(600));
        request.extra_env = environment.clone();
        request.run_in_shell = run_in_shell;
        let output = process::run(request).await;

        if context.is_canceled() {
            return Err(TaskError::canceled());
        }
        if !output.ok() {
            context.warning(format!(
                "扩展 {id} 安装失败，退出码 {}",
                output.exit_code
            ));
            continue;
        }

        context.success(format!("已安装扩展 {id}"));
        if let Some(locale) = tool
            .extensions
            .iter()
            .find(|extension| &extension.id == id)
            .and_then(|extension| extension.locale.clone())
        {
            apply_locale_for_tool(tool, &locale, context);
        }
    }

    Ok(())
}

/// 把显示语言写入工具配置文件（如 VS Code 的 argv.json）。
pub fn apply_locale_for_tool(tool: &ToolDefinition, locale: &str, context: &TaskContext) {
    let Some(spec) = tool.locale_file.as_deref().map(str::trim) else {
        return;
    };
    if spec.is_empty() {
        return;
    }
    let path = path_utils::expand_environment(spec);
    match apply_locale(Path::new(&path), locale) {
        Ok(()) => context.success(format!("已设置显示语言：{locale}")),
        Err(error) => context.warning(format!("设置显示语言失败：{error}")),
    }
}

/// 写入 locale：已有 `"locale": "..."` 行则替换，否则在 JSON 末尾追加。
pub fn apply_locale(path: &Path, locale: &str) -> std::io::Result<()> {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex::Regex::new(r#""locale"\s*:\s*"[^"]*""#).expect("locale 正则无效")
    });

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut content = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    if content.trim().is_empty() {
        content = "{}\n".to_string();
    }

    let entry = format!("\"locale\": \"{locale}\"");
    let mut lines: Vec<String> = content.split('\n').map(str::to_string).collect();
    let mut replaced = false;
    for line in &mut lines {
        if line.trim_start().starts_with("//") {
            continue;
        }
        if pattern.is_match(line) {
            *line = pattern.replace(line, entry.as_str()).into_owned();
            replaced = true;
        }
    }

    if replaced {
        content = lines.join("\n");
    } else {
        match content.rfind('}') {
            None => content = format!("{{\n  {entry}\n}}\n"),
            Some(close) => {
                let head = content[..close].trim_end();
                let separator = if head.is_empty() || head.ends_with('{') {
                    ""
                } else {
                    ","
                };
                content = format!("{head}{separator}\n  {entry}\n{}", &content[close..]);
            }
        }
    }

    fs::write(path, content)
}
