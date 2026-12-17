//! 用户/系统环境变量与 PATH 读写。
//!
//! User scope writes `HKCU\Environment` directly, an order of magnitude faster than invoking PowerShell;
//! System scope requires elevation, so it runs through an elevated script.

use std::fmt;

use winreg::RegKey;
use winreg::RegValue;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_EXPAND_SZ, REG_SZ};

use crate::models::InstallScope;
use crate::win::elevation;
use crate::win::path_utils;
use crate::win::process;

const USER_ENV_KEY: &str = "Environment";
const MACHINE_ENV_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

#[derive(Debug)]
pub struct EnvError {
    pub message: String,
}

impl EnvError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for EnvError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for EnvError {}

/// 读取环境变量（未设置或读取失败返回 None）。
pub fn get_variable(name: &str, scope: InstallScope) -> Option<String> {
    let key = open_key(scope, false)?;
    let (value, _) = read_reg_string(&key, name)?;
    Some(value).filter(|item| !item.is_empty())
}

pub fn get_path(scope: InstallScope) -> String {
    get_variable("Path", scope).unwrap_or_default()
}

/// 列出指定范围已设置的环境变量；无法解码的值会被跳过。
pub fn list_variables(scope: InstallScope) -> Vec<(String, String)> {
    let Some(key) = open_key(scope, false) else {
        return Vec::new();
    };
    key.enum_values()
        .flatten()
        .filter_map(|(name, value)| decode_reg_string(&value.bytes).map(|text| (name, text)))
        .filter(|(_, text)| !text.is_empty())
        .collect()
}

/// 写入环境变量；已存在且为 `REG_EXPAND_SZ` 时保持可展开类型。
pub async fn set_variable(name: &str, value: &str, scope: InstallScope) -> Result<(), EnvError> {
    match scope {
        InstallScope::User => {
            let key = open_key(scope, true)
                .ok_or_else(|| EnvError::new("无法打开用户环境变量注册表项"))?;
            let expand = existing_is_expand(&key, name)
                || (name.eq_ignore_ascii_case("Path") && !key_has_value(&key, name));
            write_reg_string(&key, name, value, expand)?;
            notify_change();
            Ok(())
        }
        InstallScope::System => {
            let script = format!(
                "[Environment]::SetEnvironmentVariable({}, {}, 'Machine')",
                process::ps_quote(name),
                process::ps_quote(value)
            );
            let code = elevation::run_powershell(&script, std::time::Duration::from_secs(180))
                .await
                .map_err(|error| EnvError::new(error.to_string()))?;
            if code != 0 {
                return Err(EnvError::new(format!(
                    "写入系统环境变量失败，退出码 {code}"
                )));
            }
            Ok(())
        }
    }
}

/// 删除环境变量。
pub async fn remove_variable(name: &str, scope: InstallScope) -> Result<(), EnvError> {
    match scope {
        InstallScope::User => {
            let key = open_key(scope, true)
                .ok_or_else(|| EnvError::new("无法打开用户环境变量注册表项"))?;
            key.delete_value(name)
                .map_err(|error| EnvError::new(format!("删除用户环境变量失败：{error}")))?;
            notify_change();
            Ok(())
        }
        InstallScope::System => {
            let script = format!(
                "[Environment]::SetEnvironmentVariable({}, $null, 'Machine')",
                process::ps_quote(name)
            );
            let code = elevation::run_powershell(&script, std::time::Duration::from_secs(180))
                .await
                .map_err(|error| EnvError::new(error.to_string()))?;
            if code != 0 {
                return Err(EnvError::new(format!(
                    "删除系统环境变量失败，退出码 {code}"
                )));
            }
            Ok(())
        }
    }
}

pub async fn set_path(value: &str, scope: InstallScope) -> Result<(), EnvError> {
    set_variable("Path", value, scope).await
}

/// 将目录加入 PATH（去重、置前），返回新的 PATH。
pub async fn add_to_path(directories: &[String], scope: InstallScope) -> Result<String, EnvError> {
    let current = get_path(scope);
    let mut entries: Vec<String> = path_utils::split_path(&current)
        .into_iter()
        .filter(|entry| {
            !directories
                .iter()
                .any(|directory| path_utils::equals(entry, directory))
        })
        .collect();

    let mut updated = directories.to_vec();
    updated.append(&mut entries);
    let value = updated.join(";");
    set_path(&value, scope).await?;
    Ok(value)
}

