#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod state;

use slint::ComponentHandle;

use dtc_ui::AppWindow;

fn main() -> Result<(), slint::PlatformError> {
    let started = std::time::Instant::now();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("创建后台运行时失败");

    let _ = dtc_core::win::paths::DataPaths::ensure();

    let ui = AppWindow::new()?;
    fit_window(&ui);
    let app = state::App::new(ui.as_weak(), runtime.handle().clone());

    ui.show()?;
    let icon_ui = ui.as_weak();
    // 窗口句柄在事件循环跑起来后才可用，因此推迟设置图标。
    slint::invoke_from_event_loop(move || {
        if let Some(ui) = icon_ui.upgrade() {
            apply_window_icon(&ui);
        }
    })
    .ok();
    let shown = started.elapsed();
    app.start();

    log(&format!("[startup] show {} ms", shown.as_millis()));

    slint::run_event_loop()?;
    drop(runtime);
    Ok(())
}

fn log(line: &str) {
    use std::io::Write;
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
    let _ = stderr.flush();
}

/// 按屏幕尺寸收缩窗口，避免在低分辨率下底部任务栏落在屏幕外。
fn fit_window(ui: &AppWindow) {
    let Some((screen_width, screen_height)) = dtc_core::win::screen::primary_size() else {
        return;
    };
    let scale = ui.window().scale_factor();
    let logical_width = screen_width as f32 / scale;
    let logical_height = screen_height as f32 / scale;
    let width = logical_width.min(1000.0).max(760.0);
    let height = (logical_height - 72.0).min(680.0).max(480.0);
    ui.set_window_width(width);
    ui.set_window_height(height);
    log(&format!(
        "[startup] screen {}x{} scale {} -> window {}x{}",
        screen_width, screen_height, scale, width, height
    ));
}

/// 用 exe 内嵌图标（build.rs 写入，资源 ID 为 1）设置标题栏与任务栏图标。
fn apply_window_icon(ui: &AppWindow) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON,
        SM_CXSMICON, SM_CYICON, SM_CYSMICON, SendMessageW, WM_SETICON,
    };

    const ICON_RESOURCE_ID: usize = 1;

    let window_handle = ui.window().window_handle();
    let Ok(handle) = window_handle.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;

    // SAFETY: 只在窗口创建后调用，图标资源属于本进程 exe。
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        for (kind, cx, cy) in [
            (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
            (ICON_BIG, SM_CXICON, SM_CYICON),
        ] {
            let icon = LoadImageW(
                instance,
                ICON_RESOURCE_ID as _,
                IMAGE_ICON,
                GetSystemMetrics(cx),
                GetSystemMetrics(cy),
                LR_DEFAULTCOLOR,
            );
            if !icon.is_null() {
                SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
            }
        }
    }
}
