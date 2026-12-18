//! 下载源尝试统计：按镜像地址记录成功/失败次数，用于展示与自动调整回退顺序。
//!
//! 统计写入独立文件 `mirror_stats.json`，避免与 `settings.json` 的
//! 安装记录互相覆盖；读写失败时静默忽略，不影响安装流程。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::win::paths::DataPaths;

/// 单个镜像的累计尝试结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MirrorStat {
    pub id: String,
    pub name: String,
    pub base_url: String,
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

    /// 拉普拉斯平滑后的失败概率：无记录为 0.5，成功降低、失败升高。
    pub fn rank_score(&self) -> f64 {
        (self.failures as f64 + 1.0) / (self.attempts() as f64 + 2.0)
    }
}

pub fn stats_file() -> PathBuf {
    DataPaths::root().join("mirror_stats.json")
}

/// 规范化镜像地址：去掉首尾空白与末尾斜杠。
pub fn normalize_base_url(base_url: &str) -> String {
    base_url.trim().trim_end_matches('/').to_string()
}

/// 统计键：优先使用镜像地址，空地址时退回镜像 id。
pub fn stat_key(id: &str, base_url: &str) -> String {
    let url = normalize_base_url(base_url);
    if url.is_empty() {
        format!("id:{}", id.trim())
    } else {
        url
    }
}

/// 按镜像地址查询自动排序得分；没有记录时返回中性值 0.5。
pub fn score_for(stats: &BTreeMap<String, MirrorStat>, base_url: &str) -> f64 {
    stats
        .get(&stat_key("", base_url))
        .filter(|stat| stat.attempts() > 0)
        .map_or_else(
            || MirrorStat::default().rank_score(),
            MirrorStat::rank_score,
        )
}

/// 读取全部统计；文件缺失或损坏时返回空表。
pub fn load() -> BTreeMap<String, MirrorStat> {
    load_from(&stats_file())
}

/// 记录一次尝试结果，返回该镜像的最新统计；写入失败时仍返回内存中的结果。
pub fn record(
    mirror_id: &str,
    mirror_name: &str,
    base_url: &str,
    success: bool,
) -> Option<MirrorStat> {
    record_at(&stats_file(), mirror_id, mirror_name, base_url, success)
}

/// 设置页展示用的单行摘要；按尝试次数从多到少取前 `limit` 项。
pub fn summary(limit: usize) -> String {
    let mut entries: Vec<MirrorStat> = load().into_values().collect();
    entries.retain(|stat| stat.attempts() > 0);
    entries.sort_by_key(|stat| std::cmp::Reverse(stat.attempts()));
    entries.truncate(limit);
    entries
        .iter()
        .map(format_summary_item)
        .collect::<Vec<_>>()
        .join("；")
}

fn format_summary_item(stat: &MirrorStat) -> String {
    let label = if !stat.name.is_empty() {
        stat.name.as_str()
    } else if !stat.id.is_empty() {
        stat.id.as_str()
    } else {
        stat.base_url.as_str()
    };
    let host = reqwest::Url::parse(&stat.base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string));
    let label = match host {
        Some(host) if !label.contains(&host) => format!("{label}（{host}）"),
        _ => label.to_string(),
    };
    format!(
        "{label} 失败 {}/{}（{:.0}%）",
        stat.failures,
        stat.attempts(),
        stat.failure_rate() * 100.0
    )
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
    for (key, item) in items {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(key.as_str());
        stats.insert(
            key.clone(),
            MirrorStat {
                id: id.to_string(),
                name: item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                base_url: item
                    .get("baseUrl")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                successes: item.get("successes").and_then(Value::as_u64).unwrap_or(0),
                failures: item.get("failures").and_then(Value::as_u64).unwrap_or(0),
            },
        );
    }
    stats
}

fn record_at(
    path: &Path,
    mirror_id: &str,
    mirror_name: &str,
    base_url: &str,
    success: bool,
) -> Option<MirrorStat> {
    let id = mirror_id.trim();
    let base = normalize_base_url(base_url);
    if id.is_empty() && base.is_empty() {
        return None;
    }
    let key = stat_key(id, &base);
    let mut stats = load_from(path);
    let entry = stats.entry(key).or_default();
    if !id.is_empty() {
        entry.id = id.to_string();
    }
    let trimmed_name = mirror_name.trim();
    if !trimmed_name.is_empty() {
        entry.name = trimmed_name.to_string();
    }
    if !base.is_empty() {
        entry.base_url = base;
    }
    if success {
        entry.successes += 1;
    } else {
        entry.failures += 1;
    }
    let latest = entry.clone();
    save_to(path, &stats);
    Some(latest)
}

fn save_to(path: &Path, stats: &BTreeMap<String, MirrorStat>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut mirrors = Map::new();
    for (key, stat) in stats {
        mirrors.insert(
            key.clone(),
            json!({
                "id": stat.id,
                "name": stat.name,
                "baseUrl": stat.base_url,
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
        let url = "https://npmmirror.com/mirrors/node";
        assert_eq!(
            record_at(&path, "npmmirror", "npmmirror 淘宝源", url, true).map(|s| s.successes),
            Some(1)
        );
        let stat =
            record_at(&path, "npmmirror", "npmmirror 淘宝源", url, false).expect("应返回统计");
        assert_eq!(stat.successes, 1);
        assert_eq!(stat.failures, 1);
        assert_eq!(stat.attempts(), 2);
        assert!((stat.failure_rate() - 0.5).abs() < f64::EPSILON);

        let stats = load_from(&path);
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[&stat_key("npmmirror", url)], stat);

        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }

    #[test]
    fn separates_same_id_on_different_urls_and_ranks_by_score() {
        let path = test_file("separate");
        let node_url = "https://nodejs.org/dist";
        let python_url = "https://www.python.org/ftp/python";
        record_at(&path, "official", "官方源", node_url, false).expect("记录失败");
        record_at(&path, "official", "官方源", python_url, true).expect("记录成功");
        record_at(&path, "official", "官方源", node_url, false).expect("记录失败");

        let stats = load_from(&path);
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[&stat_key("official", node_url)].failures, 2);
        assert_eq!(stats[&stat_key("official", python_url)].successes, 1);
        assert!(score_for(&stats, python_url) < score_for(&stats, "https://example.com"));
        assert!(score_for(&stats, node_url) > score_for(&stats, "https://example.com"));

        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }

    #[test]
    fn ignores_blank_ids_and_broken_files() {
        let path = test_file("broken");
        assert!(record_at(&path, "  ", "", "", true).is_none());
        fs::write(&path, "not json").expect("写入损坏文件失败");
        assert!(load_from(&path).is_empty());
        assert_eq!(
            record_at(
                &path,
                "tuna",
                "",
                "https://mirrors.tuna.tsinghua.edu.cn",
                true
            )
            .map(|s| s.attempts()),
            Some(1)
        );

        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }

    #[test]
    fn reads_legacy_id_keyed_entries() {
        let path = test_file("legacy");
        fs::write(
            &path,
            r#"{"mirrors":{"npmmirror":{"successes":2,"failures":1}}}"#,
        )
        .expect("写入旧格式失败");
        let stats = load_from(&path);
        let stat = stats.get("npmmirror").expect("应读取旧格式");
        assert_eq!(stat.id, "npmmirror");
        assert_eq!(stat.successes, 2);
        assert_eq!(stat.failures, 1);
        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }
}
