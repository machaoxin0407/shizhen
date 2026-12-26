use std::sync::Arc;
use std::sync::atomic::Ordering;

use shizhen_model::display;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};
use tauri_plugin_notification::NotificationExt;

use crate::state::AppState;

pub const TRAY_ID: &str = "shizhen-tray";

pub fn setup_tray(app: &AppHandle, state: Arc<AppState>) -> tauri::Result<()> {
    let show_i = MenuItem::with_id(app, "tray_show", "显示拾帧主窗口", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let pause_i = MenuItem::with_id(app, "tray_pause_all", "全部暂停", true, None::<&str>)?;
    let resume_i = MenuItem::with_id(app, "tray_resume_all", "全部继续", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_i = MenuItem::with_id(app, "tray_quit", "退出拾帧", true, None::<&str>)?;

    let menu = Menu::with_items(app, &[&show_i, &sep1, &pause_i, &resume_i, &sep2, &quit_i])?;
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("拾帧 · 全能下载器")
        .show_menu_on_left_click(false);

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let state_menu = state.clone();
    builder
        .on_menu_event(move |app, ev| match ev.id.as_ref() {
            "tray_show" => restore_main_window(app),
            "tray_pause_all" => state_menu.pause_all_jobs(app),
            "tray_resume_all" => state_menu.resume_all_jobs(app),
            "tray_quit" => {
                state_menu.quitting.store(true, Ordering::SeqCst);
                state_menu.pause_all_jobs(app);
                state_menu.sniffer.close(app);
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, ev| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                restore_main_window(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

pub fn restore_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

pub fn update_tray_tooltip(app: &AppHandle, active_jobs: usize, total_speed_bps: f64) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let text = if active_jobs > 0 {
        if total_speed_bps > 1.0 {
            format!(
                "拾帧 · {} 个任务进行中 · {}/s",
                active_jobs,
                display::size(total_speed_bps)
            )
        } else {
            format!("拾帧 · {active_jobs} 个任务进行中")
        }
    } else {
        "拾帧 · 全能下载器".to_string()
    };
    let _ = tray.set_tooltip(Some(&text));
}

pub fn send_notification(app: &AppHandle, title: &str, body: &str) {
    if crate::state::test_home().is_some() {
        return;
    }
    let _ = app.notification().builder().title(title).body(body).show();
}

pub fn execute_post_action(action: &str, directory: &str) {
    // Isolated desktop tests exercise the countdown, never OS power or shell actions.
    if crate::state::test_home().is_some() {
        return;
    }
    match action {
        "open_dir" => {
            if !directory.trim().is_empty() && std::path::Path::new(directory).exists() {
                #[cfg(windows)]
                {
                    let _ = std::process::Command::new("explorer").arg(directory).spawn();
                }
                #[cfg(target_os = "macos")]
                {
                    let _ = std::process::Command::new("open").arg(directory).spawn();
                }
                #[cfg(all(unix, not(target_os = "macos")))]
                {
                    let _ = std::process::Command::new("xdg-open").arg(directory).spawn();
                }
            }
        }
        "sleep" => {
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("rundll32.exe")
                    .args(["powrprof.dll,SetSuspendState", "0,1,0"])
                    .spawn();
            }
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("pmset").arg("sleepnow").spawn();
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let _ = std::process::Command::new("systemctl").arg("suspend").spawn();
            }
        }
        "shutdown" => {
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("shutdown")
                    .args(["/s", "/t", "5"])
                    .spawn();
            }
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("osascript")
                    .args(["-e", "tell app \"System Events\" to shut down"])
                    .spawn();
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let _ = std::process::Command::new("systemctl").arg("poweroff").spawn();
            }
        }
        _ => {}
    }
}
