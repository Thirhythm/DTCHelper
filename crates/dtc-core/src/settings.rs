//! 应用设置与安装记录，兼容 Flutter 版 `settings.json`。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::models::InstallScope;
use crate::win::paths::DataPaths;

/// 本应用执行过的安装记录，用于首页展示“已配置工具链”。
#[derive(Debug, Clone, PartialEq)]
pub struct InstallRecord {
    pub scope: InstallScope,
    pub version: Option<String>,
    /// 实际使用的包管理器（如 npm / pnpm）；非包管理器安装为 None。
    pub manager: Option<String>,
    /// ISO 8601（UTC），与现版字段兼容。
    pub installed_at: String,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub installs: BTreeMap<String, InstallRecord>,
    pub default_scope: InstallScope,
    pub configure_mirror_env: bool,
    pub auto_clear_download_cache: bool,
    /// 用户自定义的镜像回退顺序（按镜像 id）；为空时按 YAML 配置顺序。
    pub mirror_fallback_order: Vec<String>,
    /// 下载中断后的最大重试次数（0–10）。
    pub download_retries: u32,
    /// 首次重试的基础退避毫秒数（100–10000）。
    pub download_retry_base_delay_ms: u64,
    /// 自定义镜像单独指定的版本来源（工具 id → 地址）；为空时沿用自定义镜像地址。
    pub custom_version_sources: BTreeMap<String, String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            installs: BTreeMap::new(),
            default_scope: InstallScope::User,
            configure_mirror_env: true,
            auto_clear_download_cache: false,
            mirror_fallback_order: Vec::new(),
            download_retries: 3,
            download_retry_base_delay_ms: 600,
            custom_version_sources: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn load_default() -> Self {
        Self::load(&DataPaths::settings_file())
    }

    /// 读取设置；文件缺失或损坏时回退到默认值。
    pub fn load(path: &Path) -> Self {
        let Ok(content) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(value) = serde_json::from_str::<Value>(&content) else {
            return Self::default();
        };
        Self::from_json(&value)
    }

