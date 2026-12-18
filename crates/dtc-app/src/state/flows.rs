//! 自定义流程：选择、导入、删除、运行与列表刷新。

use super::*;

impl App {
    pub(super) fn select_flow(&self, id: &str) {
        self.dispatch(AppEvent::SelectFlow(id.to_string()));
    }

    pub(super) fn selected_flow(&self) -> Option<FlowConfig> {
        let inner = self.inner.lock().ok()?;
        let id = inner
            .selected_flow
            .clone()
            .or_else(|| inner.flows.first().map(|flow| flow.id.clone()))?;
        inner.flows.iter().find(|flow| flow.id == id).cloned()
    }

    /// 运行前预览：弹出解析后的步骤清单，确认后才真正执行。
    pub(super) fn run_selected_flow(&self) {
        let Some(flow) = self.selected_flow() else {
            return;
        };
        if !flow.is_valid() {
            return;
        }

        let mut text = flow::plan(&flow).preview_text();
        text.push_str("\n\n确认后立即执行，可随时在任务中心取消。");
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_flow_run = Some(flow.id.clone());
            inner.pending_flow_import = None;
            inner.pending_flow_delete = None;
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_confirm_title(SharedString::from(format!("运行流程「{}」？", flow.name)));
            ui.set_confirm_text(SharedString::from(text));
            ui.set_confirm_accept_text(SharedString::from("运行"));
            ui.set_confirm_visible(true);
        }
    }

    /// 按 id 执行已经过预览确认的流程。
    pub(super) fn start_flow_by_id(&self, id: &str) {
        let flow = {
            let inner = match self.inner.lock() {
                Ok(inner) => inner,
                Err(_) => return,
            };
            inner.flows.iter().find(|flow| flow.id == id).cloned()
        };
        if let Some(flow) = flow {
            self.start_flow(flow);
        }
    }

    fn start_flow(&self, flow: FlowConfig) {
        let tools: Vec<ToolDefinition> = match self.inner.lock() {
            Ok(inner) => inner.registry.tools().to_vec(),
            Err(_) => return,
        };

        let app = self.clone();
        let flow_for_task = flow.clone();
        let title = format!("流程：{}", flow.name);
        let task_id = format!("flow:{}", flow.id);
        if let Ok(mut inner) = self.inner.lock() {
            inner
                .retry
                .insert(task_id.clone(), RetryAction::Flow(flow.id.clone()));
        }
        self.runtime.spawn(async move {
            let client_app = app.clone();
            let (_status, _snapshot) = app
                .queue
                .run(&task_id, &title, move |context| async move {
                    let downloads = client_app
                        .download_client()
                        .map_err(|error| TaskError::failed(error.to_string()))?;
                    let engine = FlowEngine::new(&downloads, &tools);
                    engine.run(&flow_for_task, &context).await
                })
                .await;
        });
    }

    /// 导入前先解析并在确认框中列出命令与提权操作。
    pub(super) fn import_flow(&self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("YAML 流程文件", &["yaml", "yml"])
            .pick_file()
        else {
            return;
        };

        match flow::read_flow(&path) {
            Ok(config) => {
                let mut text = flow::plan(&config).preview_text();
                text.push_str("\n\n导入只会复制流程文件，不会立即执行；运行前仍会再次确认。");
                if let Ok(mut inner) = self.inner.lock() {
                    inner.pending_flow_import = Some(path);
                    inner.pending_flow_run = None;
                    inner.pending_flow_delete = None;
                }
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_confirm_title(SharedString::from(format!(
                        "导入流程「{}」？",
                        config.name
                    )));
                    ui.set_confirm_text(SharedString::from(text));
                    ui.set_confirm_accept_text(SharedString::from("导入"));
                    ui.set_confirm_visible(true);
                }
            }
            Err(error) => self.dispatch(AppEvent::FlowNotice(error)),
        }
    }

    /// 复制已经过确认的流程文件到流程目录。
    pub(super) fn confirm_flow_import(&self, source: &std::path::Path) {
        match flow::import_flow(source, &DataPaths::flows_dir()) {
            Ok(flow) => {
                self.dispatch(AppEvent::SelectFlow(flow.id));
                self.reload_flows();
            }
            Err(error) => self.dispatch(AppEvent::FlowNotice(error)),
        }
    }

    pub(super) fn request_delete_flow(&self) {
        let Some(flow) = self.selected_flow() else {
            return;
        };
        if flow.builtin {
            return;
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_flow_delete = Some(flow.id.clone());
            inner.pending_flow_run = None;
            inner.pending_flow_import = None;
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_confirm_title(SharedString::from(format!("删除「{}」？", flow.name)));
            ui.set_confirm_text(SharedString::from("流程文件将被删除。"));
            ui.set_confirm_accept_text(SharedString::from("删除"));
            ui.set_confirm_visible(true);
        }
    }

    pub(super) fn delete_flow_by_id(&self, id: &str) {
        let flow = match self.inner.lock() {
            Ok(inner) => inner.flows.iter().find(|flow| flow.id == id).cloned(),
            Err(_) => None,
        };
        if let Some(flow) = flow {
            if let Err(error) = flow::delete_flow(&flow) {
                if let Ok(mut inner) = self.inner.lock() {
                    inner.flow_notice = error;
                }
            }
        }
        if let Ok(mut inner) = self.inner.lock() {
            if inner.selected_flow.as_deref() == Some(id) {
                inner.selected_flow = None;
            }
        }
        self.reload_flows();
    }

    pub(super) fn reload_flows(&self) {
        let flows = flow::load_flows(&DataPaths::flows_dir());
        if let Ok(mut inner) = self.inner.lock() {
            inner.flows = flows;
            let selected_exists = inner
                .selected_flow
                .as_ref()
                .map(|id| inner.flows.iter().any(|flow| &flow.id == id))
                .unwrap_or(false);
            if !selected_exists {
                inner.selected_flow = None;
            }
        }
        self.dispatch(AppEvent::FlowsChanged);
    }
}

