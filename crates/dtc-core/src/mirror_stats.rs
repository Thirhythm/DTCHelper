//! 下载源尝试统计：按镜像地址记录成功/失败次数，用于展示与自动调整回退顺序。
//!
//! 统计写入独立文件 `mirror_stats.json`，避免与 `settings.json` 的
//! 安装记录互相覆盖；读写失败时静默忽略，不影响安装流程。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::win::paths::DataPaths;

/// 镜像统计的时间衰减半衰期：7 天前的尝试权重减半。
pub const HALF_LIFE_SECS: u64 = 7 * 24 * 60 * 60;

/// 单个镜像的累计尝试结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MirrorStat {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub successes: u64,
    pub failures: u64,
    /// 最近一次更新时间的 Unix 时间戳（秒）；0 表示旧版记录未带时间。
    pub last_updated: u64,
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

    /// 距最近一次更新的时间衰减权重（旧记录无时间戳时不衰减）。
    fn decay_weight(&self, now: u64) -> f64 {
        if self.last_updated == 0 || now <= self.last_updated {
            return 1.0;
        }
        let elapsed = (now - self.last_updated) as f64;
        0.5_f64.powf(elapsed / HALF_LIFE_SECS as f64)
    }

    /// 按当前时间衰减后的（成功, 失败）权重。
    pub fn decayed_counts(&self, now: u64) -> (f64, f64) {
        let weight = self.decay_weight(now);
        (
            self.successes as f64 * weight,
            self.failures as f64 * weight,
        )
    }

    /// 时间衰减后的失败率（展示用）。
    pub fn failure_rate_at(&self, now: u64) -> f64 {
        let (successes, failures) = self.decayed_counts(now);
        let attempts = successes + failures;
        if attempts <= 0.0 {
            0.0
        } else {
            failures / attempts
        }
    }

    /// 时间衰减后的拉普拉斯平滑得分：旧的历史失败会随时间淡出。
    pub fn rank_score_at(&self, now: u64) -> f64 {
        let (successes, failures) = self.decayed_counts(now);
        (failures + 1.0) / (successes + failures + 2.0)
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
    score_for_at(stats, base_url, now_seconds())
}

/// 按指定时间计算衰减后的自动排序得分。
pub fn score_for_at(stats: &BTreeMap<String, MirrorStat>, base_url: &str, now: u64) -> f64 {
    stats
        .get(&stat_key("", base_url))
        .filter(|stat| stat.attempts() > 0)
        .map_or_else(
            || MirrorStat::default().rank_score(),
            |stat| stat.rank_score_at(now),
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
    let now = now_seconds();
    format!(
        "{label} 失败 {}/{}（近期 {:.0}%）",
        stat.failures,
        stat.attempts(),
        stat.failure_rate_at(now) * 100.0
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
                last_updated: item.get("lastUpdated").and_then(Value::as_u64).unwrap_or(0),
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
    record_at_with_time(
        path,
        mirror_id,
        mirror_name,
        base_url,
        success,
        now_seconds(),
    )
}

fn record_at_with_time(
    path: &Path,
    mirror_id: &str,
    mirror_name: &str,
    base_url: &str,
    success: bool,
    now: u64,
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
    // 先把历史计数按半衰期衰减再加本次结果，避免旧失败长期影响排序。
    let weight = entry.decay_weight(now);
    if weight < 1.0 {
        entry.successes = (entry.successes as f64 * weight).round() as u64;
        entry.failures = (entry.failures as f64 * weight).round() as u64;
    }
    if success {
        entry.successes += 1;
    } else {
        entry.failures += 1;
    }
    entry.last_updated = now;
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
                "lastUpdated": stat.last_updated,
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

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn old_failures_decay_toward_neutral_rank() {
        let now = 2_000_000_000;
        let stale = MirrorStat {
            id: "old".to_string(),
            name: "旧镜像".to_string(),
            base_url: "https://old.example".to_string(),
            successes: 10,
            failures: 20,
            last_updated: now - 10 * HALF_LIFE_SECS,
        };
        assert!((stale.rank_score_at(now) - 0.5).abs() < 0.02);
        assert!(stale.rank_score_at(now) < stale.rank_score());

        let recent = MirrorStat {
            id: "recent".to_string(),
            name: "新镜像".to_string(),
            base_url: "https://recent.example".to_string(),
            successes: 0,
            failures: 20,
            last_updated: now,
        };
        assert!(recent.rank_score_at(now) > stale.rank_score_at(now));

        let mut stats = BTreeMap::new();
        stats.insert(stat_key("old", &stale.base_url), stale.clone());
        stats.insert(stat_key("recent", &recent.base_url), recent.clone());
        assert!(
            score_for_at(&stats, &stale.base_url, now)
                < score_for_at(&stats, &recent.base_url, now)
        );
        let (weighted_successes, weighted_failures) = stale.decayed_counts(now);
        assert!(weighted_successes < stale.successes as f64);
        assert!(weighted_failures < stale.failures as f64);
    }

    #[test]
    fn recording_new_outcome_decays_history_before_adding() {
        let path = test_file("decay-record");
        let now = 2_000_000_000;
        let url = "https://decay.example/dist";
        // 很久以前：成功、失败各 10 次，历史失败率 50%。
        let old = now - 10 * HALF_LIFE_SECS;
        let mut stats = BTreeMap::new();
        stats.insert(
            stat_key("decay", url),
            MirrorStat {
                id: "decay".to_string(),
                name: "decay".to_string(),
                base_url: url.to_string(),
                successes: 10,
                failures: 10,
                last_updated: old,
            },
        );
        save_to(&path, &stats);

        // 现在新增一次失败：旧计数衰减到约 0，失败率应接近 100%。
        let latest =
            record_at_with_time(&path, "decay", "decay", url, false, now).expect("应返回最新统计");
        assert_eq!(latest.successes, 0);
        assert!(latest.failures <= 1);
        assert!(latest.failure_rate() > 0.9);
        assert!(latest.rank_score() > 0.5);
        let _ = fs::remove_dir_all(path.parent().expect("父目录"));
    }
}