    /// 写入设置：先写临时文件再改名，避免中断时写坏配置。
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let content = serde_json::to_string_pretty(&self.to_json())
            .map_err(|error| io::Error::other(error.to_string()))?;
        let temporary = PathBuf::from(format!("{}.tmp", path.display()));
        fs::write(&temporary, content)?;
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&temporary, path)
    }

    pub fn install_of(&self, tool_id: &str) -> Option<&InstallRecord> {
        self.installs.get(tool_id)
    }

    pub fn record_install(&mut self, tool_id: &str, scope: InstallScope, version: Option<&str>) {
        self.record_install_with_manager(tool_id, scope, version, None);
    }

    pub fn record_install_with_manager(
        &mut self,
        tool_id: &str,
        scope: InstallScope,
        version: Option<&str>,
        manager: Option<&str>,
    ) {
        self.installs.insert(
            tool_id.to_string(),
            InstallRecord {
                scope,
                version: version.map(str::to_string),
                manager: manager
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
                installed_at: iso8601_utc_now(),
            },
        );
    }

    pub fn remove_install(&mut self, tool_id: &str) {
        self.installs.remove(tool_id);
    }

    /// 下载重试策略（次数与基础退避）。
    pub fn download_retry_policy(&self) -> crate::win::download::RetryPolicy {
        crate::win::download::RetryPolicy {
            max_retries: self.download_retries.min(10),
            base_delay_ms: self.download_retry_base_delay_ms.clamp(100, 10_000),
        }
    }

    /// 更新下载重试设置并返回规整后的值（次数, 基础退避毫秒）。
    pub fn set_download_retry(&mut self, retries: u32, base_delay_ms: u64) -> (u32, u64) {
        self.download_retries = retries.min(10);
        self.download_retry_base_delay_ms = base_delay_ms.clamp(100, 10_000);
        (self.download_retries, self.download_retry_base_delay_ms)
    }

    /// 工具的自定义镜像版本来源；未配置时返回 None。
    pub fn custom_version_source(&self, tool_id: &str) -> Option<&str> {
        self.custom_version_sources
            .get(tool_id)
            .map(String::as_str)
            .filter(|value| !value.trim().is_empty())
    }

    /// 保存或清除工具的自定义镜像版本来源。
    pub fn set_custom_version_source(&mut self, tool_id: &str, value: &str) {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            self.custom_version_sources.remove(tool_id);
        } else {
            self.custom_version_sources
                .insert(tool_id.to_string(), trimmed.to_string());
        }
    }

    fn from_json(value: &Value) -> Self {
        let mut settings = Self::default();
        if let Some(installs) = value.get("installs").and_then(Value::as_object) {
            for (key, item) in installs {
                if !item.is_object() {
                    continue;
                }
                settings.installs.insert(
                    key.clone(),
                    InstallRecord {
                        scope: match item.get("scope").and_then(Value::as_str) {
                            Some("system") => InstallScope::System,
                            _ => InstallScope::User,
                        },
                        version: item
                            .get("version")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        manager: item
                            .get("manager")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(str::to_string),
                        installed_at: item
                            .get("installedAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    },
                );
            }
        }
        settings.default_scope = match value.get("defaultScope").and_then(Value::as_str) {
            Some("system") => InstallScope::System,
            _ => InstallScope::User,
        };
        settings.configure_mirror_env = value
            .get("configureMirrorEnv")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        settings.auto_clear_download_cache = value
            .get("autoClearDownloadCache")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if let Some(order) = value.get("mirrorFallbackOrder").and_then(Value::as_array) {
            settings.mirror_fallback_order = order
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect();
        }
        settings.download_retries = value
            .get("downloadRetries")
            .and_then(Value::as_u64)
            .map(|value| value.min(10) as u32)
            .unwrap_or(3);
        settings.download_retry_base_delay_ms = value
            .get("downloadRetryBaseDelayMs")
            .and_then(Value::as_u64)
            .map(|value| value.clamp(100, 10_000))
            .unwrap_or(600);
        if let Some(items) = value.get("customVersionSources").and_then(Value::as_object) {
            for (tool_id, item) in items {
                if let Some(address) = item.as_str().map(str::trim).filter(|item| !item.is_empty())
                {
                    settings
                        .custom_version_sources
                        .insert(tool_id.clone(), address.to_string());
                }
            }
        }
        settings
    }

    fn to_json(&self) -> Value {
        let mut installs = serde_json::Map::new();
        for (key, record) in &self.installs {
            installs.insert(
                key.clone(),
                json!({
                    "scope": record.scope.as_str(),
                    "version": record.version,
                    "manager": record.manager,
                    "installedAt": record.installed_at,
                }),
            );
        }
        json!({
            "installs": installs,
            "defaultScope": self.default_scope.as_str(),
            "configureMirrorEnv": self.configure_mirror_env,
            "autoClearDownloadCache": self.auto_clear_download_cache,
            "mirrorFallbackOrder": self.mirror_fallback_order,
            "downloadRetries": self.download_retries,
            "downloadRetryBaseDelayMs": self.download_retry_base_delay_ms,
            "customVersionSources": self.custom_version_sources,
        })
    }
}

fn iso8601_utc_now() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default();
    iso8601_utc(seconds)
}

pub fn iso8601_utc(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    let hour = rest / 3600;
    let minute = (rest % 3600) / 60;
    let second = rest % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.000Z")
}

/// 天数转公历日期（Howard Hinnant 算法）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_settings_file(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("test-tmp")
            .join(format!("settings-{name}-{stamp}"));
        fs::create_dir_all(&directory).expect("创建测试目录失败");
        directory.join("settings.json")
    }

    #[test]
    fn persists_retry_and_custom_version_sources() {
        let path = temp_settings_file("persist");
        let mut settings = Settings::default();
        assert_eq!(settings.set_download_retry(99, 1), (10, 100));
        settings.set_custom_version_source("node", " https://nodejs.org/dist ");
        settings.save(&path).expect("保存设置失败");

        let loaded = Settings::load(&path);
        assert_eq!(loaded.download_retries, 10);
        assert_eq!(loaded.download_retry_base_delay_ms, 100);
        assert_eq!(
            loaded.custom_version_source("node"),
            Some("https://nodejs.org/dist")
        );
        assert_eq!(loaded.custom_version_source("python"), None);

        let mut loaded = loaded;
        loaded.set_custom_version_source("node", "   ");
        assert_eq!(loaded.custom_version_source("node"), None);
        loaded.save(&path).expect("保存清除后的设置失败");
        let reloaded = Settings::load(&path);
        assert_eq!(reloaded.custom_version_source("node"), None);
        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }

    #[test]
    fn legacy_settings_get_default_retry_and_no_custom_sources() {
        let path = temp_settings_file("legacy");
        fs::write(&path, r#"{"installs":{},"defaultScope":"user"}"#).expect("写入旧设置失败");
        let loaded = Settings::load(&path);
        assert_eq!(loaded.download_retries, 3);
        assert_eq!(loaded.download_retry_base_delay_ms, 600);
        assert!(loaded.custom_version_sources.is_empty());
        assert_eq!(loaded.download_retry_policy().max_retries, 3);
        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }
}
