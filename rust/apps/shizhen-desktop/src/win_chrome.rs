//! Native Windows 11 Mica backdrop, rounded DWM frame, immersive dark titlebar sync,
//! and Windows system accent color integration (modeled after Ray-lea/Argus).
//!
//! Gracefully falls back on Windows 10, older builds, macOS, and Linux.

use serde::Serialize;
use tauri::WebviewWindow;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemChromeInfo {
    pub mica_supported: bool,
    pub system_dark: bool,
    pub accent_light: String,
    pub accent_dark: String,
    pub accent_on_light: String,
    pub accent_on_dark: String,
    pub always_on_top: bool,
    pub maximized: bool,
}

impl Default for SystemChromeInfo {
    fn default() -> Self {
        Self {
            mica_supported: false,
            system_dark: false,
            accent_light: "#0067c0".into(),
            accent_dark: "#4cc2ff".into(),
            accent_on_light: "#ffffff".into(),
            accent_on_dark: "#00213b".into(),
            always_on_top: false,
            maximized: false,
        }
    }
}

pub fn probe_system_chrome(win: &WebviewWindow, theme_pref: &str) -> SystemChromeInfo {
    let mut info = SystemChromeInfo::default();
    info.maximized = win.is_maximized().unwrap_or(false);

    #[cfg(windows)]
    {
        info.system_dark = read_windows_system_dark();
        if let Some((r, g, b)) = read_windows_accent_rgb() {
            let (light_hex, on_light) = tune_light_accent(r, g, b);
            let (dark_hex, on_dark) = tune_dark_accent(r, g, b);
            info.accent_light = light_hex;
            info.accent_on_light = on_light;
            info.accent_dark = dark_hex;
            info.accent_on_dark = on_dark;
        }
        let effective_dark = match theme_pref {
            "dark" => true,
            "light" => false,
            _ => info.system_dark,
        };
        info.mica_supported = apply_windows_mica(win, effective_dark);
    }

    #[cfg(not(windows))]
    {
        let _ = theme_pref;
    }

    info
}

pub fn apply_window_theme(win: &WebviewWindow, theme_pref: &str) -> bool {
    #[cfg(windows)]
    {
        let effective_dark = match theme_pref {
            "dark" => true,
            "light" => false,
            _ => read_windows_system_dark(),
        };
        apply_windows_dark_flag(win, effective_dark);
        effective_dark
    }
    #[cfg(not(windows))]
    {
        let _ = win;
        theme_pref == "dark"
    }
}

#[cfg(windows)]
fn apply_windows_mica(win: &WebviewWindow, dark: bool) -> bool {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DWMSBT_MAINWINDOW, DWMWCP_ROUND, DwmSetWindowAttribute,
    };

    let Ok(raw_hwnd) = win.hwnd() else {
        return false;
    };
    let hwnd = HWND(raw_hwnd.0);

    unsafe {
        let dark_val: i32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const i32).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&corner).cast::<c_void>(),
            std::mem::size_of_val(&corner) as u32,
        );

        // Request Win11 22H2+ Mica backdrop (matches window-vibrancy: do NOT call
        // DwmExtendFrameIntoClientArea(-1), which causes DWM to paint ghost native
        // minimize/maximize/close buttons through the translucent titlebar when maximized!).
        let backdrop = DWMSBT_MAINWINDOW;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            std::ptr::from_ref(&backdrop).cast::<c_void>(),
            std::mem::size_of_val(&backdrop) as u32,
        )
        .is_ok()
    }
}

#[cfg(windows)]
fn apply_windows_dark_flag(win: &WebviewWindow, dark: bool) {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};

    if let Ok(raw_hwnd) = win.hwnd() {
        let hwnd = HWND(raw_hwnd.0);
        let dark_val: i32 = if dark { 1 } else { 0 };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark_val as *const i32).cast::<c_void>(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
}

#[cfg(windows)]
fn read_hkcu_dword(subkey: &str, value_name: &str) -> Option<u32> {
    use std::ffi::c_void;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::PCWSTR;

    let sub_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(sub_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast::<c_void>()),
            Some(&mut size),
        )
    };
    if status.is_ok() { Some(data) } else { None }
}

#[cfg(windows)]
fn read_windows_system_dark() -> bool {
    read_hkcu_dword(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .map(|v| v == 0)
    .unwrap_or(false)
}

#[cfg(windows)]
fn read_windows_accent_rgb() -> Option<(u8, u8, u8)> {
    // Windows stores DWM AccentColor as 0xAABBGGRR
    let abgr = read_hkcu_dword(r"Software\Microsoft\Windows\DWM", "AccentColor")?;
    let r = (abgr & 0xFF) as u8;
    let g = ((abgr >> 8) & 0xFF) as u8;
    let b = ((abgr >> 16) & 0xFF) as u8;
    // Guard against nearly-achromatic black/white user choices
    if r == g && g == b && !(40..=210).contains(&r) {
        return None;
    }
    Some((r, g, b))
}

#[cfg(windows)]
fn relative_luma(r: u8, g: u8, b: u8) -> f64 {
    (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64) / 255.0
}

#[cfg(windows)]
fn tune_light_accent(r: u8, g: u8, b: u8) -> (String, String) {
    // Keep Light-mode accent deep enough for crisp contrast on #f3f3f3 surfaces
    let luma = relative_luma(r, g, b);
    let factor = if luma > 0.52 { 0.72 } else { 1.0 };
    let rr = (r as f64 * factor).round().clamp(0.0, 255.0) as u8;
    let gg = (g as f64 * factor).round().clamp(0.0, 255.0) as u8;
    let bb = (b as f64 * factor).round().clamp(0.0, 255.0) as u8;
    (format!("#{rr:02x}{gg:02x}{bb:02x}"), "#ffffff".into())
}

#[cfg(windows)]
fn tune_dark_accent(r: u8, g: u8, b: u8) -> (String, String) {
    // Lift Dark-mode accent into WinUI 3's luminous pastel register (like Argus #4cc2ff)
    let mix = |c: u8| -> u8 {
        let lifted = c as f64 + (255.0 - c as f64) * 0.42;
        lifted.round().clamp(0.0, 255.0) as u8
    };
    let (rr, gg, bb) = (mix(r), mix(g), mix(b));
    let on = if relative_luma(rr, gg, bb) > 0.58 {
        "#0b1624".into()
    } else {
        "#ffffff".into()
    };
    (format!("#{rr:02x}{gg:02x}{bb:02x}"), on)
}
