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

        if !flow.inputs.is_empty() {
            self.open_flow_inputs(&flow);
            return;
        }
        self.preview_flow_run(&flow, Vec::new());
    }

    /// 打开流程交互变量输入对话框。
    fn open_flow_inputs(&self, flow: &FlowConfig) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_flow_input = Some(PendingFlowInput {
                flow_id: flow.id.clone(),
                names: flow.inputs.iter().map(|input| input.name.clone()).collect(),
                labels: flow
                    .inputs
                    .iter()
                    .map(|input| input.label.clone())
                    .collect(),
                values: flow
                    .inputs
                    .iter()
                    .map(|input| input.default_value.clone())
                    .collect(),
                placeholders: flow
                    .inputs
                    .iter()
                    .map(|input| input.placeholder.clone())
                    .collect(),
                required: flow.inputs.iter().map(|input| input.required).collect(),
                notice: String::new(),
            });
        }
        self.dispatch(AppEvent::FlowInputChanged);
    }

    /// 更新交互输入值；不刷新界面，避免输入框失去焦点。
    pub(super) fn set_flow_input_value(&self, index: i32, value: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(pending) = inner.pending_flow_input.as_mut() {
                if let Some(slot) = pending.values.get_mut(index.max(0) as usize) {
                    *slot = value.to_string();
                }
            }
        }
    }

    /// 校验必填项并用输入值更新运行前预览。
    pub(super) fn confirm_flow_inputs(&self) {
        let prepared = {
            let Ok(mut inner) = self.inner.lock() else {
                return;
            };
            let Some(pending) = inner.pending_flow_input.as_mut() else {
                return;
            };
            let missing = pending
                .labels
                .iter()
                .enumerate()
                .find(|(index, _)| {
                    pending.required.get(*index).copied().unwrap_or(false)
                        && pending
                            .values
                            .get(*index)
                            .map(|value| value.trim().is_empty())
                            .unwrap_or(true)
                })
                .map(|(_, label)| label.clone());
            if let Some(label) = missing {
                pending.notice = format!("请填写必填变量：{label}");
                None
            } else {
                let flow_id = pending.flow_id.clone();
                let overrides: Vec<(String, String)> = pending
                    .names
                    .iter()
                    .cloned()
                    .zip(pending.values.iter().cloned())
                    .collect();
                let flow = inner.flows.iter().find(|flow| flow.id == flow_id).cloned();
                inner.pending_flow_input = None;
                flow.map(|flow| (flow, overrides))
            }
        };
        self.dispatch(AppEvent::FlowInputChanged);
        match prepared {
            Some((flow, overrides)) => self.preview_flow_run(&flow, overrides),
            None => {
                if let Ok(inner) = self.inner.lock() {
                    if inner.pending_flow_input.is_some() {
                        // 必填项缺失：保持在输入对话框并显示提示。
                        drop(inner);
                        self.dispatch(AppEvent::FlowInputChanged);
                    }
                }
            }
        }
    }

    pub(super) fn cancel_flow_inputs(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_flow_input = None;
        }
        self.dispatch(AppEvent::FlowInputChanged);
    }

    /// 展示运行前预览确认框；`values` 为交互输入值。
    fn preview_flow_run(&self, flow: &FlowConfig, values: Vec<(String, String)>) {
        let mut text = flow::plan_with_variables(flow, &values).preview_text();
        text.push_str("\n\n确认后立即执行，可随时在任务中心取消。");
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending_flow_run = Some((flow.id.clone(), values));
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
    pub(super) fn start_flow_by_id(&self, id: &str, values: Vec<(String, String)>) {
        let flow = {
            let inner = match self.inner.lock() {
                Ok(inner) => inner,
                Err(_) => return,
            };
            inner.flows.iter().find(|flow| flow.id == id).cloned()
        };
        if let Some(flow) = flow {
            self.start_flow(flow, values);
        }
    }

    fn start_flow(&self, flow: FlowConfig, values: Vec<(String, String)>) {
        let tools: Vec<ToolDefinition> = match self.inner.lock() {
            Ok(inner) => inner.registry.tools().to_vec(),
            Err(_) => return,
        };

        let app = self.clone();
        let flow_for_task = flow.clone();
        let title = format!("流程：{}", flow.name);
        let task_id = format!("flow:{}", flow.id);
        if let Ok(mut inner) = self.inner.lock() {
            inner.retry.insert(
                task_id.clone(),
                RetryAction::Flow(flow.id.clone(), values.clone()),
            );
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
                    engine
                        .run_with_variables(&flow_for_task, &context, &values)
                        .await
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

    // 流程交互变量输入对话框
    let (visible, title, labels, values, placeholders, notice) =
        match inner.pending_flow_input.as_ref() {
            Some(pending) => {
                let title = inner
                    .flows
                    .iter()
                    .find(|flow| flow.id == pending.flow_id)
                    .map(|flow| format!("运行流程「{}」", flow.name))
                    .unwrap_or_else(|| "流程变量".to_string());
                (
                    true,
                    title,
                    pending.labels.clone(),
                    pending.values.clone(),
                    pending.placeholders.clone(),
                    pending.notice.clone(),
                )
            }
            None => (
                false,
                String::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                String::new(),
            ),
        };
    ui.set_flow_input_visible(visible);
    ui.set_flow_input_title(SharedString::from(title));
    ui.set_flow_input_labels(string_model(labels));
    ui.set_flow_input_values(string_model(values));
    ui.set_flow_input_placeholders(string_model(placeholders));
    ui.set_flow_input_notice(SharedString::from(notice));
}
