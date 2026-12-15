/// 读取当前用户的系统主题设置。
///
/// 与 Flutter 版一致，跟随 Windows「应用」模式；读取失败按浅色处理。
pub fn is_dark_mode() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey(PERSONALIZE) else {
        return false;
    };
    // AppsUseLightTheme：1 浅色，0 深色。
    let light: u32 = key.get_value("AppsUseLightTheme").unwrap_or(1);
    light == 0
}