pub(super) fn refresh_flows(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };

    let rows: Vec<FlowRow> = inner
        .flows
        .iter()
        .map(|flow| FlowRow {
            id: SharedString::from(flow.id.clone()),
            name: SharedString::from(flow.name.clone()),
            steps: flow.steps.len() as i32,
            has_error: flow.has_errors(),
            builtin: flow.builtin,
        })
        .collect();
    ui.set_flows(ModelRc::new(VecModel::from(rows)));
    ui.set_flow_notice(SharedString::from(inner.flow_notice.clone()));

    let selected = inner
        .selected_flow
        .clone()
        .or_else(|| inner.flows.first().map(|flow| flow.id.clone()));
    ui.set_selected_flow_id(SharedString::from(selected.clone().unwrap_or_default()));

    let flow = selected.and_then(|id| inner.flows.iter().find(|flow| flow.id == id));
    match flow {
        Some(flow) => {
            ui.set_selected_flow_name(SharedString::from(flow.name.clone()));
            ui.set_flow_runnable(flow.is_valid());
            ui.set_flow_deletable(!flow.builtin);
            let issues: Vec<&str> = flow
                .issues
                .iter()
                .filter(|issue| issue.is_error)
                .map(|issue| issue.message.as_str())
                .collect();
            ui.set_flow_issues(SharedString::from(issues.join("\n")));
            let steps: Vec<FlowStepRow> = flow
                .steps
                .iter()
                .enumerate()
                .map(|(index, step)| FlowStepRow {
                    index: index as i32,
                    name: SharedString::from(step.name.clone()),
                    summary: SharedString::from(step.summary()),
                    kind: SharedString::from(step.kind.to_uppercase()),
                })
                .collect();
            ui.set_flow_steps(ModelRc::new(VecModel::from(steps)));
        }
        None => {
            ui.set_selected_flow_name(SharedString::default());
            ui.set_flow_runnable(false);
            ui.set_flow_deletable(false);
            ui.set_flow_issues(SharedString::default());
            ui.set_flow_steps(ModelRc::new(VecModel::from(Vec::<FlowStepRow>::new())));
        }
    }
}
