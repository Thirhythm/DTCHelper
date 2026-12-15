//! YAML 值读取工具：集中处理类型转换，并兼容单值与列表两种写法。
//!
//! 与 Flutter 版 `yaml_utils.dart` 保持一致：标量可当单元素列表使用，
//! 空白字符串按缺失处理，非标量不会被当成字符串。

use serde_norway::Value;

/// 键值映射的轻量包装，保留 YAML 中的键顺序。
#[derive(Debug, Clone, Default)]
pub struct Map {
    entries: Vec<(String, Value)>,
}

impl Map {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
    }

    /// 读取并转为去除首尾空白的字符串。
    pub fn text(&self, key: &str) -> Option<String> {
        text(self.get(key))
    }

    /// 读取非空字符串，空字符串视为缺失。
    pub fn text_non_empty(&self, key: &str) -> Option<String> {
        self.text(key).filter(|value| !value.is_empty())
    }

    pub fn entries(&self) -> &[(String, Value)] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 键不存在时补一个默认值（对应 map 写法里的 id 注入）。
    fn insert_id_if_absent(&mut self, key: &str, value: Value) {
        if !self.contains(key) {
            self.entries.push((key.to_string(), value));
        }
    }
}

/// 标量转字符串；空值与非标量返回 None。
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Bool(value) => Some(value.to_string()),
        Value::Number(value) => Some(value.to_string().trim().to_string()),
        Value::String(value) => Some(value.trim().to_string()),
        Value::Tagged(tagged) => scalar_text(&tagged.value),
        _ => None,
    }
}

/// 转为字符串；`None` 与 YAML 空值均返回 None。
pub fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(scalar_text)
}

/// 转为键值映射；不是映射时返回 None。
pub fn as_map(value: Option<&Value>) -> Option<Map> {
    let value = value?;
    let mapping = match value {
        Value::Mapping(mapping) => mapping,
        Value::Tagged(tagged) => return as_map(Some(&tagged.value)),
        _ => return None,
    };

    let mut entries = Vec::with_capacity(mapping.len());
    for (key, item) in mapping {
        if let Some(key) = scalar_text(key) {
            entries.push((key, item.clone()));
        }
    }
    Some(Map { entries })
}

/// 将单个值视为列表，便于统一处理 `x: 1` 与 `x: [1, 2]`。
pub fn as_list(value: Option<&Value>) -> Vec<&Value> {
    match value {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Sequence(items)) => items.iter().collect(),
        Some(Value::Tagged(tagged)) => as_list(Some(&tagged.value)),
        Some(other) => vec![other],
    }
}

/// 字符串列表；标量视为单元素列表，自动跳过空值。
pub fn string_list(value: Option<&Value>) -> Vec<String> {
    as_list(value)
        .into_iter()
        .filter_map(|item| text(Some(item)))
        .filter(|item| !item.is_empty())
        .collect()
}

/// 字符串映射；返回 (有效项, 非法键)。
pub fn string_map(value: Option<&Value>) -> (Vec<(String, String)>, Vec<String>) {
    let mut result = Vec::new();
    let mut invalid = Vec::new();
    let Some(map) = as_map(value) else {
        return (result, invalid);
    };
    for (key, item) in map.entries() {
        match text(Some(item)) {
            Some(value) if !key.trim().is_empty() => {
                result.push((key.trim().to_string(), value));
            }
            _ => invalid.push(key.clone()),
        }
    }
    (result, invalid)
}

pub fn bool_value(value: Option<&Value>) -> Option<bool> {
    if let Some(Value::Bool(value)) = value {
        return Some(*value);
    }
    match text(value)?.to_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

pub fn int_value(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        other => text(Some(other)).and_then(|value| value.parse::<i64>().ok()),
    }
}

/// 在映射写法 `{key: {...}}` 中为条目补上 id。
pub fn named_entries(value: Option<&Value>, context: &str) -> NamedEntries {
    let mut result = NamedEntries::default();
    let Some(value) = value else {
        return result;
    };

    match value {
        Value::Mapping(_) => {
            let Some(map) = as_map(Some(value)) else {
                return result;
            };
            for (key, item) in map.entries() {
                match as_map(Some(item)) {
                    Some(mut entry) => {
                        entry.insert_id_if_absent("id", Value::String(key.clone()));
                        result.items.push(entry);
                    }
                    None => result
                        .errors
                        .push(format!("{context}.{key} 必须是键值映射")),
                }
            }
        }
        Value::Sequence(items) => {
            for (index, item) in items.iter().enumerate() {
                match as_map(Some(item)) {
                    Some(entry) => result.items.push(entry),
                    None => result
                        .errors
                        .push(format!("{context}[{index}] 必须是键值映射")),
                }
            }
        }
        _ => result
            .errors
            .push(format!("{context} 必须是列表或映射")),
    }
    result
}

/// `named_entries` 的结果：解析出的条目与结构错误。
#[derive(Debug, Default)]
pub struct NamedEntries {
    pub items: Vec<Map>,
    pub errors: Vec<String>,
}