/// 从 PATH 中移除满足条件的条目。
pub async fn remove_from_path(
    predicate: impl Fn(&str) -> bool,
    scope: InstallScope,
) -> Result<String, EnvError> {
    let current = get_path(scope);
    let entries: Vec<String> = path_utils::split_path(&current)
        .into_iter()
        .filter(|entry| !predicate(entry))
        .collect();
    let value = entries.join(";");
    set_path(&value, scope).await?;
    Ok(value)
}

/// 组装供子进程使用的环境变量，额外目录优先加入 PATH。
pub fn build_environment(extra_dirs: &[String]) -> Vec<(String, String)> {
    let mut variables: Vec<(String, String)> = std::env::vars().collect();

    if let Some(key) = open_key(InstallScope::User, false) {
        for entry in key.enum_values().flatten() {
            let (name, raw) = entry;
            if let Some(text) = decode_reg_string(&raw.bytes) {
                upsert(&mut variables, &name, &text);
            }
        }
    }

    let user_path = get_path(InstallScope::User);
    let system_path = get_path(InstallScope::System);
    let process_path = std::env::var("Path")
        .or_else(|_| std::env::var("PATH"))
        .unwrap_or_default();

    let mut sources: Vec<String> = Vec::new();
    sources.extend(extra_dirs.iter().cloned());
    sources.extend(path_utils::split_path(&user_path));
    sources.extend(path_utils::split_path(&system_path));
    sources.extend(path_utils::split_path(&process_path));

    let mut merged: Vec<String> = Vec::new();
    for entry in sources {
        let normalized = path_utils::normalize(&entry);
        if normalized.is_empty() {
            continue;
        }
        if merged
            .iter()
            .any(|existing| path_utils::equals(existing, &normalized))
        {
            continue;
        }
        merged.push(normalized);
    }

    let path_value = merged.join(";");
    upsert(&mut variables, "Path", &path_value);
    upsert(&mut variables, "PATH", &path_value);
    variables
}

fn upsert(variables: &mut Vec<(String, String)>, name: &str, value: &str) {
    if let Some(existing) = variables
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
    {
        existing.1 = value.to_string();
    } else {
        variables.push((name.to_string(), value.to_string()));
    }
}

fn open_key(scope: InstallScope, writable: bool) -> Option<RegKey> {
    match scope {
        InstallScope::User => {
            let root = RegKey::predef(HKEY_CURRENT_USER);
            if writable {
                root.create_subkey(USER_ENV_KEY).ok().map(|(key, _)| key)
            } else {
                root.open_subkey(USER_ENV_KEY).ok()
            }
        }
        InstallScope::System => {
            let root = RegKey::predef(HKEY_LOCAL_MACHINE);
            if writable {
                root.create_subkey(MACHINE_ENV_KEY).ok().map(|(key, _)| key)
            } else {
                root.open_subkey(MACHINE_ENV_KEY).ok()
            }
        }
    }
}

fn key_has_value(key: &RegKey, name: &str) -> bool {
    key.get_raw_value(name).is_ok()
}

fn existing_is_expand(key: &RegKey, name: &str) -> bool {
    key.get_raw_value(name)
        .map(|value| value.vtype == REG_EXPAND_SZ)
        .unwrap_or(false)
}

fn read_reg_string(key: &RegKey, name: &str) -> Option<(String, winreg::enums::RegType)> {
    let value = key.get_raw_value(name).ok()?;
    let text = decode_reg_string(&value.bytes)?;
    Some((text, value.vtype))
}

fn decode_reg_string(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16(&units).ok()
}

fn write_reg_string(key: &RegKey, name: &str, value: &str, expand: bool) -> Result<(), EnvError> {
    let mut bytes = Vec::with_capacity((value.len() + 1) * 2);
    for unit in value.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&[0, 0]);

    key.set_raw_value(
        name,
        &RegValue {
            bytes,
            vtype: if expand { REG_EXPAND_SZ } else { REG_SZ },
        },
    )
    .map_err(|error| EnvError::new(format!("写入环境变量失败：{error}")))
}

/// 广播 `WM_SETTINGCHANGE`，让已运行的程序感知环境变量变化。
pub fn notify_change() -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
    };

    let parameter: Vec<u16> = "Environment\0".encode_utf16().collect();
    let mut result: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST as HWND,
            WM_SETTINGCHANGE,
            0 as WPARAM,
            parameter.as_ptr() as LPARAM,
            SMTO_ABORTIFHUNG,
            5000,
            &mut result,
        )
    };
    sent != 0
}
