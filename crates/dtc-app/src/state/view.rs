//! 列表与设置页的模型构建、布局列数与图标解码。

use super::*;
use slint::Model;

thread_local! {
    /// 首页与安装页的行模型。刷新时沿用同一模型实例，避免 ListView 重置滚动状态。
    static ROW_MODELS: RefCell<Option<RowModels>> = const { RefCell::new(None) };
}

struct RowModels {
    home: ModelRc<ListRow>,
    install: ModelRc<ListRow>,
}

pub(super) fn apply_theme(ui: &AppWindow) {
    let dark = dtc_core::win::theme::is_dark_mode();
    ui.set_dark_mode(dark);
}

pub(super) fn issues_text(inner: &Arc<Mutex<Inner>>) -> SharedString {
    let Ok(inner) = inner.lock() else {
        return SharedString::default();
    };
    if inner.registry.issues().is_empty() {
        return SharedString::default();
    }
    SharedString::from(format!(
        "{} 个工具链配置无效，已跳过",
        inner.registry.issues().len()
    ))
}

pub(super) fn refresh_settings(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };
    ui.set_auto_clear_cache(inner.settings.auto_clear_download_cache);
    ui.set_mirror_order(SharedString::from(
        inner.settings.mirror_fallback_order.join(", "),
    ));
    ui.set_mirror_stats(SharedString::from(dtc_core::mirror_stats::summary(6)));
    ui.set_download_retries(SharedString::from(
        inner.settings.download_retries.to_string(),
    ));
    ui.set_download_retry_delay(SharedString::from(
        inner.settings.download_retry_base_delay_ms.to_string(),
    ));
    ui.set_cache_text(SharedString::from(cache_text(inner.cache_size)));
    ui.set_root_path(SharedString::from(path_text(DataPaths::root())));
    ui.set_config_path(SharedString::from(path_text(DataPaths::tool_configs_dir())));
    ui.set_flows_path(SharedString::from(path_text(DataPaths::flows_dir())));
    ui.set_downloads_path(SharedString::from(path_text(DataPaths::downloads_dir())));
    ui.set_logs_path(SharedString::from(path_text(DataPaths::logs_dir())));
    ui.set_toolchains_path(SharedString::from(path_text(DataPaths::toolchains_dir())));
}

pub(super) fn cache_text(size: u64) -> String {
    if size == 0 {
        "缓存为空".to_string()
    } else {
        format!("已占用 {}", dtc_core::install::format_bytes(size))
    }
}

pub(super) fn path_text(path: PathBuf) -> String {
    path.to_string_lossy().to_string()
}

pub(super) fn refresh_rows(ui: &AppWindow, inner: &Arc<Mutex<Inner>>) {
    let Ok(inner) = inner.lock() else {
        return;
    };
    ui.set_columns(inner.columns as i32);
    let install_rows = build_rows(&inner, false);
    let home_rows = build_rows(&inner, true);
    ui.set_home_empty(home_rows.is_empty());
    // 搜索或筛选后一个工具都没有时，单独给安装页一个空状态提示。
    let has_tool_group = install_rows.iter().any(|row| row.kind == 0);
    let filtered = !inner.search_text.is_empty() || inner.installed_only;
    ui.set_install_empty(!has_tool_group && filtered);

    let (home, install) = ROW_MODELS.with(|models| {
        let mut models = models.borrow_mut();
        let models = models.get_or_insert_with(|| RowModels {
            home: ModelRc::new(VecModel::from(Vec::<ListRow>::new())),
            install: ModelRc::new(VecModel::from(Vec::<ListRow>::new())),
        });
        sync_row_model(&models.home, home_rows);
        sync_row_model(&models.install, install_rows);
        (models.home.clone(), models.install.clone())
    });
    if ui.get_home_rows() != home {
        ui.set_home_rows(home);
    }
    if ui.get_install_rows() != install {
        ui.set_install_rows(install);
    }
}

/// 任务进度只影响单张工具卡片：按工具 id 定位并就地更新对应行，避免重建两页列表。
pub(super) fn refresh_tool_row(inner: &Arc<Mutex<Inner>>, tool_id: &str) {
    let Ok(inner) = inner.lock() else {
        return;
    };
    let Some(tool) = inner
        .registry
        .tools()
        .iter()
        .find(|tool| tool.id == tool_id)
    else {
        return;
    };
    let record = inner.settings.install_of(&tool.id);
    let next = tool_row(tool, &inner, record);
    ROW_MODELS.with(|models| {
        let models = models.borrow();
        let Some(models) = models.as_ref() else {
            return;
        };
        for model in [&models.home, &models.install] {
            let Some(vec_model) = model.as_any().downcast_ref::<VecModel<ListRow>>() else {
                continue;
            };
            for row_index in 0..vec_model.row_count() {
                let Some(row) = vec_model.row_data(row_index) else {
                    continue;
                };
                if row.kind != 1 {
                    continue;
                }
                let Some(tools) = row.tools.as_any().downcast_ref::<VecModel<ToolRow>>() else {
                    continue;
                };
                for col in 0..tools.row_count() {
                    let Some(current) = tools.row_data(col) else {
                        continue;
                    };
                    if current.id == next.id && current != next {
                        tools.set_row_data(col, next.clone());
                    }
                }
            }
        }
    });
}

