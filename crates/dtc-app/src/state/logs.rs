//! 应用内日志查看与一键反馈打包。

use super::*;

use dtc_core::logging;
use std::time::{SystemTime, UNIX_EPOCH};

impl App {
    pub(super) fn open_logs(&self) {
        self.dispatch(AppEvent::OpenLogs);
    }

    pub(super) fn close_logs(&self) {
        self.dispatch(AppEvent::CloseLogs);
    }

    pub(super) fn refresh_logs(&self) {
        self.dispatch(AppEvent::RefreshLogs);
    }

    /// 选择保存位置并把日志与诊断信息打包为 zip。
    pub(super) fn pack_feedback(&self) {
        let file_name = format!("dtchelper-feedback-{}.zip", timestamp_compact());
        let Some(path) = rfd::FileDialog::new()
            .set_file_name(&file_name)
            .add_filter("ZIP 压缩包", &["zip"])
            .save_file()
        else {
            return;
        };
        let diagnostics = self.feedback_diagnostics();
        match logging::package_feedback(&path, &diagnostics) {
            Ok(()) => self.dispatch(AppEvent::LogsNotice(format!(
                "反馈包已保存到 {}",
                path.display()
            ))),
            Err(error) => {
                self.dispatch(AppEvent::LogsNotice(format!("打包反馈失败：{error}")));
            }
        }
    }

    fn feedback_diagnostics(&self) -> Vec<(String, String)> {
        let mut diagnostics = vec![
            ("应用".to_string(), "DTCHelper".to_string()),
            ("版本".to_string(), env!("CARGO_PKG_VERSION").to_string()),
            ("操作系统".to_string(), std::env::consts::OS.to_string()),
            ("架构".to_string(), std::env::consts::ARCH.to_string()),
            (
                "数据目录".to_string(),
                DataPaths::root().display().to_string(),
            ),
            (
                "日志目录".to_string(),
                DataPaths::logs_dir().display().to_string(),
            ),
        ];
        if let Ok(inner) = self.inner.lock() {
            diagnostics.push(("任务数量".to_string(), inner.tasks.len().to_string()));
            diagnostics.push((
                "已安装记录".to_string(),
                inner.settings.installs.len().to_string(),
            ));
            diagnostics.push(("镜像统计".to_string(), dtc_core::mirror_stats::summary(12)));
            diagnostics.push(("环境体检摘要".to_string(), inner.health_summary.clone()));
        }
        diagnostics
    }
}

pub(super) fn refresh_logs(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };
    ui.set_logs_visible(inner.logs_visible);
    ui.set_log_lines(string_model(inner.log_lines.clone()));
    ui.set_logs_notice(SharedString::from(inner.logs_notice.clone()));
}

fn timestamp_compact() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or_default();
    dtc_core::settings::iso8601_utc(seconds)
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect()
}
