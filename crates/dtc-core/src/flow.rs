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
use crate::yaml::{Map, as_list, as_map, bool_value, int_value, string_map, text};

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

/// 步骤执行条件：路径存在性与变量值比较。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowCondition {
    /// 路径存在（`exists: true`，默认）或不存在（`exists: false`）。
    Path { path: String, exists: bool },
    /// 变量值等于 / 不等于给定值（`equals` / `notEquals`）。
    Variable {
        name: String,
        equals: String,
        negate: bool,
    },
    /// 全部子条件成立（`all`，逻辑与）。
    All(Vec<FlowCondition>),
    /// 任一子条件成立（`any`，逻辑或）。
    Any(Vec<FlowCondition>),
    /// 子条件取反（`not`，逻辑非）。
    Not(Box<FlowCondition>),
}

impl FlowCondition {
    /// 展开变量后的中文描述（无法解析的变量保持原样）。
    pub fn resolved_label(&self, variables: &[(String, String)]) -> String {
        match self {
            Self::Path { path, exists } => {
                let path = expand_known(path, variables);
                if *exists {
                    format!("路径存在：{path}")
                } else {
                    format!("路径不存在：{path}")
                }
            }
            Self::Variable {
                name,
                equals,
                negate,
            } => format!(
                "变量 {name} {} {}",
                if *negate { "≠" } else { "=" },
                expand_known(equals, variables)
            ),
            Self::All(items) => format!("（{}）", join_labels(items, " 且 ", variables)),
            Self::Any(items) => format!("（{}）", join_labels(items, " 或 ", variables)),
            Self::Not(item) => format!("非{}", item.resolved_label(variables)),
        }
    }
}

fn join_labels(items: &[FlowCondition], separator: &str, variables: &[(String, String)]) -> String {
    items
        .iter()
        .map(|item| item.resolved_label(variables))
        .collect::<Vec<_>>()
        .join(separator)
}

/// `when` 条件支持的最大嵌套层级。
const MAX_CONDITION_DEPTH: usize = 4;

/// 解析单个条件节点（叶子条件或 `all` / `any` 组合）。
fn parse_condition(value: &Value) -> Option<FlowCondition> {
    let map = as_map(Some(value))?;
    if let Some(child) = map.get("not") {
        return parse_condition(child).map(|condition| FlowCondition::Not(Box::new(condition)));
    }
    if let Some(children) = map.get("all") {
        return Some(FlowCondition::All(parse_condition_list(children)?));
    }
    if let Some(children) = map.get("any") {
        return Some(FlowCondition::Any(parse_condition_list(children)?));
    }
    if let Some(path) = map.text_non_empty("path") {
        return Some(FlowCondition::Path {
            path,
            exists: bool_value(map.get("exists")).unwrap_or(true),
        });
    }
    let name = map.text_non_empty("variable")?;
    if let Some(equals) = map.text("equals") {
        Some(FlowCondition::Variable {
            name,
            equals,
            negate: false,
        })
    } else {
        map.text("notEquals").map(|equals| FlowCondition::Variable {
            name,
            equals,
            negate: true,
        })
    }
}

