//! 工具链注册表：内置配置目录 + 用户目录覆盖。

pub mod parser;

pub use parser::{ToolConfigError, parse};

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::models::ToolDefinition;

/// 单个工具链配置文件的加载问题。
#[derive(Debug, Clone)]
pub struct ToolConfigIssue {
    pub file: String,
    pub message: String,
}

impl fmt::Display for ToolConfigIssue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}：{}", self.file, self.message)
    }
}

/// 配置加载结果。
#[derive(Debug, Clone, Default)]
pub struct ToolConfigLoadResult {
    pub tool_count: usize,
    pub issues: Vec<ToolConfigIssue>,
}

impl ToolConfigLoadResult {
    pub fn has_issues(&self) -> bool {
        !self.issues.is_empty()
    }
}

/// 已加载的工具链定义，按 `order`、`id` 排序。
#[derive(Debug, Default)]
pub struct ToolRegistry {
    tools: Vec<ToolDefinition>,
    by_id: HashMap<String, usize>,
    issues: Vec<ToolConfigIssue>,
    loaded: bool,
}

impl ToolRegistry {
    /// 加载内置目录，并用用户目录中的同名配置覆盖。
    pub fn load(builtin_dir: &Path, user_dir: Option<&Path>) -> Self {
        let mut issues = Vec::new();
        let mut order: Vec<String> = Vec::new();
        let mut by_id: HashMap<String, ToolDefinition> = HashMap::new();

        let mut builtin = read_directory(builtin_dir, true, &mut issues);
        builtin.sort_by(|left, right| {
            left.order
                .cmp(&right.order)
                .then_with(|| left.id.cmp(&right.id))
        });
        for tool in builtin {
            insert(&mut order, &mut by_id, tool);
        }

        if let Some(dir) = user_dir {
            for tool in read_directory(dir, false, &mut issues) {
                insert(&mut order, &mut by_id, tool);
            }
        }

        let tools: Vec<ToolDefinition> = order
            .iter()
            .filter_map(|id| by_id.get(id).cloned())
            .collect();
        let index = tools
            .iter()
            .enumerate()
            .map(|(position, tool)| (tool.id.clone(), position))
            .collect();

        Self {
            tools,
            by_id: index,
            issues,
            loaded: true,
        }
    }

    pub fn tools(&self) -> &[ToolDefinition] {
        &self.tools
    }

    pub fn by_id(&self, id: &str) -> Option<&ToolDefinition> {
        self.by_id.get(id).map(|position| &self.tools[*position])
    }

    pub fn issues(&self) -> &[ToolConfigIssue] {
        &self.issues
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn result(&self) -> ToolConfigLoadResult {
        ToolConfigLoadResult {
            tool_count: self.tools.len(),
            issues: self.issues.clone(),
        }
    }
}

fn insert(
    order: &mut Vec<String>,
    by_id: &mut HashMap<String, ToolDefinition>,
    tool: ToolDefinition,
) {
    if !by_id.contains_key(&tool.id) {
        order.push(tool.id.clone());
    }
    by_id.insert(tool.id.clone(), tool);
}

/// 读取目录下的 `.yaml` / `.yml` 配置；解析失败记录问题而不是中断加载。
fn read_directory(
    directory: &Path,
    required: bool,
    issues: &mut Vec<ToolConfigIssue>,
) -> Vec<ToolDefinition> {
    if !directory.exists() {
        if required {
            issues.push(ToolConfigIssue {
                file: directory.display().to_string(),
                message: "配置目录不存在".to_string(),
            });
        }
        return Vec::new();
    }

    let mut files: Vec<PathBuf> = Vec::new();
    match fs::read_dir(directory) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let lower = path.to_string_lossy().to_lowercase();
                if lower.ends_with(".yaml") || lower.ends_with(".yml") {
                    files.push(path);
                }
            }
        }
        Err(error) => {
            issues.push(ToolConfigIssue {
                file: directory.display().to_string(),
                message: format!("读取配置目录失败：{error}"),
            });
            return Vec::new();
        }
    }
    files.sort_by(|left, right| {
        left.to_string_lossy()
            .to_lowercase()
            .cmp(&right.to_string_lossy().to_lowercase())
    });

    let mut tools = Vec::new();
    for file in files {
        let source = file.display().to_string();
        match fs::read_to_string(&file) {
            Ok(content) => {
                let content = content.strip_prefix('\u{feff}').unwrap_or(&content);
                match parser::parse(content, &source) {
                    Ok(tool) => tools.push(tool),
                    Err(error) => issues.push(ToolConfigIssue {
                        file: source,
                        message: error.to_string(),
                    }),
                }
            }
            Err(error) => issues.push(ToolConfigIssue {
                file: source,
                message: format!("读取失败：{error}"),
            }),
        }
    }
    tools
}
