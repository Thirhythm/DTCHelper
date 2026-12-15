//! 路径规范化与比较工具（Windows 路径不区分大小写）。

/// 统一分隔符并去掉末尾多余的反斜杠。
pub fn normalize(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let replaced = trimmed.replace('/', "\\");
    let mut result = String::with_capacity(replaced.len());
    let mut previous_separator = false;
    for character in replaced.chars() {
        if character == '\\' {
            if !previous_separator {
                result.push(character);
            }
            previous_separator = true;
        } else {
            result.push(character);
            previous_separator = false;
        }
    }

    while result.len() > 3 && result.ends_with('\\') {
        result.pop();
    }
    result
}

/// 用于比较的小写规范路径。
pub fn normalize_for_compare(value: &str) -> String {
    normalize(value).to_lowercase()
}

pub fn equals(left: &str, right: &str) -> bool {
    normalize_for_compare(left) == normalize_for_compare(right)
}

/// 判断 `value` 是否位于 `prefix` 目录内（含目录本身）。
pub fn is_inside(value: &str, prefix: &str) -> bool {
    let normalized = normalize_for_compare(value);
    let base = normalize_for_compare(prefix);
    normalized == base || normalized.starts_with(&format!("{base}\\"))
}

/// 拆分 PATH 形式的字符串。
pub fn split_path(value: &str) -> Vec<String> {
    if value.trim().is_empty() {
        return Vec::new();
    }
    value
        .split(';')
        .map(|entry| entry.trim().to_string())
        .filter(|entry| !entry.is_empty())
        .collect()
}

/// 去掉地址末尾的斜杠，便于拼接模板。
pub fn trim_url(value: &str) -> String {
    value.trim().trim_end_matches('/').to_string()
}

/// 展开 `%ENV%` 形式的 Windows 环境变量，未定义的保留原样。
pub fn expand_environment(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let characters: Vec<char> = value.chars().collect();
    let mut index = 0;
    while index < characters.len() {
        if characters[index] == '%' {
            if let Some(offset) = characters[index + 1..].iter().position(|item| *item == '%') {
                let end = index + 1 + offset;
                let key: String = characters[index + 1..end].iter().collect();
                if !key.is_empty() {
                    if let Some(found) = lookup_env(&key) {
                        result.push_str(&found);
                        index = end + 1;
                        continue;
                    }
                }
            }
        }
        result.push(characters[index]);
        index += 1;
    }
    result
}

fn lookup_env(key: &str) -> Option<String> {
    let lowercase = key.to_lowercase();
    std::env::vars()
        .find(|(name, _)| name.to_lowercase() == lowercase)
        .map(|(_, value)| value)
}
