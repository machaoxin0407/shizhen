use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;
use shizhen_bt::MagnetReference;
use shizhen_direct::is_likely_direct_url;
use shizhen_platforms::{extract_links, is_known_media_site, site_label};
use tauri::{AppHandle, Emitter, Manager};
use url::Url;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardLinkEvent {
    pub url: String,
    pub urls: Vec<String>,
    pub site: String,
    pub is_magnet: bool,
    pub count: usize,
}

fn is_downloadable_clipboard_link(link: &str) -> bool {
    if MagnetReference::starts(link) || is_known_media_site(link) {
        return true;
    }
    let Ok(u) = Url::parse(link) else {
        return false;
    };
    if is_likely_direct_url(&u) {
        return true;
    }
    let path = u.path().to_ascii_lowercase();
    [
        ".m3u8", ".mpd", ".mp4", ".mkv", ".webm", ".mov", ".flv", ".ts", ".mp3", ".m4a",
        ".flac", ".wav", ".ogg", ".opus", ".torrent", ".zip", ".7z", ".rar", ".iso",
    ]
    .iter()
    .any(|ext| path.ends_with(ext))
}

/// Optional opt-in clipboard link monitor (OFF by default).
/// Only reads clipboard when `enabled` is true; emits a one-click suggestion banner
/// without ever auto-starting a download silently.
pub fn spawn_clipboard_watcher(app: AppHandle, enabled: Arc<AtomicBool>) {
    tauri::async_runtime::spawn(async move {
        let mut last_seen = String::new();
        let mut was_enabled = false;
        loop {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let on = enabled.load(Ordering::Relaxed);
            if !on {
                was_enabled = false;
                continue;
            }
            let Some(text) = read_clipboard_text() else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed.len() > 8192 {
                continue;
            }
            if !was_enabled {
                // Seed current clipboard content when toggled ON so we don't fire on stale text.
                last_seen = trimmed.to_string();
                was_enabled = true;
                continue;
            }
            if trimmed == last_seen {
                continue;
            }
            last_seen = trimmed.to_string();
            // Do not interrupt the user with a clipboard toast when copying inside Shizhen itself
            if app
                .get_webview_window("main")
                .is_some_and(|w| w.is_focused().unwrap_or(false))
            {
                continue;
            }
            let (raw_links, _) = extract_links(trimmed);
            let links: Vec<String> = raw_links
                .into_iter()
                .filter(|u| is_downloadable_clipboard_link(u))
                .collect();
            if let Some(first) = links.first() {
                let is_magnet = MagnetReference::starts(first);
                let site = if is_magnet {
                    "磁力链接".to_string()
                } else {
                    site_label(first)
                };
                let count = links.len();
                let _ = app.emit(
                    "clipboard:link",
                    ClipboardLinkEvent {
                        url: first.clone(),
                        urls: links,
                        site,
                        is_magnet,
                        count,
                    },
                );
            }
        }
    });
}

#[cfg(windows)]
pub(crate) fn read_clipboard_text() -> Option<String> {
    const CF_UNICODETEXT: u32 = 13;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwnd: isize) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardData(format: u32) -> isize;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalLock(hmem: isize) -> *const u16;
        fn GlobalUnlock(hmem: isize) -> i32;
    }
    unsafe {
        if OpenClipboard(0) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let result = if handle != 0 {
            let ptr = GlobalLock(handle);
            if !ptr.is_null() {
                let mut len = 0usize;
                while len < 16384 && *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let s = String::from_utf16_lossy(slice);
                GlobalUnlock(handle);
                Some(s)
            } else {
                None
            }
        } else {
            None
        };
        CloseClipboard();
        result
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn read_clipboard_text() -> Option<String> {
    let out = std::process::Command::new("pbpaste").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn read_clipboard_text() -> Option<String> {
    for (bin, args) in [
        ("wl-paste", &["-n"][..]),
        ("xclip", &["-o", "-selection", "clipboard"][..]),
    ] {
        if let Ok(out) = std::process::Command::new(bin).args(args).output()
            && out.status.success()
        {
            return Some(String::from_utf8_lossy(&out.stdout).into_owned());
        }
    }
    None
}
