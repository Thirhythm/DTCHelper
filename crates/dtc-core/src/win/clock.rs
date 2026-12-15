//! 本地时钟读取（日志时间戳）。

/// 返回本地时间的时分秒。
pub fn local_hms() -> (u16, u16, u16) {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;

    let mut time: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut time) };
    (time.wHour, time.wMinute, time.wSecond)
}
