//! 卸载确认与执行，以及确认对话框的分发。

use super::*;

impl App {
    pub(super) fn confirm_accept(&self) {
        let pending_flow = self
            .inner
            .lock()
            .ok()
            .and_then(|mut inner| inner.pending_flow_delete.take());
        if let Some(id) = pending_flow {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_confirm_visible(false);
            }
            self.delete_flow_by_id(&id);
            return;
        }
        self.confirm_uninstall();
    }

    pub(super) fn open_uninstall_confirm(&self, tool_id: &str) {
        let (name, text, scope, version) = {
            let inner = self.inner.lock().expect("状态锁");
            let Some(record) = inner.settings.install_of(tool_id) else {
                return;
            };
            let Some(tool) = inner.registry.by_id(tool_id) else {
                return;
            };
            let version_text = record
                .version
                .as_deref()
                .map(|item| format!(" v{item}"))
                .unwrap_or_default();
            (
                tool.name.clone(),
                format!(
                    "将删除本应用安装的 {}{}（{}），并清理相关的 PATH 与环境变量。",
                    tool.name,
                    version_text,
                    record.scope.label()
                ),
                record.scope,
                record.version.clone(),
            )
        };

        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_uninstall = Some((tool_id.to_string(), scope, version));
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_confirm_title(SharedString::from(format!("卸载 {name}")));
            ui.set_confirm_text(SharedString::from(text));
            ui.set_confirm_visible(true);
        }
    }

    pub(super) fn confirm_uninstall(&self) {
        let pending = {
            let inner = self.inner.lock().expect("状态锁");
            inner.pending_uninstall.clone()
        };
        let Some((tool_id, scope, version)) = pending else {
            return;
        };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_confirm_visible(false);
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_uninstall = None;
        }
        self.run_uninstall(&tool_id, scope, version);
    }

    pub(super) fn run_uninstall(
        &self,
        tool_id: &str,
        scope: InstallScope,
        version: Option<String>,
    ) {
        let tool = {
            let inner = self.inner.lock().expect("状态锁");
            match inner.registry.by_id(tool_id) {
                Some(tool) => tool.clone(),
                None => return,
            }
        };
        let task_id = format!("{}-uninstall", tool.id);
        if let Ok(mut inner) = self.inner.lock() {
            inner.retry.insert(
                task_id.clone(),
                RetryAction::Uninstall {
                    tool_id: tool.id.clone(),
                    scope,
                    version: version.clone(),
                },
            );
        }

        let app = self.clone();
        self.runtime.spawn(async move {
            let inner = app.inner.clone();
            let title = format!("卸载 {}（{}）", tool.name, scope_name(scope));
            let tool_for_task = tool.clone();

            let (_status, _snapshot) = app
                .queue
                .run(&task_id, &title, move |context| async move {
                    UninstallService::uninstall(
                        UninstallRequest {
                            tool: &tool_for_task,
                            scope,
                            version: version.clone(),
                        },
                        &context,
                    )
                    .await?;

                    let latest = inner
                        .lock()
                        .map(|guard| guard.latest_versions.clone())
                        .unwrap_or_default();
                    let info = ToolDetector::detect_with_latest(&tool_for_task, &latest).await;
                    if let Ok(mut inner) = inner.lock() {
                        inner.settings.remove_install(&tool_for_task.id);
                        let _ = inner.settings.save(&DataPaths::settings_file());
                        match inner
                            .infos
                            .iter_mut()
                            .find(|item| item.tool.id == tool_for_task.id)
                        {
                            Some(item) => *item = info,
                            None => inner.infos.push(info),
                        }
                    }
                    Ok(())
                })
                .await;

            let inner = app.inner.clone();
            let ui = app.ui.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui.upgrade() {
                    refresh_rows(&ui, &inner);
                    refresh_tasks(&ui, &inner);
                }
            });
        });
    }
}