/// 就地更新行模型：结构不变时逐行写入数据。
/// 整体替换模型会让 ListView 清空内部布局状态（偏移、行高缓存），下载进度这类高频刷新
/// 会导致列表跳动并无法滚动，因此只在行结构真的变化时才整体替换。
fn sync_row_model(model: &ModelRc<ListRow>, rows: Vec<ListRow>) {
    let Some(vec_model) = model.as_any().downcast_ref::<VecModel<ListRow>>() else {
        return;
    };
    let same_shape = vec_model.row_count() == rows.len()
        && rows.iter().enumerate().all(|(index, next)| {
            vec_model
                .row_data(index)
                .is_some_and(|current| same_row_shape(&current, next))
        });
    if !same_shape {
        vec_model.set_vec(rows);
        return;
    }
    for (index, next) in rows.into_iter().enumerate() {
        let Some(current) = vec_model.row_data(index) else {
            continue;
        };
        sync_tool_rows(&current.tools, &next.tools);
        if current.kind != next.kind
            || current.title != next.title
            || current.count != next.count
            || current.expanded != next.expanded
        {
            vec_model.set_row_data(
                index,
                ListRow {
                    kind: next.kind,
                    title: next.title,
                    count: next.count,
                    expanded: next.expanded,
                    tools: current.tools.clone(),
                },
            );
        }
    }
}

/// 行的类型、工具数量与工具顺序都一致时，才可以原地更新而不重建行。
fn same_row_shape(current: &ListRow, next: &ListRow) -> bool {
    current.kind == next.kind
        && current.tools.row_count() == next.tools.row_count()
        && (0..next.tools.row_count()).all(|index| {
            current.tools.row_data(index).map(|row| row.id)
                == next.tools.row_data(index).map(|row| row.id)
        })
}

/// 单个工具卡片就地更新，仅写入有变化的行。
fn sync_tool_rows(current: &ModelRc<ToolRow>, next: &ModelRc<ToolRow>) {
    for index in 0..next.row_count() {
        let Some(next_row) = next.row_data(index) else {
            continue;
        };
        if current.row_data(index).is_some_and(|row| row == next_row) {
            continue;
        }
        current.set_row_data(index, next_row);
    }
}

pub(super) fn build_rows(inner: &Inner, only_installed: bool) -> Vec<ListRow> {
    let mut rows: Vec<ListRow> = Vec::new();
    let collapsed = if only_installed {
        &inner.home_collapsed
    } else {
        &inner.install_collapsed
    };
    let query = inner.search_text.to_lowercase();
    let searching = !query.is_empty();

    // 按类别固定顺序聚合全部工具：配置文件里的 order 可能让同类工具分散在列表中。
    for category in Category::ALL {
        let mut tools: Vec<(&ToolDefinition, Option<&dtc_core::settings::InstallRecord>)> = inner
            .registry
            .tools()
            .iter()
            .filter(|tool| tool.category == category)
            .filter(|tool| !searching || tool_matches(tool, &query))
            .filter_map(|tool| {
                let record = inner.settings.install_of(&tool.id);
                if only_installed {
                    record.as_ref()?;
                } else if inner.installed_only && !tool_installed(inner, tool) {
                    return None;
                }
                Some((tool, record))
            })
            .collect();
        if tools.is_empty() {
            continue;
        }
        if inner.sort_by_name {
            tools.sort_by(|left, right| {
                left.0.name.to_lowercase().cmp(&right.0.name.to_lowercase())
            });
        }

        let label = category.label().to_string();
        // 搜索时展开所有命中分类，避免结果被折叠隐藏。
        let expanded = searching || !collapsed.contains(&label);
        rows.push(ListRow {
            kind: 0,
            title: SharedString::from(label),
            count: tools.len() as i32,
            tools: no_tools(),
            expanded,
        });
        if !expanded {
            continue;
        }

        // 每行卡片数随窗口宽度变化，按当前列数切块。
        let columns = inner.columns.max(1);
        let tool_rows: Vec<ToolRow> = tools
            .into_iter()
            .map(|(tool, record)| tool_row(tool, inner, record))
            .collect();
        for chunk in tool_rows.chunks(columns) {
            rows.push(ListRow {
                kind: 1,
                title: SharedString::default(),
                count: 0,
                tools: ModelRc::new(VecModel::from(chunk.to_vec())),
                expanded: true,
            });
        }
    }

    // 安装页底部内嵌自定义流程区，与 Flutter 版安装页结构一致。
    if !only_installed {
        rows.push(ListRow {
            kind: 2,
            title: SharedString::from("自定义流程"),
            count: 0,
            tools: no_tools(),
            expanded: inner.flows_expanded,
        });
        if inner.flows_expanded {
            rows.push(ListRow {
                kind: 3,
                title: SharedString::default(),
                count: 0,
                tools: no_tools(),
                expanded: true,
            });
        }
    }

    rows
}

