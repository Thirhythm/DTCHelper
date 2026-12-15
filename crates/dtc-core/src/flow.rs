//! YAML 配置流程：解析、结构校验与步骤执行。
//!
//! 与 Flutter 版 `flow_config.dart`、`flow_engine.dart` 等价：
//! 支持 7 种步骤类型，内置变量与中文错误文案逐条对齐。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_norway::Value;

use crate::models::ToolDefinition;
use crate::tasks::{TaskContext, TaskError};
use crate::win::archive;
use crate::win::download::DownloadClient;
use crate::win::env;
use crate::win::path_utils;
use crate::win::paths::DataPaths;
use crate::win::process::{self, ProcessRequest};
use crate::yaml::{Map, as_list, as_map, bool_value, text};

/// 流程校验问题。
#[derive(Debug, Clone)]
pub struct FlowIssue {
    pub message: String,
    pub is_error: bool,
    pub step_index: Option<usize>,
}

impl FlowIssue {
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            is_error: true,
            step_index: None,
        }
    }

    fn at(message: impl Into<String>, step_index: usize) -> Self {
        Self {
            message: message.into(),
            is_error: true,
            step_index: Some(step_index),
        }
    }
}

impl std::fmt::Display for FlowIssue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// 单个流程步骤。
#[derive(Debug, Clone)]
pub struct FlowStep {
    pub kind: String,
    pub name: String,
    pub args: Vec<(String, Value)>,
}

impl FlowStep {
    pub fn arg(&self, key: &str) -> Option<&Value> {
        self.args
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.args.iter().any(|(name, _)| name == key)
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        text(self.arg(key)).filter(|value| !value.is_empty())
    }

