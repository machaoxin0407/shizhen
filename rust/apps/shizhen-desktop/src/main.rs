#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_update;
mod clipboard;
mod commands;
#[cfg(windows)]
mod mcp_queue;
mod location;
mod sniffer;
mod state;
mod tray;
mod win_chrome;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use shizhen_model::{Job, MediaKind, Phase, Target, Transfer};
use shizhen_probe::probe_file;
use state::AppState;
use tauri::{Emitter, Manager, WindowEvent};
use uuid::Uuid;

fn extract_external_args(args: &[String]) -> Vec<String> {
    args.iter()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .filter(|a| {
            let low = a.to_ascii_lowercase();
            (low.ends_with(".torrent") && Path::new(a).is_file())
                || low.starts_with("http://")
                || low.starts_with("https://")
                || low.starts_with("magnet:?")
        })
        .cloned()
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--shizhen-upgrade-helper") {
        std::process::exit(app_update::run_helper());
    }
    let verify_sniffer = args
        .iter()
        .position(|a| a == "--verify-sniffer")
        .and_then(|i| Some((args.get(i + 1)?.clone(), args.get(i + 2)?.clone())));

    let initial_external = if verify_sniffer.is_some() {
        vec![]
    } else {
        extract_external_args(&args)
    };
    let app_state = AppState::initialize(initial_external);
    let state_setup = app_state.clone();
    let state_close = app_state.clone();

    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init());

    // Enable single-instance lock + .torrent / URL argv forwarding in normal desktop mode
    if verify_sniffer.is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            tray::restore_main_window(app);
            let items = extract_external_args(&argv);
            if !items.is_empty() {
                let _ = app.emit("app:external-open", items);
            }
        }));
    }

    builder
        .manage(app_state)
        .on_window_event(move |win, event| {
            if win.label() == "main" {
                match event {
                    WindowEvent::CloseRequested { api, .. } => {
                        let close_to_tray = state_close.prefs.lock().unwrap().close_to_tray;
                        if close_to_tray && !state_close.quitting.load(Ordering::SeqCst) {
                            api.prevent_close();
                            let _ = win.hide();
                        } else {
                            state_close.pause_all_jobs(win.app_handle());
                            state_close.sniffer.close(win.app_handle());
                        }
                    }
                    WindowEvent::Resized(_) => {
                        if let Ok(is_max) = win.is_maximized() {
                            let mut info = state_close.chrome_info.write().unwrap();
                            if info.maximized != is_max {
                                info.maximized = is_max;
                                let _ = win.app_handle().emit("window:maximized", is_max);
                            }
                        }
                    }
                    _ => {}
                }
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            state_setup.spawn_scheduler(handle.clone());
            state_setup.spawn_telemetry(handle.clone());

            if verify_sniffer.is_none() {
                #[cfg(windows)]
                mcp_queue::start(handle.clone(),state_setup.clone());
                if let Some(main_win) = app.get_webview_window("main") {
                    let theme_pref = state_setup.prefs.lock().unwrap().theme.clone();
                    let chrome = win_chrome::probe_system_chrome(&main_win, &theme_pref);
                    *state_setup.chrome_info.write().unwrap() = chrome;
                }
                let _ = tray::setup_tray(&handle, state_setup.clone());
                clipboard::spawn_clipboard_watcher(
                    handle.clone(),
                    state_setup.clipboard_enabled.clone(),
                );
            }

            if let Some((target_url, out_dir)) = verify_sniffer {
                if let Some(main_win) = app.get_webview_window("main") {
                    let _ = main_win.hide();
                }
                let st = state_setup.clone();
                tauri::async_runtime::spawn(async move {
                    let exit_code =
                        match run_sniffer_self_test(&handle, &st, &target_url, &out_dir).await {
                            Ok(msg) => {
                                let _ = fs::write(
                                    PathBuf::from(&out_dir).join("verify_result.txt"),
                                    format!("PASS: {msg}\n"),
                                );
                                0
                            }
                            Err(err) => {
                                let _ = fs::write(
                                    PathBuf::from(&out_dir).join("verify_result.txt"),
                                    format!("FAIL: {err}\n"),
                                );
                                1
                            }
                        };
                    handle.exit(exit_code);
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::bootstrap,
            app_update::open_project,
            app_update::check_app_update,
            app_update::prepare_app_update,
            app_update::cancel_app_update,
            app_update::app_ready,
            commands::view_queue_dashboard,
            commands::view_completed,
            commands::view_inspect_job,
            commands::view_group_formats,
            commands::sync_window_theme,
            commands::window_start_dragging,
            commands::window_minimize,
            commands::window_toggle_maximize,
            commands::window_close,
            commands::window_set_always_on_top,
            commands::parse_links,
            commands::preview_template,
            commands::read_clipboard,
            commands::read_text_file,
            commands::inspect_url,
            commands::inspect_magnet,
            commands::cancel_inspect,
            commands::get_job_magnet_catalog,
            commands::update_magnet_job_files,
            commands::import_torrent_file,
            commands::validate_clip_range,
            commands::enqueue_job,
            commands::pause_job,
            commands::resume_job,
            commands::pause_all,
            commands::resume_all,
            commands::retry_failed,
            commands::remove_job,
            commands::clear_completed,
            commands::view_cookie_profiles,
            commands::add_cookie_profile,
            commands::toggle_cookie_profile,
            commands::rename_cookie_profile,
            commands::remove_cookie_profile,
            commands::update_prefs,
            commands::setup_engines,
            commands::check_engine_update,
            commands::apply_engine_update,
            commands::export_diagnostics,
            commands::trigger_post_action,
            commands::get_supported_sites,
            commands::open_path,
            commands::reveal_in_folder,
            commands::sniffer_open,
            commands::sniffer_close,
            commands::sniffer_toggle_mute,
            commands::sniffer_focus,
            commands::sniffer_back,
            commands::sniffer_reload,
            commands::sniffer_status,
            commands::sniffer_inspect_candidate,
            commands::sniffer_rebind_job,
        ])
        .run(tauri::generate_context!())
        .expect("error while running 拾帧");
}

async fn run_sniffer_self_test(
    app: &tauri::AppHandle,
    state: &Arc<AppState>,
    url: &str,
    out_dir: &str,
) -> std::result::Result<String, String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("mkdir failed: {e}"))?;

    // Exercise the REAL frontend IPC command (`sniffer_open`) from the main WebView to catch
    // any Windows main-thread WebviewWindowBuilder deadlock regressions!
    if let Some(main_win) = app.get_webview_window("main") {
        let js_url = serde_json::to_string(url).map_err(|e| e.to_string())?;
        let script = format!(
            "(() => {{ \
               if (!window.__szTestInvoked && window.__TAURI__?.core?.invoke) {{ \
                 window.__szTestInvoked = true; \
                 window.__TAURI__.core.invoke('sniffer_open', {{ url: {js_url} }}).catch(e => {{ \
                   window.__szTestErr = String(e); \
                 }}); \
               }} \
             }})();"
        );
        for _ in 0..40 {
            let _ = main_win.eval(&script);
            if app.get_webview_window(sniffer::SNIFFER_LABEL).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if app.get_webview_window(sniffer::SNIFFER_LABEL).is_none() {
            return Err("通过前端 IPC 调用 sniffer_open 后未能打开隐私识别窗口（可能发生死锁）".into());
        }
    } else {
        let sniffer = state.sniffer.clone();
        let data_dir = state.data_dir.clone();
        let app_c = app.clone();
        let url_c = url.to_string();
        tokio::task::spawn_blocking(move || sniffer.open_or_navigate(&app_c, &data_dir, &url_c, None, true))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
    }

    let mut chosen_url = None;
    for _ in 0..120 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let list = state.sniffer.catalog.candidates(false);
        if let Some(first) = list.first() {
            chosen_url = Some(first.url.clone());
            break;
        }
    }
    let cand_url = chosen_url.ok_or_else(|| "超时未嗅探到网页媒体源（可能发生了窗口死锁或白屏）".to_string())?;
    let mut pm = state
        .sniffer
        .build_page_media(app, &cand_url, None)
        .map_err(|e| e.to_string())?;
    let target = Target {
        url: url.to_string(),
        item: None,
        from_page: true,
    };
    let engine = state.engine.read().unwrap().clone();
    let probe = engine
        .inspect(&target, 0, Some(&mut pm))
        .await
        .map_err(|e| format!("inspect failed: {e}"))?;
    let vid_q = probe
        .formats
        .into_iter()
        .find(|q| q.effective_kind() == MediaKind::Video)
        .ok_or_else(|| "no video format".to_string())?;

    let job = Job {
        id: Uuid::new_v4(),
        source: target,
        title: "WebView2_InPrivate_Test".into(),
        author: String::new(),
        site: String::new(),
        filename_template: String::new(),
        quality: vid_q,
        magnet: None,
        direct: None,
        gallery: None,
        companions: None,
        clip: None,
        thumbnail: String::new(),
        directory: out_dir.to_string(),
        duration: String::new(),
        phase: Phase::Downloading,
        error: String::new(),
        percent: 0.0,
        file_path: String::new(),
        file_size: 0,
        saved_pixels: 0,
        saved_duration: String::new(),
        companion_files: vec![],
        completed_at: None, mcp: false, transient: false,
    };

    let saved = engine
        .download(&job, Arc::new(|_: Transfer| {}), Some(&pm))
        .await
        .map_err(|e| format!("download failed: {e}"))?;
    let info = probe_file(std::path::Path::new(&saved.path)).map_err(|e| e.to_string())?;

    state.jobs.lock().unwrap().push(job);
    state.persist();
    state.sniffer.close(app);

    // Verify the sniffer window actually closes cleanly (not stuck / unclosable!)
    let mut closed_ok = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if app.get_webview_window(sniffer::SNIFFER_LABEL).is_none() {
            closed_ok = true;
            break;
        }
    }
    if !closed_ok {
        return Err("隐私识别窗口关闭超时（窗口未能销毁）".into());
    }

    let state_txt = fs::read_to_string(state.data_dir.join("state.json")).unwrap_or_default();
    if state_txt.contains("sz_token")
        || state_txt.contains("secret123")
        || state_txt.contains("aes.key")
    {
        return Err("PRIVACY VIOLATION: session cookie or AES key leaked into state.json!".into());
    }
    if info.pixels != 720 || info.duration != "00:06" {
        return Err(format!(
            "unexpected probe result: {}p {}",
            info.pixels, info.duration
        ));
    }
    let hits = state.sniffer.browser_fetch_hits.load(Ordering::Relaxed);
    if hits == 0 {
        return Err("browser_fetch 未被实际命中（全部退回了普通 HTTP）".into());
    }
    Ok(format!(
        "sniffed={} saved={} ({}p, {}, browser_fetch_hits={}, zero leak)",
        cand_url, saved.path, info.pixels, info.duration, hits
    ))
}
