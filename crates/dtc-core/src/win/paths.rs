//! 应用数据目录约定，与 Flutter 版 `data_paths.dart` 保持一致。

use std::fs;
use std::path::{Path, PathBuf};

pub struct DataPaths;

impl DataPaths {
    fn env_dir(name: &str, fallback: &str) -> PathBuf {
        match std::env::var(name) {
            Ok(value) if !value.trim().is_empty() => PathBuf::from(value),
            _ => std::env::current_dir()
                .unwrap_or_default()
                .join(fallback),
        }
    }

    pub fn app_data() -> PathBuf {
        Self::env_dir("APPDATA", ".DTCHelperData")
    }

    pub fn local_app_data() -> PathBuf {
        Self::env_dir("LOCALAPPDATA", ".DTCHelperLocal")
    }

    pub fn root() -> PathBuf {
        Self::app_data().join("DTCHelper")
    }

    pub fn settings_file() -> PathBuf {
        Self::root().join("settings.json")
    }

    pub fn flows_dir() -> PathBuf {
        Self::root().join("flows")
    }

    pub fn downloads_dir() -> PathBuf {
        Self::root().join("downloads")
    }

    pub fn logs_dir() -> PathBuf {
        Self::root().join("logs")
    }

    /// 工具品牌图标缓存目录。
    pub fn icons_dir() -> PathBuf {
        Self::root().join("icons")
    }

    /// 用户自定义/覆盖的工具链 YAML 配置目录。
    pub fn tool_configs_dir() -> PathBuf {
        Self::root().join("toolchains")
    }

    /// User-scope portable install directory (LocalAppData, avoids roaming large files).
    pub fn toolchains_dir() -> PathBuf {
        Self::local_app_data().join("DTCHelper").join("toolchains")
    }

    pub fn temp_dir() -> PathBuf {
        Self::local_app_data().join("DTCHelper").join("temp")
    }

    pub fn ensure() -> std::io::Result<()> {
        fs::create_dir_all(Self::root())?;
        for directory in [
            Self::flows_dir(),
            Self::downloads_dir(),
            Self::logs_dir(),
            Self::icons_dir(),
            Self::tool_configs_dir(),
            Self::toolchains_dir(),
            Self::temp_dir(),
        ] {
            fs::create_dir_all(directory)?;
        }
        Ok(())
    }

    /// 受管安装的版本目录。
    pub fn tool_version_dir(tool_id: &str, version: &str) -> PathBuf {
        Self::toolchains_dir().join(tool_id).join(version)
    }

    pub fn tool_current_file(tool_id: &str) -> PathBuf {
        Self::toolchains_dir().join(tool_id).join("current.txt")
    }

    pub fn tool_current_dir(tool_id: &str) -> PathBuf {
        Self::toolchains_dir().join(tool_id).join("current")
    }

    /// 下载缓存目录当前占用的字节数。
    pub fn downloads_cache_size() -> u64 {
        fn walk(directory: &Path, total: &mut u64) {
            let Ok(entries) = fs::read_dir(directory) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if metadata.is_dir() {
                    walk(&path, total);
                } else if metadata.is_file() {
                    *total += metadata.len();
                }
            }
        }

        let mut total = 0;
        walk(&Self::downloads_dir(), &mut total);
        total
    }

    /// 清空下载缓存目录（保留目录本身，跳过被占用的文件）。
    pub fn clear_downloads_cache() -> std::io::Result<()> {
        let directory = Self::downloads_dir();
        if !directory.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(directory)?.flatten() {
            let path = entry.path();
            let result = if path.is_dir() {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
            let _ = result;
        }
        Ok(())
    }
}