    pub fn get_string_list(&self, key: &str) -> Vec<String> {
        match self.arg(key) {
            Some(Value::Sequence(items)) => items
                .iter()
                .map(|item| text(Some(item)).unwrap_or_default())
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn get_bool(&self, key: &str, fallback: bool) -> bool {
        bool_value(self.arg(key)).unwrap_or(fallback)
    }

    pub fn get_number(&self, key: &str) -> Option<f64> {
        let value = self.arg(key)?;
        match value {
            Value::Number(number) => number.as_f64(),
            other => text(Some(other)).and_then(|value| value.parse::<f64>().ok()),
        }
    }

    /// 详情页展示的步骤摘要。
    pub fn summary(&self) -> String {
        match self.kind.as_str() {
            "download" => format!(
                "{} → {}",
                self.get_string("url").unwrap_or_default(),
                self.get_string("dest").unwrap_or_default()
            ),
            "extract" => format!(
                "{} → {}",
                self.get_string("archive").unwrap_or_default(),
                self.get_string("dest").unwrap_or_default()
            ),
            "run" => {
                let args = self.get_string_list("args");
                let command = self.get_string("command").unwrap_or_default();
                if args.is_empty() {
                    command
                } else {
                    format!("{command} {}", args.join(" "))
                }
            }
            "path" => format!(
                "{} {}",
                self.get_string("action").unwrap_or_default(),
                self.get_string("path").unwrap_or_default()
            ),
            "env" => {
                let key = self.get_string("key").unwrap_or_default();
                if self.contains("value") {
                    format!("{key} = {}", self.get_string("value").unwrap_or_default())
                } else {
                    format!("{key}（删除）")
                }
            }
            "copy" => format!(
                "{} → {}",
                self.get_string("from").unwrap_or_default(),
                self.get_string("to").unwrap_or_default()
            ),
            _ => self
                .get_string("path")
                .or_else(|| self.get_string("dest"))
                .unwrap_or_default(),
        }
    }
}

/// 流程配置。
#[derive(Debug, Clone)]
pub struct FlowConfig {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub variables: Vec<(String, String)>,
    pub steps: Vec<FlowStep>,
    pub file_path: Option<PathBuf>,
    pub builtin: bool,
    pub issues: Vec<FlowIssue>,
}

impl FlowConfig {
    pub fn has_errors(&self) -> bool {
        self.issues.iter().any(|issue| issue.is_error)
    }

    pub fn is_valid(&self) -> bool {
        !self.has_errors() && !self.steps.is_empty()
    }

    pub fn error_text(&self) -> String {
        self.issues
            .iter()
            .filter(|issue| issue.is_error)
            .map(|issue| issue.message.as_str())
            .collect::<Vec<_>>()
            .join("；")
    }
}

/// 流程内置变量。
pub fn builtin_variables() -> Vec<(String, String)> {
    let user_profile = std::env::var("USERPROFILE").unwrap_or_default();
    let temp = std::env::var("TEMP")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DataPaths::temp_dir().display().to_string());
    vec![
        ("APPDATA".to_string(), path_text(DataPaths::app_data())),
        (
            "LOCALAPPDATA".to_string(),
            path_text(DataPaths::local_app_data()),
        ),
        ("USERPROFILE".to_string(), user_profile),
        ("TEMP".to_string(), temp),
        ("APP_ROOT".to_string(), path_text(DataPaths::root())),
        (
            "TOOLCHAINS".to_string(),
            path_text(DataPaths::toolchains_dir()),
        ),
        ("DOWNLOADS".to_string(), path_text(DataPaths::downloads_dir())),
        ("FLOWS".to_string(), path_text(DataPaths::flows_dir())),
    ]
}

fn path_text(path: PathBuf) -> String {
    path.display().to_string()
}

/// 将 YAML 文本解析为流程配置（宽松解析，校验单独执行）。
pub fn parse(
    content: &str,
    id: &str,
    file_path: Option<&Path>,
    builtin: bool,
) -> FlowConfig {
    let raw: Value = match serde_norway::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            return FlowConfig {
                id: id.to_string(),
                name: "YAML 解析失败".to_string(),
                description: None,
                variables: Vec::new(),
                steps: Vec::new(),
                file_path: file_path.map(Path::to_path_buf),
                builtin,
                issues: vec![FlowIssue::error(format!("YAML 解析失败：{error}"))],
            };
        }
    };

    let Some(map) = as_map(Some(&raw)) else {
        return FlowConfig {
            id: id.to_string(),
            name: "格式错误".to_string(),
            description: None,
            variables: Vec::new(),
            steps: Vec::new(),
            file_path: file_path.map(Path::to_path_buf),
            builtin,
            issues: vec![FlowIssue::error("流程文件顶层必须是键值映射")],
        };
    };

    let name = map.text("name").unwrap_or_else(|| {
        if builtin {
            "未命名示例".to_string()
        } else {
            "未命名流程".to_string()
        }
    });
    let description = map.text("description");

    let mut variables: Vec<(String, String)> = Vec::new();
    if let Some(variable_map) = as_map(map.get("variables")) {
        for (key, value) in variable_map.entries() {
            variables.push((
                key.clone(),
                text(Some(value)).unwrap_or_else(|| yaml_text(value)),
            ));
        }
    }

    let mut steps: Vec<FlowStep> = Vec::new();
    for (index, raw_step) in as_list(map.get("steps")).into_iter().enumerate() {
        let Some(step_map) = as_map(Some(raw_step)) else {
            steps.push(FlowStep {
                kind: String::new(),
                name: format!("步骤 {}", index + 1),
                args: vec![("__invalid__".to_string(), Value::Bool(true))],
            });
            continue;
        };
        let kind = step_map.text("type").unwrap_or_default();
        let name = step_map
            .text("name")
            .unwrap_or_else(|| default_step_name(&kind, index));
        let args = step_map
            .entries()
            .iter()
            .filter(|(key, _)| key != "type" && key != "name")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        steps.push(FlowStep { kind, name, args });
    }

    let config = FlowConfig {
        id: id.to_string(),
        name,
        description,
        variables,
        steps,
        file_path: file_path.map(Path::to_path_buf),
        builtin,
        issues: Vec::new(),
    };
    let issues = validate(&config, Some(&map));
    FlowConfig { issues, ..config }
}