/// 搜索匹配：名称、标识、描述与分类名，忽略大小写。
pub(super) fn tool_matches(tool: &ToolDefinition, query: &str) -> bool {
    tool.name.to_lowercase().contains(query)
        || tool.id.to_lowercase().contains(query)
        || tool.description.to_lowercase().contains(query)
        || tool.category.label().to_lowercase().contains(query)
}

/// 本机已安装：本应用安装记录，或检测到外部安装。
pub(super) fn tool_installed(inner: &Inner, tool: &ToolDefinition) -> bool {
    if inner.settings.install_of(&tool.id).is_some() {
        return true;
    }
    inner
        .infos
        .iter()
        .any(|info| info.tool.id == tool.id && info.is_installed())
}

pub(super) fn no_tools() -> ModelRc<ToolRow> {
    ModelRc::new(VecModel::from(Vec::new()))
}

/// 侧边栏 176px + 内容区左右内边距 24px * 2；卡片最小宽度 320px，最多 4 列。
pub(super) fn column_count(width: f32) -> usize {
    const CHROME_WIDTH: f32 = 176.0 + 48.0;
    const MIN_CARD_WIDTH: f32 = 320.0;
    let available = width - CHROME_WIDTH;
    if available < MIN_CARD_WIDTH {
        return 1;
    }
    ((available / MIN_CARD_WIDTH) as usize).clamp(1, 4)
}

pub(super) fn tool_row(
    tool: &ToolDefinition,
    inner: &Inner,
    record: Option<&dtc_core::settings::InstallRecord>,
) -> ToolRow {
    let info = inner.infos.iter().find(|item| item.tool.id == tool.id);
    let checking = info.is_none();
    let installed = info.map(|item| item.is_installed()).unwrap_or(false);
    let outdated = info
        .map(|item| item.state == ToolchainState::Outdated)
        .unwrap_or(false);
    let state = if checking {
        3
    } else if outdated {
        2
    } else if installed {
        1
    } else {
        0
    };
    let version = info
        .and_then(|item| item.version.clone())
        .or_else(|| record.and_then(|item| item.version.clone()))
        .unwrap_or_default();
    let path = info
        .and_then(|item| item.executable_path.clone())
        .unwrap_or_default();
    let source = info
        .and_then(|item| item.source.clone())
        .unwrap_or_default();
    let message = info
        .and_then(|item| item.message.clone())
        .unwrap_or_default();

    let icon = inner
        .icons
        .get(&tool.id)
        .and_then(|bytes| icon_image(&tool.id, bytes));
    let has_icon = icon.is_some();

    let active_task = inner.tasks.iter().find(|task| {
        task.id == tool.id && matches!(task.status, TaskStatus::Queued | TaskStatus::Running)
    });

    ToolRow {
        id: SharedString::from(tool.id.clone()),
        name: SharedString::from(tool.name.clone()),
        state,
        version: SharedString::from(version),
        source: SharedString::from(source),
        path: SharedString::from(path),
        message: SharedString::from(message),
        installed,
        outdated,
        can_uninstall: record.is_some(),
        checking,
        active: active_task.is_some(),
        progress: active_task.and_then(|task| task.progress).unwrap_or(0.0) as f32,
        task_message: active_task
            .map(|task| SharedString::from(task.message.clone()))
            .unwrap_or_default(),
        icon: icon.unwrap_or_default(),
        has_icon,
    }
}

/// 界面线程内按工具 id 惰性解码 SVG 图标。
pub(super) fn icon_image(id: &str, bytes: &[u8]) -> Option<slint::Image> {
    ICON_CACHE.with(|cache| {
        if let Some(cached) = cache.borrow().get(id) {
            return cached.clone();
        }
        let image = slint::Image::load_from_svg_data(bytes).ok();
        cache.borrow_mut().insert(id.to_string(), image.clone());
        image
    })
}

pub(super) fn string_model(values: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        values
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

pub(super) fn bool_model(values: Vec<bool>) -> ModelRc<bool> {
    ModelRc::new(VecModel::from(values))
}

pub(super) fn empty_string_model() -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(Vec::<SharedString>::new()))
}
