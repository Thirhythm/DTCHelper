//! 屏幕尺寸读取，用于按分辨率收缩窗口。

/// 主屏物理尺寸（像素）。
pub fn primary_size() -> Option<(i32, i32)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
    };

    let (width, height) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    if width <= 0 || height <= 0 {
        None
    } else {
        Some((width, height))
    }
}