fn default_step_name(kind: &str, index: usize) -> String {
    let label = match kind {
        "download" => "下载",
        "extract" => "解压",
        "run" => "执行命令",
        "path" => "配置 PATH",
        "env" => "配置环境变量",
        "mkdir" => "创建目录",
        "copy" => "复制",
        "delete" => "删除",
        _ => "步骤",
    };
    format!("{label} {}", index + 1)
}

fn yaml_text(value: &Value) -> String {
    serde_norway::to_string(value)
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

/// 支持的步骤类型。
pub const SUPPORTED_TYPES: [&str; 8] = [
    "download",
    "extract",
    "run",
    "path",
    "env",
    "mkdir",
    "copy",
    "delete",
];

/// 各步骤的必填字段。
fn required_args(kind: &str) -> &'static [&'static str] {
    match kind {
        "download" => &["url", "dest"],
        "extract" => &["archive", "dest"],
        "run" => &["command"],
        "path" => &["action", "path"],
        "env" => &["key"],
        "mkdir" => &["path"],
        "copy" => &["from", "to"],
        "delete" => &["path"],
        _ => &[],
    }
}

/// 流程结构校验。
pub fn validate(config: &FlowConfig, raw: Option<&Map>) -> Vec<FlowIssue> {
    let mut issues: Vec<FlowIssue> = Vec::new();

    if let Some(raw) = raw {
        match raw.get("schema") {
            None => issues.push(FlowIssue::error("缺少 schema 字段，应为 schema: 1")),
            Some(Value::Number(number)) if number.as_i64() == Some(1) => {}
            Some(value) => {
                let text = text(Some(value)).unwrap_or_default();
                if text != "1" {
                    issues.push(FlowIssue::error(format!(
                        "不支持的 schema 版本：{text}（当前支持 1）"
                    )));
                }
            }
        }
    }

    if config.name.trim().is_empty() {
        issues.push(FlowIssue::error("流程名称不能为空"));
    }
    if config.steps.is_empty() {
        issues.push(FlowIssue::error("steps 不能为空"));
    }

    let builtin = builtin_variables();
    let mut known: Vec<String> = builtin.iter().map(|(name, _)| name.clone()).collect();
    known.extend(config.variables.iter().map(|(name, _)| name.clone()));
    let mut values: Vec<(String, String)> = builtin;
    values.extend(config.variables.clone());

    let mut reported: Vec<String> = Vec::new();

    for (key, value) in &config.variables {
        if !is_valid_variable_name(key) {
            issues.push(FlowIssue::error(format!(
                "变量名不合法：{key}（仅支持字母、数字、下划线）"
            )));
        }
        check_variables(value, None, &known, &mut reported, &mut issues);
    }

    for (index, step) in config.steps.iter().enumerate() {
        let step_index = index + 1;
        if step.get_bool("__invalid__", false) {
            issues.push(FlowIssue::at(
                format!("第 {step_index} 个步骤格式错误，必须是键值映射"),
                step_index,
            ));
            continue;
        }
        if step.kind.is_empty() {
            issues.push(FlowIssue::at(
                format!("第 {step_index} 个步骤缺少 type"),
                step_index,
            ));
            continue;
        }
        if !SUPPORTED_TYPES.contains(&step.kind.as_str()) {
            issues.push(FlowIssue::at(
                format!("第 {step_index} 个步骤类型不受支持：{}", step.kind),
                step_index,
            ));
            continue;
        }

        for key in required_args(&step.kind) {
            let missing = match step.arg(key) {
                None | Some(Value::Null) => true,
                Some(Value::String(value)) => value.trim().is_empty(),
                Some(_) => false,
            };
            if missing {
                issues.push(FlowIssue::at(
                    format!("步骤「{}」缺少必填字段 {key}", step.name),
                    step_index,
                ));
            }
        }

        for (_, value) in &step.args {
            for item in collect_strings(value) {
                check_variables(&item, Some(step_index), &known, &mut reported, &mut issues);
            }
        }

        if step.kind == "download" {
            if let Some(url) = step.get_string("url") {
                let resolved = expand_known(&url, &values);
                if !resolved.contains("${") {
                    let lower = resolved.to_lowercase();
                    if !lower.starts_with("http://") && !lower.starts_with("https://") {
                        issues.push(FlowIssue::at(
                            format!("步骤「{}」的 url 必须是 http/https 地址", step.name),
                            step_index,
                        ));
                    }
                }
            }
        }

        if step.kind == "path" {
            if let Some(action) = step.get_string("action") {
                if action != "add" && action != "remove" {
                    issues.push(FlowIssue::at(
                        format!("步骤「{}」的 action 只能是 add 或 remove", step.name),
                        step_index,
                    ));
                }
            }
        }

        if let Some(scope) = step.get_string("scope") {
            if scope != "user" && scope != "system" {
                issues.push(FlowIssue::at(
                    format!("步骤「{}」的 scope 只能是 user 或 system", step.name),
                    step_index,
                ));
            }
        }

        if step.kind == "run" {
            if let Some(value) = step.arg("args") {
                if !matches!(value, Value::Sequence(_)) {
                    issues.push(FlowIssue::at(
                        format!("步骤「{}」的 args 必须是数组", step.name),
                        step_index,
                    ));
                }
            }
            if let Some(value) = step.arg("timeout") {
                let numeric = match value {
                    Value::Number(_) => true,
                    other => text(Some(other))
                        .and_then(|text| text.parse::<f64>().ok())
                        .is_some(),
                };
                if !numeric {
                    issues.push(FlowIssue::at(
                        format!("步骤「{}」的 timeout 必须是数字（秒）", step.name),
                        step_index,
                    ));
                }
            }
        }
    }

    issues
}