fn parse_condition_list(value: &Value) -> Option<Vec<FlowCondition>> {
    let items = as_list(Some(value));
    if items.is_empty() {
        return None;
    }
    items.iter().map(|item| parse_condition(item)).collect()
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

    /// 步骤执行条件；未配置 `when` 或结构非法时返回 None。
    pub fn condition(&self) -> Option<FlowCondition> {
        parse_condition(self.arg("when")?)
    }

    /// 失败后的重试次数（最多 10 次）。
    pub fn retries(&self) -> u32 {
        int_value(self.arg("retries")).unwrap_or(0).clamp(0, 10) as u32
    }

    /// 首次重试的等待秒数（`retryDelay`，默认 1 秒，最多 60 秒）。
    pub fn retry_delay(&self) -> Duration {
        let seconds = self
            .get_number("retryDelay")
            .filter(|value| *value > 0.0)
            .unwrap_or(1.0)
            .min(60.0);
        Duration::from_secs_f64(seconds)
    }

    /// 详情页展示的步骤摘要。
    pub fn summary(&self) -> String {
        match self.kind.as_str() {
            "download" => format!(
                "{} → {}",
                self.get_string("url").unwrap_or_default(),
                self.get_string("dest").unwrap_or_default()
            ),
            "http" => format!(
                "{} {}",
                self.get_string("method")
                    .map(|method| method.to_uppercase())
                    .unwrap_or_else(|| "GET".to_string()),
                self.get_string("url").unwrap_or_default()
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
    /// 运行时需要用户交互输入的变量定义。
    pub inputs: Vec<FlowInput>,
    pub steps: Vec<FlowStep>,
    pub file_path: Option<PathBuf>,
    pub builtin: bool,
    pub issues: Vec<FlowIssue>,
}

/// 需要用户运行时输入的流程变量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowInput {
    pub name: String,
    pub label: String,
    pub default_value: String,
    pub placeholder: String,
    pub required: bool,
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
        (
            "DOWNLOADS".to_string(),
            path_text(DataPaths::downloads_dir()),
        ),
        ("FLOWS".to_string(), path_text(DataPaths::flows_dir())),
    ]
}

fn path_text(path: PathBuf) -> String {
    path.display().to_string()
}

/// 流程的初始变量：内置变量 → 静态 `variables` → 交互输入默认值 → 运行时覆盖。
pub fn initial_variables(
    flow: &FlowConfig,
    overrides: &[(String, String)],
) -> Vec<(String, String)> {
    let mut variables = builtin_variables();
    variables.extend(flow.variables.clone());
    variables.extend(
        flow.inputs
            .iter()
            .map(|input| (input.name.clone(), input.default_value.clone())),
    );
    variables.extend(overrides.iter().cloned());
    variables
}

/// 将 YAML 文本解析为流程配置（宽松解析，校验单独执行）。
pub fn parse(content: &str, id: &str, file_path: Option<&Path>, builtin: bool) -> FlowConfig {
    let raw: Value = match serde_norway::from_str(content) {
        Ok(value) => value,
        Err(error) => {
            return FlowConfig {
                id: id.to_string(),
                name: "YAML 解析失败".to_string(),
                description: None,
                variables: Vec::new(),
                inputs: Vec::new(),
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
            inputs: Vec::new(),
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

    let mut inputs: Vec<FlowInput> = Vec::new();
    for raw_input in as_list(map.get("inputs")) {
        let Some(item) = as_map(Some(raw_input)) else {
            inputs.push(FlowInput {
                name: String::new(),
                label: "输入项格式错误".to_string(),
                default_value: String::new(),
                placeholder: String::new(),
                required: false,
            });
            continue;
        };
        let name = item.text_non_empty("name").unwrap_or_default();
        let label = item
            .text("label")
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| name.clone());
        inputs.push(FlowInput {
            name,
            label,
            default_value: text(item.get("default")).unwrap_or_default(),
            placeholder: text(item.get("placeholder")).unwrap_or_default(),
            required: bool_value(item.get("required")).unwrap_or(false),
        });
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
        inputs,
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
        "http" => "HTTP 请求",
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
pub const SUPPORTED_TYPES: [&str; 9] = [
    "download", "http", "extract", "run", "path", "env", "mkdir", "copy", "delete",
];

/// `http` 步骤支持的请求方法。
pub const HTTP_METHODS: [&str; 6] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];

/// 各步骤的必填字段。
fn required_args(kind: &str) -> &'static [&'static str] {
    match kind {
        "download" => &["url", "dest"],
        "http" => &["url"],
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

    let mut input_names: Vec<String> = Vec::new();
    for input in &config.inputs {
        if !is_valid_variable_name(&input.name) {
            issues.push(FlowIssue::error(format!(
                "输入变量名不合法：{}（仅支持字母、数字、下划线，且不能以数字开头）",
                input.name
            )));
            continue;
        }
        if input_names.iter().any(|name| name == &input.name) {
            issues.push(FlowIssue::error(format!(
                "输入变量重复定义：{}",
                input.name
            )));
            continue;
        }
        input_names.push(input.name.clone());
        known.push(input.name.clone());
        values.push((input.name.clone(), input.default_value.clone()));
    }

    let mut reported: Vec<String> = Vec::new();

    for (key, value) in &config.variables {
        if !is_valid_variable_name(key) {
            issues.push(FlowIssue::error(format!(
                "变量名不合法：{key}（仅支持字母、数字、下划线）"
            )));
        }
        check_variables(value, None, &known, &mut reported, &mut issues);
    }
    for input in &config.inputs {
        check_variables(
            &input.default_value,
            None,
            &known,
            &mut reported,
            &mut issues,
        );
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

        if step.kind == "download" || step.kind == "http" {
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

        if step.kind == "http" {
            if let Some(method) = step.get_string("method") {
                if !HTTP_METHODS.contains(&method.to_uppercase().as_str()) {
                    issues.push(FlowIssue::at(
                        format!(
                            "步骤「{}」的 method 只能是 {}",
                            step.name,
                            HTTP_METHODS.join(" / ")
                        ),
                        step_index,
                    ));
                }
            }
            if let Some(value) = step.arg("headers") {
                if as_map(Some(value)).is_none() {
                    issues.push(FlowIssue::at(
                        format!("步骤「{}」的 headers 必须是键值映射", step.name),
                        step_index,
                    ));
                }
            }
            if let Some(value) = step.arg("expect") {
                let valid = as_list(Some(value)).iter().all(|item| {
                    text(Some(item))
                        .map(|item| expect_span(&item).is_some())
                        .unwrap_or(false)
                });
                if !valid {
                    issues.push(FlowIssue::at(
                        format!(
                            "步骤「{}」的 expect 必须是状态码（如 200）或范围（如 200-299）",
                            step.name
                        ),
                        step_index,
                    ));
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
        }

        if step.kind == "run" || step.kind == "http" {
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

        if let Some(value) = step.arg("retries") {
            if int_value(Some(value))
                .map(|value| value < 0)
                .unwrap_or(true)
            {
                issues.push(FlowIssue::at(
                    format!("步骤「{}」的 retries 必须是非负整数", step.name),
                    step_index,
                ));
            }
        }

        if let Some(value) = step.arg("retryDelay") {
            let numeric = match value {
                Value::Number(_) => true,
                other => text(Some(other))
                    .and_then(|text| text.parse::<f64>().ok())
                    .is_some(),
            };
            if !numeric {
                issues.push(FlowIssue::at(
                    format!("步骤「{}」的 retryDelay 必须是数字（秒）", step.name),
                    step_index,
                ));
            }
        }

        if let Some(value) = step.arg("when") {
            match as_map(Some(value)) {
                None => issues.push(FlowIssue::at(
                    format!("步骤「{}」的 when 必须是键值映射", step.name),
                    step_index,
                )),
                Some(condition) => {
                    validate_condition(&condition, &step.name, step_index, &known, 0, &mut issues)
                }
            }
        }
    }

    issues
}

/// 递归校验 `when` 条件：叶子条件（path / variable）或 `all` / `any` 组合。
fn validate_condition(
    condition: &Map,
    step_name: &str,
    step_index: usize,
    known: &[String],
    depth: usize,
    issues: &mut Vec<FlowIssue>,
) {
    if depth > MAX_CONDITION_DEPTH {
        issues.push(FlowIssue::at(
            format!("步骤「{step_name}」的 when 嵌套层级过深（最多 {MAX_CONDITION_DEPTH} 层）"),
            step_index,
        ));
        return;
    }

    let has_path = condition.text_non_empty("path").is_some();
    let has_variable = condition.text_non_empty("variable").is_some();
    let has_all = condition.contains("all");
    let has_any = condition.contains("any");
    let has_not = condition.contains("not");
    let leaf = has_path || has_variable;
    let group = has_all || has_any || has_not;

    if has_path && has_variable {
        issues.push(FlowIssue::at(
            format!("步骤「{step_name}」的 when 不能同时设置 path 与 variable"),
            step_index,
        ));
    }
    if leaf && group {
        let combinations = if has_not { "not" } else { "all / any" };
        issues.push(FlowIssue::at(
            format!("步骤「{step_name}」的 when 不能与 {combinations} 组合同时使用"),
            step_index,
        ));
    }
    if has_all && has_any {
        issues.push(FlowIssue::at(
            format!("步骤「{step_name}」的 when 不能同时使用 all 与 any"),
            step_index,
        ));
    }
    if has_not && (has_all || has_any) {
        issues.push(FlowIssue::at(
            format!("步骤「{step_name}」的 when 不能同时使用 not 与 all / any"),
            step_index,
        ));
    }
    if !leaf && !group {
        issues.push(FlowIssue::at(
            format!("步骤「{step_name}」的 when 需要 path 或 variable（或 all / any / not 组合）"),
            step_index,
        ));
    }

    if has_path {
        if let Some(value) = condition.get("exists") {
            if bool_value(Some(value)).is_none() {
                issues.push(FlowIssue::at(
                    format!("步骤「{step_name}」的 when.exists 必须是 true 或 false"),
                    step_index,
                ));
            }
        }
    }
    if has_variable {
        let name = condition.text_non_empty("variable").unwrap_or_default();
        if condition.text("equals").is_none() && condition.text("notEquals").is_none() {
            issues.push(FlowIssue::at(
                format!("步骤「{step_name}」的 when 需要 equals 或 notEquals"),
                step_index,
            ));
        }
        if !known.iter().any(|item| item == &name) {
            issues.push(FlowIssue::at(
                format!("步骤「{step_name}」的 when.variable 引用了未定义的变量：{name}"),
                step_index,
            ));
        }
    }

    for key in ["all", "any"] {
        let Some(value) = condition.get(key) else {
            continue;
        };
        let Value::Sequence(items) = value else {
            issues.push(FlowIssue::at(
                format!("步骤「{step_name}」的 when.{key} 必须是数组"),
                step_index,
            ));
            continue;
        };
        if items.is_empty() {
            issues.push(FlowIssue::at(
                format!("步骤「{step_name}」的 when.{key} 至少需要一个条件"),
                step_index,
            ));
            continue;
        }
        for item in items {
            match as_map(Some(item)) {
                Some(child) => {
                    validate_condition(&child, step_name, step_index, known, depth + 1, issues)
                }
                None => issues.push(FlowIssue::at(
                    format!("步骤「{step_name}」的 when.{key} 的每一项必须是键值映射"),
                    step_index,
                )),
            }
        }
    }

    if let Some(value) = condition.get("not") {
        match as_map(Some(value)) {
            Some(child) => {
                validate_condition(&child, step_name, step_index, known, depth + 1, issues)
            }
            None => issues.push(FlowIssue::at(
                format!("步骤「{step_name}」的 when.not 必须是键值映射"),
                step_index,
            )),
        }
    }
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
    let pattern =
        PATTERN.get_or_init(|| regex::Regex::new(r"\$\{([^}]+)\}").expect("流程变量正则无效"));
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
    let pattern =
        PATTERN.get_or_init(|| regex::Regex::new(r"\$\{([^}]+)\}").expect("流程变量正则无效"));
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
        Value::Mapping(mapping) => mapping.values().flat_map(collect_strings).collect(),
        Value::Tagged(tagged) => collect_strings(&tagged.value),
        _ => Vec::new(),
    }
}

/// 预览中单个步骤的行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    /// 条件满足，运行时会执行。
    Run,
    /// 条件不满足，运行时会跳过。
    Skip,
    /// 变量或条件无法解析，运行时大概率失败。
    Failed,
}

/// dry-run 预览的单步结果。
#[derive(Debug, Clone)]
pub struct PlannedStep {
    pub index: usize,
    pub name: String,
    pub kind: String,
    pub summary: String,
    pub status: PlanStatus,
    pub note: String,
    /// 系统级 PATH / 环境变量修改，运行时需要 UAC 提权。
    pub elevated: bool,
}

/// dry-run 预览：解析变量、求值条件，但不产生任何副作用。
#[derive(Debug, Clone, Default)]
pub struct FlowPlan {
    pub steps: Vec<PlannedStep>,
    pub needs_elevation: bool,
    /// `run` 步骤解析后的命令，导入/运行前用于展示。
    pub commands: Vec<String>,
    pub error: Option<String>,
}

impl FlowPlan {
    /// 对话确认框与命令行共用的中文预览文本。
    pub fn preview_text(&self) -> String {
        let mut lines: Vec<String> = Vec::with_capacity(self.steps.len() * 2);
        for step in &self.steps {
            let marker = match step.status {
                PlanStatus::Run => "执行",
                PlanStatus::Skip => "跳过",
                PlanStatus::Failed => "异常",
            };
            let mut line = format!(
                "{}. [{}] {}（{}）",
                step.index + 1,
                marker,
                step.name,
                step.kind
            );
            if step.elevated {
                line.push_str(" · 需要管理员权限");
            }
            lines.push(line);
            if !step.summary.is_empty() {
                lines.push(format!("   {}", step.summary));
            }
            if !step.note.is_empty() {
                lines.push(format!("   {}", step.note));
            }
        }
        let mut text = lines.join("\n");
        if let Some(error) = &self.error {
            text.push_str(&format!("\n\n{error}"));
        }
        if !self.commands.is_empty() {
            text.push_str("\n\n将执行的命令：");
            for command in &self.commands {
                text.push_str(&format!("\n· {command}"));
            }
        }
        if self.needs_elevation {
            text.push_str("\n\n包含系统级修改，运行时将请求管理员权限（UAC）。");
        }
        text
    }
}

/// 生成流程 dry-run 预览：不下载、不执行命令、不修改系统。
pub fn plan(flow: &FlowConfig) -> FlowPlan {
    plan_with_variables(flow, &[])
}

/// 带交互输入值的流程预览。
pub fn plan_with_variables(flow: &FlowConfig, overrides: &[(String, String)]) -> FlowPlan {
    if flow.has_errors() {
        return FlowPlan {
            error: Some(format!("流程校验失败：{}", flow.error_text())),
            ..FlowPlan::default()
        };
    }

    let variables = initial_variables(flow, overrides);

    let mut result = FlowPlan::default();
    for (index, step) in flow.steps.iter().enumerate() {
        let (summary, unresolved) = plan_summary(step, &variables);
        let mut planned = PlannedStep {
            index,
            name: step.name.clone(),
            kind: step.kind.clone(),
            summary,
            status: PlanStatus::Run,
            note: String::new(),
            elevated: step_is_elevated(step),
        };
        if unresolved {
            planned.status = PlanStatus::Failed;
            planned.note = "存在无法解析的变量".to_string();
        }
        if let Some(condition) = step.condition() {
            match evaluate_condition(&condition, &variables) {
                Ok(true) => {
                    planned.note = format!("条件满足：{}", condition.resolved_label(&variables))
                }
                Ok(false) => {
                    planned.status = PlanStatus::Skip;
                    planned.note = format!("条件不满足：{}", condition.resolved_label(&variables));
                }
                Err(error) => {
                    planned.status = PlanStatus::Failed;
                    planned.note = error.message;
                }
            }
        }
        if planned.elevated {
            result.needs_elevation = true;
        }
        if step.kind == "run" {
            result.commands.push(planned.summary.clone());
        }
        result.steps.push(planned);
    }
    result
}

fn plan_summary(step: &FlowStep, variables: &[(String, String)]) -> (String, bool) {
    let resolved = FlowStep {
        kind: step.kind.clone(),
        name: step.name.clone(),
        args: step
            .args
            .iter()
            .map(|(key, value)| (key.clone(), expand_value(value, variables)))
            .collect(),
    };
    let summary = resolved.summary();
    let unresolved = summary.contains("${");
    (summary, unresolved)
}

fn expand_value(value: &Value, variables: &[(String, String)]) -> Value {
    match value {
        Value::String(text) => Value::String(expand_known(text, variables)),
        Value::Sequence(items) => Value::Sequence(
            items
                .iter()
                .map(|item| expand_value(item, variables))
                .collect(),
        ),
        Value::Mapping(mapping) => Value::Mapping(
            mapping
                .iter()
                .map(|(key, item)| (key.clone(), expand_value(item, variables)))
                .collect(),
        ),
        Value::Tagged(_) => value.clone(),
        other => other.clone(),
    }
}

fn step_is_elevated(step: &FlowStep) -> bool {
    matches!(step.kind.as_str(), "path" | "env")
        && step.get_string("scope").as_deref() == Some("system")
}

fn evaluate_condition(
    condition: &FlowCondition,
    variables: &[(String, String)],
) -> Result<bool, TaskError> {
    match condition {
        FlowCondition::Path { path, exists } => {
            let resolved = resolve(path, variables)?;
            let normalized = path_utils::normalize(&resolved);
            Ok(Path::new(&normalized).exists() == *exists)
        }
        FlowCondition::Variable {
            name,
            equals,
            negate,
        } => {
            let value = variables
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
                .ok_or_else(|| TaskError::failed(format!("未定义的变量：{name}")))?;
            let expected = resolve(equals, variables)?;
            let same = value.trim() == expected.trim();
            Ok(if *negate { !same } else { same })
        }
        FlowCondition::All(items) => {
            for item in items {
                if !evaluate_condition(item, variables)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        FlowCondition::Any(items) => {
            for item in items {
                if evaluate_condition(item, variables)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        FlowCondition::Not(item) => Ok(!evaluate_condition(item, variables)?),
    }
}

/// 解析期望状态码：`200` 或 `200-299`。
fn expect_span(value: &str) -> Option<(u16, u16)> {
    let value = value.trim();
    if let Some((low, high)) = value.split_once('-') {
        let low = low.trim().parse::<u16>().ok()?;
        let high = high.trim().parse::<u16>().ok()?;
        return (low <= high).then_some((low, high));
    }
    let code = value.parse::<u16>().ok()?;
    Some((code, code))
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
                inputs: Vec::new(),
                steps: Vec::new(),
                file_path: Some(path),
                builtin: false,
                issues: vec![FlowIssue::error(format!("读取失败：{error}"))],
            }),
        }
    }
    flows
}

/// 读取并校验流程文件，供导入前预览（不复制）。
pub fn read_flow(source: &Path) -> Result<FlowConfig, String> {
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
    Ok(parsed)
}

/// 把已校验的流程文件复制到流程目录，返回导入后的流程。
pub fn save_import(
    source: &Path,
    flow: &FlowConfig,
    directory: &Path,
) -> Result<FlowConfig, String> {
    std::fs::create_dir_all(directory).map_err(|error| format!("创建流程目录失败：{error}"))?;
    let target = unique_target(directory, &flow.name);
    std::fs::copy(source, &target).map_err(|error| format!("复制流程文件失败：{error}"))?;
    let content =
        std::fs::read_to_string(&target).map_err(|error| format!("读取导入文件失败：{error}"))?;
    Ok(parse(
        &content,
        &target.display().to_string(),
        Some(&target),
        false,
    ))
}

/// 导入流程文件：校验通过后复制到流程目录，返回新流程。
pub fn import_flow(source: &Path, directory: &Path) -> Result<FlowConfig, String> {
    let flow = read_flow(source)?;
    save_import(source, &flow, directory)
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
            if matches!(
                character,
                '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            ) || character.is_whitespace()
            {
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
        self.run_with_variables(flow, context, &[]).await
    }

    /// 带交互输入值的流程执行。
    pub async fn run_with_variables(
        &self,
        flow: &FlowConfig,
        context: &TaskContext,
        overrides: &[(String, String)],
    ) -> Result<(), TaskError> {
        if flow.has_errors() {
            return Err(TaskError::failed(format!(
                "流程校验失败：{}",
                flow.error_text()
            )));
        }

        let variables = initial_variables(flow, overrides);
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
            context.log(format!("▶ [{}] {}（{}）", index + 1, step.name, step.kind));

            if let Some(condition) = step.condition() {
                match evaluate_condition(&condition, &variables) {
                    Ok(true) => context.log(format!(
                        "条件满足：{}",
                        condition.resolved_label(&variables)
                    )),
                    Ok(false) => {
                        context.log(format!(
                            "跳过步骤「{}」：条件不满足（{}）",
                            step.name,
                            condition.resolved_label(&variables)
                        ));
                        continue;
                    }
                    Err(error) => {
                        context.error(format!("步骤「{}」的条件无法求值：{}", step.name, error));
                        return Err(error);
                    }
                }
            }

            let retries = step.retries();
            let mut attempt: u32 = 0;
            loop {
                match self
                    .run_step(step, &variables, &runtime_environment, context, base, span)
                    .await
                {
                    Ok(()) => break,
                    Err(error) if error.canceled => return Err(error),
                    Err(error) => {
                        if attempt >= retries {
                            context.error(format!("步骤「{}」失败：{}", step.name, error));
                            return Err(error);
                        }
                        attempt += 1;
                        context.warning(format!(
                            "步骤「{}」失败，第 {attempt} 次重试：{error}",
                            step.name
                        ));
                        sleep_with_cancel(retry_backoff(step.retry_delay(), attempt), context)
                            .await?;
                    }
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
                let url = resolve(
                    step.get_string("url").unwrap_or_default().as_str(),
                    variables,
                )?;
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
            "http" => {
                let url = resolve(
                    step.get_string("url").unwrap_or_default().as_str(),
                    variables,
                )?;
                let method = step
                    .get_string("method")
                    .unwrap_or_else(|| "GET".to_string())
                    .to_uppercase();
                let (raw_headers, invalid) = string_map(step.arg("headers"));
                if let Some(name) = invalid.first() {
                    return Err(TaskError::failed(format!("请求头 {name} 的取值必须是文本")));
                }
                let mut headers = Vec::with_capacity(raw_headers.len());
                for (name, value) in raw_headers {
                    headers.push((name, resolve(&value, variables)?));
                }
                let body = match step.get_string("body") {
                    Some(value) => Some(resolve(&value, variables)?),
                    None => None,
                };
                let destination = match step.get_string("dest") {
                    Some(value) => Some(path_utils::normalize(&resolve(&value, variables)?)),
                    None => None,
                };
                let timeout =
                    Duration::from_secs(step.get_number("timeout").unwrap_or(60.0).max(1.0) as u64);
                let allow_failure = step.get_bool("allowFailure", false);
                let expected = step.get_string_list("expect");

                context.log(format!("请求 {method} {url}"));
                let response = self
                    .downloads
                    .request(&url, &method, &headers, body.as_deref(), timeout)
                    .await
                    .map_err(TaskError::from)?;
                context.log(format!("响应状态码：{}", response.status));

                let expected_text = if expected.is_empty() {
                    "2xx".to_string()
                } else {
                    expected.join("、")
                };
                let matched = if expected.is_empty() {
                    (200..300).contains(&response.status)
                } else {
                    expected
                        .iter()
                        .filter_map(|item| expect_span(item))
                        .any(|(low, high)| response.status >= low && response.status <= high)
                };
                if !matched {
                    let message = format!(
                        "HTTP 状态码 {} 不在期望范围（{expected_text}）",
                        response.status
                    );
                    if allow_failure {
                        context.warning(format!("{message}（allowFailure=true，继续执行）"));
                    } else {
                        return Err(TaskError::failed(message));
                    }
                } else {
                    context.success("HTTP 请求成功");
                }

                match destination {
                    Some(destination) => {
                        if let Some(parent) = Path::new(&destination).parent() {
                            std::fs::create_dir_all(parent)?;
                        }
                        std::fs::write(&destination, &response.body)?;
                        context.success(format!("已保存响应到 {destination}"));
                    }
                    None => {
                        if !response.body.is_empty() {
                            let preview: String = String::from_utf8_lossy(&response.body)
                                .chars()
                                .take(800)
                                .collect();
                            context.log(preview);
                        }
                    }
                }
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

                let mut request = ProcessRequest::new(&command).args(args).timeout(timeout);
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
                let action = step
                    .get_string("action")
                    .unwrap_or_else(|| "add".to_string());
                let target = path_utils::normalize(&resolve(
                    step.get_string("path").unwrap_or_default().as_str(),
                    variables,
                )?);
                let scope = scope_of(step.get_string("scope").as_deref());
                if scope == crate::models::InstallScope::System {
                    context.log(format!("{} PATH 修改将请求管理员权限", scope.label()));
                }
                if action == "add" {
                    env::add_to_path(std::slice::from_ref(&target), scope).await?;
                    context.success(format!("已加入 {} PATH：{target}", scope.label()));
                } else {
                    env::remove_from_path(|entry| path_utils::equals(entry, &target), scope)
                        .await?;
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
                    context.success(format!("已设置 {} 环境变量 {name}={value}", scope.label()));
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

/// 第 `attempt` 次重试的等待时长：以 `retryDelay` 为基数指数增长，单次最长 30 秒。
fn retry_backoff(base: Duration, attempt: u32) -> Duration {
    let factor = 2_u32.saturating_pow(attempt.saturating_sub(1).min(5));
    base.saturating_mul(factor).min(Duration::from_secs(30))
}

/// 分段等待退避时长，期间保持对取消操作的响应。
async fn sleep_with_cancel(duration: Duration, context: &TaskContext) -> Result<(), TaskError> {
    const STEP: Duration = Duration::from_millis(100);
    let mut waited = Duration::ZERO;
    while waited < duration {
        context.check_canceled()?;
        tokio::time::sleep(STEP).await;
        waited += STEP;
    }
    Ok(())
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
    let pattern =
        PATTERN.get_or_init(|| regex::Regex::new(r"\$\{([^}]+)\}").expect("流程变量正则无效"));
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
