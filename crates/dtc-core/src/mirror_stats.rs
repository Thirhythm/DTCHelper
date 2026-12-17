//! 下载源尝试统计：记录每个镜像的成功/失败次数，用于观察镜像可用性。
//!
//! 统计写入独立文件 `mirror_stats.json`，避免与 `settings.json` 的
//! 安装记录互相覆盖；读写失败时静默忽略，不影响安装流程。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::win::paths::DataPaths;

/// 单个镜像的累计尝试结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MirrorStat {
    pub successes: u64,
    pub failures: u64,
}

impl MirrorStat {
    pub fn attempts(&self) -> u64 {
        self.successes + self.failures
    }

    /// 失败率（0.0 - 1.0）；没有尝试记录时返回 0。
    pub fn failure_rate(&self) -> f64 {
        match self.attempts() {
            0 => 0.0,
            total => self.failures as f64 / total as f64,
        }
    }
}

pub fn stats_file() -> PathBuf {
    DataPaths::root().join("mirror_stats.json")
}

/// 读取全部统计；文件缺失或损坏时返回空表。
pub fn load() -> BTreeMap<String, MirrorStat> {
    load_from(&stats_file())
}

/// 记录一次尝试结果，返回该镜像的最新统计；写入失败时仍返回内存中的结果。
pub fn record(mirror_id: &str, success: bool) -> Option<MirrorStat> {
    record_at(&stats_file(), mirror_id, success)
}

/// 设置页展示用的单行摘要；按尝试次数从多到少取前 `limit` 项。
pub fn summary(limit: usize) -> String {
    let mut entries: Vec<(String, MirrorStat)> = load().into_iter().collect();
    entries.retain(|(_, stat)| stat.attempts() > 0);
    entries.sort_by_key(|(_, stat)| std::cmp::Reverse(stat.attempts()));
    entries.truncate(limit);
    entries
        .iter()
        .map(|(id, stat)| {
            format!(
                "{} 失败 {}/{}（{:.0}%）",
                id,
                stat.failures,
                stat.attempts(),
                stat.failure_rate() * 100.0
            )
        })
        .collect::<Vec<_>>()
        .join("；")
}

fn load_from(path: &Path) -> BTreeMap<String, MirrorStat> {
    let Ok(content) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&content) else {
        return BTreeMap::new();
    };
    let Some(items) = value.get("mirrors").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    let mut stats = BTreeMap::new();
    for (id, item) in items {
        stats.insert(
            id.clone(),
            MirrorStat {
                successes: item.get("successes").and_then(Value::as_u64).unwrap_or(0),
                failures: item.get("failures").and_then(Value::as_u64).unwrap_or(0),
            },
        );
    }
    stats
}

fn record_at(path: &Path, mirror_id: &str, success: bool) -> Option<MirrorStat> {
    let id = mirror_id.trim();
    if id.is_empty() {
        return None;
    }
    let mut stats = load_from(path);
    let entry = stats.entry(id.to_string()).or_default();
    if success {
        entry.successes += 1;
    } else {
        entry.failures += 1;
    }
    let latest = *entry;
    save_to(path, &stats);
    Some(latest)
}

fn save_to(path: &Path, stats: &BTreeMap<String, MirrorStat>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut mirrors = Map::new();
    for (id, stat) in stats {
        mirrors.insert(
            id.clone(),
            json!({
                "successes": stat.successes,
                "failures": stat.failures,
            }),
        );
    }
    let Ok(content) = serde_json::to_string_pretty(&json!({ "mirrors": mirrors })) else {
        return;
    };
    let temporary = PathBuf::from(format!("{}.tmp", path.display()));
    if fs::write(&temporary, content).is_err() {
        return;
    }
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    let _ = fs::rename(&temporary, path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_file(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_micros())
            .unwrap_or_default();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("test-tmp")
            .join(format!("mirror-stats-{name}-{stamp}"));
        fs::create_dir_all(&directory).expect("创建测试目录失败");
        directory.join("mirror_stats.json")
    }

    #[test]
    fn records_success_and_failure_counts() {
        let path = test_file("record");
        assert_eq!(
            record_at(&path, "npmmirror", true).map(|s| s.successes),
            Some(1)
        );
        let stat = record_at(&path, "npmmirror", false).expect("应返回统计");
        assert_eq!(stat.successes, 1);
        assert_eq!(stat.failures, 1);
        assert_eq!(stat.attempts(), 2);
        assert!((stat.failure_rate() - 0.5).abs() < f64::EPSILON);

        let stats = load_from(&path);
        assert_eq!(stats.len(), 1);
        assert_eq!(stats["npmmirror"], stat);

        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }

    #[test]
    fn ignores_blank_ids_and_broken_files() {
        let path = test_file("broken");
        assert!(record_at(&path, "  ", true).is_none());
        fs::write(&path, "not json").expect("写入损坏文件失败");
        assert!(load_from(&path).is_empty());
        assert_eq!(
            record_at(&path, "tuna", true).map(|s| s.attempts()),
            Some(1)
        );

        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }
}