fn is_valid_variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

fn variable_names(input: &str) -> Vec<String> {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN
        .get_or_init(|| regex::Regex::new(r"\$\{([^}]+)\}").expect("流程变量正则无效"));
    pattern
        .captures_iter(input)
        .map(|captures| captures[1].trim().to_string())
        .collect()
}

fn check_variables(
    input: &str,
    step_index: Option<usize>,
    known: &[String],
    reported: &mut Vec<String>,
    issues: &mut Vec<FlowIssue>,
) {
    for name in variable_names(input) {
        if known.iter().any(|item| item == &name) || reported.contains(&name) {
            continue;
        }
        reported.push(name.clone());
        let message = format!("引用了未定义的变量：{name}");
        issues.push(match step_index {
            Some(index) => FlowIssue::at(message, index),
            None => FlowIssue::error(message),
        });
    }
}

/// 尽最大可能展开已知变量，未知变量保持原样。
fn expand_known(input: &str, variables: &[(String, String)]) -> String {
    let mut current = input.to_string();
    for _ in 0..5 {
        let next = expand_dollar(&current, variables);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn expand_dollar(input: &str, variables: &[(String, String)]) -> String {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN
        .get_or_init(|| regex::Regex::new(r"\$\{([^}]+)\}").expect("流程变量正则无效"));
    pattern
        .replace_all(input, |captures: &regex::Captures<'_>| {
            let name = captures[1].trim();
            match variables
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
            {
                Some(value) => value,
                None => captures[0].to_string(),
            }
        })
        .into_owned()
}

fn collect_strings(value: &Value) -> Vec<String> {
    match value {
        Value::String(text) => vec![text.clone()],
        Value::Sequence(items) => items.iter().flat_map(collect_strings).collect(),
        Value::Mapping(mapping) => mapping
            .values()
            .flat_map(|item| collect_strings(item))
            .collect(),
        Value::Tagged(tagged) => collect_strings(&tagged.value),
        _ => Vec::new(),
    }
}

/// 内置流程样例（与 Flutter 版一致）。
pub fn builtin_flows() -> Vec<FlowConfig> {
    const SAMPLES: [(&str, &str); 3] = [
        (
            "builtin:npm-mirror",
            r#"schema: 1
name: npm 镜像配置（示例）
description: 将 NPM_CONFIG_REGISTRY 指向 npmmirror，并验证 npm 当前源。
variables:
  npmRegistry: https://registry.npmmirror.com
steps:
  - name: 写入镜像环境变量
    type: env
    key: NPM_CONFIG_REGISTRY
    value: ${npmRegistry}
    scope: user
  - name: 验证 npm 源
    type: run
    command: npm
    args: [config, get, registry]
    allowFailure: true
"#,
        ),
        (
            "builtin:vscode-language-pack",
            r#"schema: 1
name: VS Code 中文语言包（示例）
description: 使用 code 命令行安装中文语言包扩展。
steps:
  - name: 安装中文语言包
    type: run
    command: code
    args: [--install-extension, ms-ceintl.vscode-language-pack-zh-hans, --force]
    allowFailure: true
    timeout: 300
"#,
        ),
        (
            "builtin:node-portable",
            r#"schema: 1
name: Node.js 便携安装（示例）
description: 演示下载、解压、PATH 与验证的完整流程（安装到演示目录，不影响受管安装）。
variables:
  version: "22.18.0"
  mirror: https://npmmirror.com/mirrors/node
  installDir: ${TOOLCHAINS}/flow-node
steps:
  - name: 下载 Node.js 压缩包
    type: download
    url: ${mirror}/v${version}/node-v${version}-win-x64.zip
    dest: ${TEMP}/node-v${version}.zip
  - name: 解压到演示目录
    type: extract
    archive: ${TEMP}/node-v${version}.zip
    dest: ${installDir}
  - name: 加入用户 PATH
    type: path
    action: add
    path: ${installDir}/node-v${version}-win-x64
    scope: user
  - name: 验证 node 版本
    type: run
    command: node
    args: [--version]
"#,
        ),
    ];

    SAMPLES
        .into_iter()
        .map(|(id, content)| parse(content, id, None, true))
        .collect()
}

/// 读取内置样例与流程目录中的自定义流程（按文件名排序）。
pub fn load_flows(directory: &Path) -> Vec<FlowConfig> {
    let mut flows = builtin_flows();
    let Ok(entries) = std::fs::read_dir(directory) else {
        return flows;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|value| value.to_str())
                    .map(|value| {
                        value.eq_ignore_ascii_case("yaml") || value.eq_ignore_ascii_case("yml")
                    })
                    .unwrap_or(false)
        })
        .collect();
    files.sort_by_key(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    });

    for path in files {
        let id = path.display().to_string();
        let name = path
            .file_name()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_default();
        match std::fs::read_to_string(&path) {
            Ok(content) => flows.push(parse(&content, &id, Some(&path), false)),
            Err(error) => flows.push(FlowConfig {
                id,
                name,
                description: None,
                variables: Vec::new(),
                steps: Vec::new(),
                file_path: Some(path),
                builtin: false,
                issues: vec![FlowIssue::error(format!("读取失败：{error}"))],
            }),
        }
    }
    flows
}

