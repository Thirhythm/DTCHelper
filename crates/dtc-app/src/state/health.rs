//! 环境体检：执行检查、应用修复动作并刷新设置页展示。

use super::*;

impl App {
    /// 在后台线程执行体检，结果回写界面。
    pub(super) fn begin_health_check(&self) {
        {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            if inner.health_running {
                return;
            }
            inner.health_running = true;
            inner.health_notice.clear();
        }
        if let Some(ui) = self.ui.upgrade() {
            refresh_health(&ui, &self.inner);
        }

        let app = self.clone();
        self.runtime.spawn(async move {
            let report = dtc_core::health::check();
            if let Ok(mut inner) = app.inner.lock() {
                inner.health_summary = report.summary();
                inner.health_issues = report.issues;
                inner.health_running = false;
            }
            let inner = app.inner.clone();
            let ui = app.ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    refresh_health(&ui, &inner);
                }
            });
        });
    }

    /// 执行第 `index` 条体检结果的修复动作，然后重新体检。
    pub(super) fn apply_health_fix(&self, index: i32) {
        let fix = {
            let Ok(inner) = self.inner.lock() else {
                return;
            };
            inner
                .health_issues
                .get(index.max(0) as usize)
                .and_then(|issue| issue.fix.clone())
        };
        let Some(fix) = fix else {
            return;
        };
        {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            if inner.health_running {
                return;
            }
            inner.health_running = true;
            inner.health_notice.clear();
        }
        if let Some(ui) = self.ui.upgrade() {
            refresh_health(&ui, &self.inner);
        }

        let app = self.clone();
        self.runtime.spawn(async move {
            let notice = match dtc_core::health::apply_fix(&fix).await {
                Ok(message) => message,
                Err(error) => format!("处理失败：{error}"),
            };
            let report = dtc_core::health::check();
            if let Ok(mut inner) = app.inner.lock() {
                inner.health_summary = report.summary();
                inner.health_issues = report.issues;
                inner.health_running = false;
                inner.health_notice = notice;
            }
            let inner = app.inner.clone();
            let ui = app.ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    refresh_health(&ui, &inner);
                }
            });
        });
    }
}

pub(super) fn refresh_health(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };
    let rows: Vec<HealthRow> = inner
        .health_issues
        .iter()
        .map(|issue| HealthRow {
            level: match issue.level {
                HealthLevel::Error => 2,
                HealthLevel::Warning => 1,
            },
            title: SharedString::from(issue.title.clone()),
            detail: SharedString::from(issue.detail.clone()),
            action: SharedString::from(
                issue
                    .fix
                    .as_ref()
                    .map(|fix| fix.label())
                    .unwrap_or_default(),
            ),
            fixable: issue.fix.is_some(),
        })
        .collect();
    ui.set_health_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_health_summary(SharedString::from(inner.health_summary.clone()));
    ui.set_health_notice(SharedString::from(inner.health_notice.clone()));
    ui.set_health_running(inner.health_running);
}
