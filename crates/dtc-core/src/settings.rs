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
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            installs: BTreeMap::new(),
            default_scope: InstallScope::User,
            configure_mirror_env: true,
            auto_clear_download_cache: false,
            mirror_fallback_order: Vec::new(),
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
        self.installs.insert(
            tool_id.to_string(),
            InstallRecord {
                scope,
                version: version.map(str::to_string),
                installed_at: iso8601_utc_now(),
            },
        );
    }

    pub fn remove_install(&mut self, tool_id: &str) {
        self.installs.remove(tool_id);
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