/// 导入流程文件：校验通过后复制到流程目录，返回新流程。
pub fn import_flow(source: &Path, directory: &Path) -> Result<FlowConfig, String> {
    let content = std::fs::read_to_string(source).map_err(|error| format!("读取失败：{error}"))?;
    let parsed = parse(&content, &source.display().to_string(), Some(source), false);
    if parsed.has_errors() {
        let details: Vec<&str> = parsed
            .issues
            .iter()
            .filter(|issue| issue.is_error)
            .map(|issue| issue.message.as_str())
            .collect();
        return Err(format!("流程文件校验失败：\n{}", details.join("\n")));
    }

    std::fs::create_dir_all(directory).map_err(|error| format!("创建流程目录失败：{error}"))?;
    let target = unique_target(directory, &parsed.name);
    std::fs::copy(source, &target).map_err(|error| format!("复制流程文件失败：{error}"))?;
    Ok(parse(
        &content,
        &target.display().to_string(),
        Some(&target),
        false,
    ))
}

/// 删除用户流程文件；内置样例不可删除。
pub fn delete_flow(flow: &FlowConfig) -> Result<(), String> {
    if flow.builtin {
        return Err("内置示例不可删除".to_string());
    }
    let Some(path) = flow.file_path.as_ref() else {
        return Ok(());
    };
    if path.exists() {
        std::fs::remove_file(path).map_err(|error| format!("删除失败：{error}"))?;
    }
    Ok(())
}

fn unique_target(directory: &Path, name: &str) -> PathBuf {
    let sanitized: String = name
        .chars()
        .map(|character| {
            if matches!(character, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '-'
            } else if character.is_whitespace() {
                '-'
            } else {
                character
            }
        })
        .collect();
    let base = {
        let trimmed = sanitized.trim_matches('-');
        if trimmed.is_empty() {
            "flow".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let mut candidate = directory.join(format!("{base}.yaml"));
    let mut index = 1;
    while candidate.exists() {
        candidate = directory.join(format!("{base}_{index}.yaml"));
        index += 1;
    }
    candidate
}

/// 执行 YAML 流程。
pub struct FlowEngine<'a> {
    downloads: &'a DownloadClient,
    tools: &'a [ToolDefinition],
}

impl<'a> FlowEngine<'a> {
    pub fn new(downloads: &'a DownloadClient, tools: &'a [ToolDefinition]) -> Self {
        Self { downloads, tools }
    }

    pub async fn run(&self, flow: &FlowConfig, context: &TaskContext) -> Result<(), TaskError> {
        if flow.has_errors() {
            return Err(TaskError::failed(format!(
                "流程校验失败：{}",
                flow.error_text()
            )));
        }

        let mut variables = builtin_variables();
        variables.extend(flow.variables.clone());
        let runtime_environment = env::build_environment(&self.managed_bin_dirs());

        context.log(format!(
            "运行流程「{}」，共 {} 个步骤",
            flow.name,
            flow.steps.len()
        ));
        let total = flow.steps.len().max(1) as f64;
        for (index, step) in flow.steps.iter().enumerate() {
            context.check_canceled()?;
            let base = index as f64 / total;
            let span = 1.0 / total;
            context.progress(
                Some(base),
                Some(&format!(
                    "步骤 {}/{}：{}",
                    index + 1,
                    flow.steps.len(),
                    step.name
                )),
            );
            context.log(format!(
                "▶ [{}] {}（{}）",
                index + 1,
                step.name,
                step.kind
            ));

            match self
                .run_step(step, &variables, &runtime_environment, context, base, span)
                .await
            {
                Ok(()) => {}
                Err(error) if error.canceled => return Err(error),
                Err(error) => {
                    context.error(format!("步骤「{}」失败：{}", step.name, error));
                    return Err(error);
                }
            }
        }

        context.progress(Some(1.0), Some("流程执行完成"));
        context.success(format!("流程「{}」执行完成", flow.name));
        Ok(())
    }

    async fn run_step(
        &self,
        step: &FlowStep,
        variables: &[(String, String)],
        runtime_environment: &[(String, String)],
        context: &TaskContext,
        base: f64,
        span: f64,
    ) -> Result<(), TaskError> {
        match step.kind.as_str() {
            "download" => {
                let url = resolve(step.get_string("url").unwrap_or_default().as_str(), variables)?;
                let destination = path_utils::normalize(&resolve(
                    step.get_string("dest").unwrap_or_default().as_str(),
                    variables,
                )?);
                if let Some(parent) = Path::new(&destination).parent() {
                    std::fs::create_dir_all(parent)?;
                }
                context.log(format!("下载 {url} → {destination}"));
                let progress_context = context.clone();
                let reporter = Arc::new(move |received: u64, total: Option<u64>| {
                    let fraction = match total.filter(|value| *value > 0) {
                        Some(total) => received as f64 / total as f64,
                        None => 0.0,
                    };
                    progress_context.progress(
                        Some(base + span * fraction),
                        Some(&format!(
                            "下载中 {}",
                            crate::install::format_bytes(received)
                        )),
                    );
                });
                self.downloads
                    .download(
                        &url,
                        Path::new(&destination),
                        Some(reporter),
                        Some(context.cancel_flag()),
                        Duration::from_secs(1800),
                    )
                    .await
                    .map_err(TaskError::from)?;
                context.success(format!("已下载 {destination}"));
                Ok(())
            }
            "extract" => {
                let source = path_utils::normalize(&resolve(
                    step.get_string("archive").unwrap_or_default().as_str(),
                    variables,
                )?);
                let destination = path_utils::normalize(&resolve(
                    step.get_string("dest").unwrap_or_default().as_str(),
                    variables,
                )?);
                context.log(format!("解压 {source} → {destination}"));
                let root = archive::extract(Path::new(&source), Path::new(&destination))?;
                context.success(format!("解压完成：{}", root.display()));
                Ok(())
            }
            "run" => {
                let command = resolve(
                    step.get_string("command").unwrap_or_default().as_str(),
                    variables,
                )?;
                let mut args = Vec::new();
                for argument in step.get_string_list("args") {
                    args.push(resolve(&argument, variables)?);
                }
                let cwd = match step.get_string("cwd") {
                    Some(value) => Some(PathBuf::from(path_utils::normalize(&resolve(
                        &value, variables,
                    )?))),
                    None => None,
                };
                let timeout = Duration::from_secs(
                    step.get_number("timeout").unwrap_or(600.0).max(1.0) as u64,
                );
                let allow_failure = step.get_bool("allowFailure", false);
                context.log(format!("执行：{command} {}", args.join(" ")));

                let mut request = ProcessRequest::new(&command)
                    .args(args)
                    .timeout(timeout);
                request.cwd = cwd;
                request.extra_env = runtime_environment.to_vec();
                request.run_in_shell = true;
                request.is_canceled = Some(context.cancel_flag());
                let output = process::run(request).await;
                context.check_canceled()?;

                let combined = output.combined();
                if !combined.is_empty() {
                    let preview: String = combined.chars().take(1600).collect();
                    if combined.chars().count() > 1600 {
                        context.log(format!("{preview}\n…"));
                    } else {
                        context.log(preview);
                    }
                }
                if !output.ok() {
                    let message = format!("命令退出码 {}", output.exit_code);
                    if allow_failure {
                        context.warning(format!("{message}（allowFailure=true，继续执行）"));
                    } else {
                        return Err(TaskError::failed(message));
                    }
                } else {
                    context.success("命令执行成功");
                }
                Ok(())
            }
            "path" => {
                let action = step.get_string("action").unwrap_or_else(|| "add".to_string());
                let target = path_utils::normalize(&resolve(
                    step.get_string("path").unwrap_or_default().as_str(),
                    variables,
                )?);
                let scope = scope_of(step.get_string("scope").as_deref());
                if scope == crate::models::InstallScope::System {
                    context.log(format!(
                        "{} PATH 修改将请求管理员权限",
                        scope.label()
                    ));
                }
                if action == "add" {
                    env::add_to_path(&[target.clone()], scope).await?;
                    context.success(format!("已加入 {} PATH：{target}", scope.label()));
                } else {
                    env::remove_from_path(|entry| path_utils::equals(entry, &target), scope).await?;
                    context.success(format!("已从 {} PATH 移除：{target}", scope.label()));
                }
                Ok(())
            }
            "env" => {
                let name = resolve(
                    step.get_string("key").unwrap_or_default().as_str(),
                    variables,
                )?;
                let scope = scope_of(step.get_string("scope").as_deref());
                if step.contains("value") {
                    let value = resolve(
                        step.get_string("value").unwrap_or_default().as_str(),
                        variables,
                    )?;
                    env::set_variable(&name, &value, scope).await?;
                    context.success(format!(
                        "已设置 {} 环境变量 {name}={value}",
                        scope.label()
                    ));
                } else {
                    env::remove_variable(&name, scope).await?;
                    context.success(format!("已删除 {} 环境变量 {name}", scope.label()));
                }
                Ok(())
            }
            "mkdir" => {
                let target = path_utils::normalize(&resolve(
                    step.get_string("path").unwrap_or_default().as_str(),
                    variables,
                )?);
                std::fs::create_dir_all(&target)?;
                context.success(format!("已创建目录 {target}"));
                Ok(())
            }
            "copy" => {
                let from = path_utils::normalize(&resolve(
                    step.get_string("from").unwrap_or_default().as_str(),
                    variables,
                )?);
                let to = path_utils::normalize(&resolve(
                    step.get_string("to").unwrap_or_default().as_str(),
                    variables,
                )?);
                copy_entity(Path::new(&from), Path::new(&to))?;
                context.success(format!("已复制 {from} → {to}"));
                Ok(())
            }
            "delete" => {
                let target = path_utils::normalize(&resolve(
                    step.get_string("path").unwrap_or_default().as_str(),
                    variables,
                )?);
                let path = Path::new(&target);
                if path.is_dir() {
                    std::fs::remove_dir_all(path)?;
                    context.success(format!("已删除目录 {target}"));
                } else if path.is_file() {
                    std::fs::remove_file(path)?;
                    context.success(format!("已删除文件 {target}"));
                } else {
                    context.warning(format!("路径不存在，跳过删除：{target}"));
                }
                Ok(())
            }
            other => Err(TaskError::failed(format!("不支持的步骤类型：{other}"))),
        }
    }

    fn managed_bin_dirs(&self) -> Vec<String> {
        let mut result: Vec<String> = Vec::new();
        for tool in self.tools {
            let current = DataPaths::tool_current_dir(&tool.id);
            if !current.exists() {
                continue;
            }
            let bin = if tool.managed_bin_relative.is_empty() {
                current
            } else {
                current.join(&tool.managed_bin_relative)
            };
            let text = bin.display().to_string();
            if !result.iter().any(|item| path_utils::equals(item, &text)) {
                result.push(text);
            }
        }
        result
    }
}

fn scope_of(value: Option<&str>) -> crate::models::InstallScope {
    match value {
        Some("system") => crate::models::InstallScope::System,
        _ => crate::models::InstallScope::User,
    }
}

fn resolve(input: &str, variables: &[(String, String)]) -> Result<String, TaskError> {
    let mut current = input.to_string();
    for _ in 0..10 {
        let mut missing: Option<String> = None;
        let expanded = expand_dollar_strict(&current, variables, &mut missing);
        if let Some(name) = missing {
            return Err(TaskError::failed(format!("未定义的变量：{name}")));
        }
        if expanded == current {
            return Ok(expanded);
        }
        current = expanded;
    }
    Err(TaskError::failed(format!(
        "变量展开层级过深，可能存在循环引用：{input}"
    )))
}

fn expand_dollar_strict(
    input: &str,
    variables: &[(String, String)],
    missing: &mut Option<String>,
) -> String {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN
        .get_or_init(|| regex::Regex::new(r"\$\{([^}]+)\}").expect("流程变量正则无效"));
    pattern
        .replace_all(input, |captures: &regex::Captures<'_>| {
            let name = captures[1].trim();
            match variables
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
            {
                Some(value) => value,
                None => {
                    if missing.is_none() {
                        *missing = Some(name.to_string());
                    }
                    captures[0].to_string()
                }
            }
        })
        .into_owned()
}

fn copy_entity(from: &Path, to: &Path) -> Result<(), TaskError> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)?.flatten() {
            let name = entry.file_name();
            copy_entity(&entry.path(), &to.join(name))?;
        }
        return Ok(());
    }
    if from.is_file() {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(from, to)?;
        return Ok(());
    }
    Err(TaskError::failed(format!(
        "源路径不存在：{}",
        from.display()
    )))
}
