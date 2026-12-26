use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};
use shizhen_bt::{MagnetReference, storage as bt_storage};
use shizhen_direct::output::{clean_work_dir, file_title, is_symlink, preview_filename_template, work_dir};
use shizhen_engine::VideoEngine;
use shizhen_engine::cookies::detect_domain_conflicts;
use shizhen_engine::diagnostics::build_diagnostic_report;
use shizhen_engine::updater::{
    EngineUpdateInfo, EngineUpdateResult, check_yt_dlp_update, update_yt_dlp,
};
use shizhen_model::{
    ClipRange, CompanionOptions, CookieProfile, DirectMeta, GallerySelection, Job, MagnetSelection,
    MediaKind, Phase, Preferences, ProbeResult, Quality, Target, display,
};
use shizhen_platforms::{extract_links, site_label};
use shizhen_view_logic::{
    CompletedViewVm, QualityGroupsVm, QueueDashboardVm, TaskInspectorVm, build_task_inspector,
    filter_completed, group_qualities,
};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;

use crate::sniffer::SnifferStatusDto;
use crate::state::AppState;
use crate::tray;
use crate::win_chrome::{self, SystemChromeInfo};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapDto {
    pub app_version: &'static str,
    pub prefs: Preferences,
    pub jobs: Vec<Job>,
    pub engine_ready: bool,
    pub portable_setup: bool,
    pub engine_version: String,
    pub js_runtime: String,
    pub data_dir: String,
    pub default_dir: String,
    pub pending_external: Vec<String>,
    pub chrome: SystemChromeInfo,
    pub dashboard: QueueDashboardVm,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedLinkDto {
    pub url: String,
    pub site: String,
    pub is_magnet: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractResultDto {
    pub links: Vec<ExtractedLinkDto>,
    pub invalid_magnets: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagnetFileDto {
    pub index: usize,
    pub path: String,
    pub bytes: i64,
    pub size: String,
    pub is_video: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagnetCatalogDto {
    pub url: String,
    pub name: String,
    pub version: String,
    pub discovery: String,
    pub total_bytes: i64,
    pub total_size: String,
    pub files: Vec<MagnetFileDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueRequest {
    pub source: Target,
    pub title: String,
    pub author: Option<String>,
    pub site: Option<String>,
    pub quality: Quality,
    pub directory: Option<String>,
    pub thumbnail: Option<String>,
    pub duration: Option<String>,
    pub magnet: Option<MagnetSelection>,
    pub direct: Option<DirectMeta>,
    pub gallery: Option<GallerySelection>,
    pub companions: Option<CompanionOptions>,
    pub clip: Option<ClipRange>,
    pub sniffer_candidate_url: Option<String>,
}

#[tauri::command]
pub async fn bootstrap(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<BootstrapDto, String> {
    let engine = state.engine.read().unwrap().clone();
    let ready = engine.ready();
    let version = if ready {
        engine.version().await.unwrap_or_default()
    } else {
        String::new()
    };
    let js_runtime = match engine.js_runtime() {
        Some(("quickjs", _)) => "QuickJS-NG (1.89 MB)".into(),
        Some(("deno", _)) => "Deno".into(),
        _ => "未就绪".into(),
    };
    let pending_external = std::mem::take(&mut *state.pending_external.lock().unwrap());
    let mut chrome = state.chrome_info.read().unwrap().clone();
    if let Some(win) = app.get_webview_window("main") {
        chrome.maximized = win.is_maximized().unwrap_or(chrome.maximized);
    }
    let dashboard = state.build_dashboard_vm();
    Ok(BootstrapDto {
        app_version: env!("CARGO_PKG_VERSION"),
        prefs: state.prefs.lock().unwrap().clone(),
        jobs: state.jobs.lock().unwrap().clone(),
        engine_ready: ready,
        portable_setup: !ready && shizhen_engine::setup::portable_dir().as_ref() == Some(&engine.folder),
        engine_version: version,
        js_runtime,
        data_dir: state.data_dir.to_string_lossy().into_owned(),
        default_dir: state.default_download_dir.to_string_lossy().into_owned(),
        pending_external,
        chrome,
        dashboard,
    })
}

#[tauri::command]
pub fn view_queue_dashboard(state: State<'_, Arc<AppState>>) -> QueueDashboardVm {
    state.build_dashboard_vm()
}

#[tauri::command]
pub fn view_completed(
    state: State<'_, Arc<AppState>>,
    kind_filter: String,
    query: String,
) -> CompletedViewVm {
    let jobs = state.jobs.lock().unwrap();
    filter_completed(&jobs, &kind_filter, &query)
}

#[tauri::command]
pub fn view_inspect_job(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Option<TaskInspectorVm> {
    let uid = Uuid::parse_str(&id).ok()?;
    let jobs = state.jobs.lock().unwrap();
    let job = jobs.iter().find(|j| j.id == uid)?;
    let live = state.live_transfer(uid);
    Some(build_task_inspector(job, live.as_ref()))
}

#[tauri::command]
pub fn view_group_formats(
    state: State<'_, Arc<AppState>>,
    formats: Vec<Quality>,
) -> QualityGroupsVm {
    let pref = state.prefs.lock().unwrap().preferred_pixels;
    group_qualities(&formats, pref)
}

#[tauri::command]
pub fn sync_window_theme(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    theme: String,
) -> SystemChromeInfo {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win_chrome::apply_window_theme(&win, &theme);
    }
    state.chrome_info.read().unwrap().clone()
}

#[tauri::command]
pub fn window_start_dragging(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.start_dragging().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn window_minimize(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.minimize().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn window_toggle_maximize(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("main") {
        let is_max = win.is_maximized().unwrap_or(false);
        if is_max {
            win.unmaximize().map_err(|e| e.to_string())?;
        } else {
            win.maximize().map_err(|e| e.to_string())?;
        }
        let now_max = !is_max;
        state.chrome_info.write().unwrap().maximized = now_max;
        return Ok(now_max);
    }
    Ok(false)
}

#[tauri::command]
pub fn window_close(app: AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("main") {
        win.close().map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn window_set_always_on_top(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    pinned: bool,
) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("main") {
        win.set_always_on_top(pinned).map_err(|e| e.to_string())?;
    }
    state.chrome_info.write().unwrap().always_on_top = pinned;
    Ok(pinned)
}

#[tauri::command]
pub fn parse_links(text: String) -> ExtractResultDto {
    let (urls, invalid_magnets) = extract_links(&text);
    let links = urls
        .into_iter()
        .map(|u| {
            let is_magnet = MagnetReference::starts(&u);
            let site = if is_magnet {
                "磁力链接".to_string()
            } else {
                site_label(&u)
            };
            ExtractedLinkDto {
                url: u,
                site,
                is_magnet,
            }
        })
        .collect();
    ExtractResultDto {
        links,
        invalid_magnets,
    }
}

#[tauri::command]
pub fn preview_template(template: String) -> String {
    preview_filename_template(&template)
}

#[tauri::command]
pub fn read_clipboard() -> Option<String> {
    crate::clipboard::read_clipboard_text()
}

#[tauri::command]
pub fn read_text_file(path: String) -> Result<String, String> {
    let p = Path::new(&path);
    if !p.is_file() || shizhen_direct::output::is_symlink(p) {
        return Err("无法读取该文本文件。".into());
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(ext.as_str(), "txt" | "lst" | "url") {
        return Err("仅支持拖入 .txt 链接清单或 .torrent 种子文件。".into());
    }
    let len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    if len == 0 || len > 512 * 1024 {
        return Err("文本文件为空或超过 512 KB 上限。".into());
    }
    fs::read_to_string(p).map_err(|_| "读取文本文件失败，请确认文件为 UTF-8 编码。".into())
}

#[tauri::command]
pub fn cancel_inspect(state: State<'_, Arc<AppState>>) {
    state.cancel_inspect_token();
}

#[tauri::command]
pub async fn inspect_url(
    state: State<'_, Arc<AppState>>,
    url: String,
    item: Option<i32>,
    page: Option<usize>,
    concurrent: Option<bool>,
) -> Result<ProbeResult, String> {
    let cancel = state.begin_inspect_token(!concurrent.unwrap_or(false));
    let engine = state.engine.read().unwrap().clone();
    let target = Target {
        url,
        item,
        from_page: false,
    };
    engine
        .inspect_cancellable(&target, page.unwrap_or(0), None, cancel)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn inspect_magnet(
    state: State<'_, Arc<AppState>>,
    url: String,
) -> Result<MagnetCatalogDto, String> {
    let reference = MagnetReference::parse(&url).map_err(|e| e.to_string())?;
    let cancel = state.begin_inspect_token(true);
    let engine = state.engine.read().unwrap().clone();
    let catalog = engine
        .get_magnet_files(&reference.url, cancel)
        .await
        .map_err(|e| e.to_string())?;
    let dto = to_magnet_dto(&reference, &catalog);
    state
        .magnet_catalogs
        .lock()
        .unwrap()
        .insert(reference.url.clone(), catalog);
    Ok(dto)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobMagnetEditDto {
    pub catalog: MagnetCatalogDto,
    pub selected_indices: Vec<usize>,
    pub percent: f64,
    pub directory: String,
}

#[tauri::command]
pub fn get_job_magnet_catalog(
    state: State<'_, Arc<AppState>>,
    job_id: String,
) -> Result<JobMagnetEditDto, String> {
    let uid = Uuid::parse_str(&job_id).map_err(|_| "无效的任务 ID".to_string())?;
    let job = {
        let jobs = state.jobs.lock().unwrap();
        jobs.iter()
            .find(|j| j.id == uid)
            .cloned()
            .ok_or_else(|| "找不到该磁力任务。".to_string())?
    };
    if !matches!(job.phase, Phase::Paused | Phase::Failed) {
        return Err("请先暂停该磁力任务，再修改要下载的文件。".into());
    }
    let reference = MagnetReference::parse(&job.source.url).map_err(|e| e.to_string())?;
    let catalog = if let Some(cached) = state.magnet_catalogs.lock().unwrap().get(&job.source.url).cloned() {
        cached
    } else {
        let work = work_dir(&job);
        bt_storage::read_catalog(&work, &reference)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "未找到该磁力任务的本地文件列表，请重新解析原磁力链接。".to_string())?
    };
    let dto = to_magnet_dto(&reference, &catalog);
    state
        .magnet_catalogs
        .lock()
        .unwrap()
        .insert(job.source.url.clone(), catalog);
    Ok(JobMagnetEditDto {
        catalog: dto,
        percent: job.percent,
        selected_indices: job.magnet.map(|m| m.indices).unwrap_or_default(),
        directory: job.directory,
    })
}

#[tauri::command]
pub fn update_magnet_job_files(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    job_id: String,
    indices: Vec<usize>,
    directory: Option<String>,
) -> Result<Job, String> {
    let _guard = state.editing()?;
    let uid = Uuid::parse_str(&job_id).map_err(|_| "无效的任务 ID".to_string())?;
    if indices.is_empty() {
        return Err("请至少选择一个文件。".into());
    }
    let updated = {
        let mut jobs = state.jobs.lock().unwrap();
        let job = jobs
            .iter_mut()
            .find(|j| j.id == uid)
            .ok_or_else(|| "找不到该磁力任务。".to_string())?;
        if !matches!(job.phase, Phase::Paused | Phase::Failed) {
            return Err("请先暂停该磁力任务，再修改文件勾选。".into());
        }
        let catalog = state
            .magnet_catalogs
            .lock()
            .unwrap()
            .get(&job.source.url)
            .cloned();
        let mut next = job.clone();
        next.magnet = Some(if let Some(ref cat) = catalog {
            cat.choose(&indices).map_err(|e| e.to_string())?
        } else {
            MagnetSelection { indices }
        });
        if let Some(dir) = directory.filter(|d| !d.trim().is_empty() && *d != job.directory) {
            if job.percent > 0.0 {
                return Err("已有下载进度，无法更改保存目录。".into());
            }
            fs::create_dir_all(&dir).map_err(|_| "无法创建保存目录，请检查路径权限。".to_string())?;
            let dest = fs::canonicalize(&dir).map_err(|_| "无法访问新目录。".to_string())?;
            if fs::canonicalize(&job.directory).ok().as_ref() != Some(&dest) {
                if let Ok(old_work) = fs::canonicalize(work_dir(job))
                    && dest.starts_with(old_work)
                {
                    return Err("保存目录不能位于原任务的临时目录内。".into());
                }
                next.directory = dir;
                let cat = catalog.as_ref().ok_or("请重新打开磁力文件列表。")?;
                VideoEngine::prepare_magnet(&next, cat).map_err(|e| e.to_string())?;
                clean_work_dir(job, false);
            }
        }
        *job = next;
        job.phase = Phase::Queued;
        job.error.clear();
        job.clone()
    };
    state.persist();
    state.emit_jobs(&app);
    state.notify.notify_one();
    Ok(updated)
}

#[tauri::command]
pub fn import_torrent_file(
    state: State<'_, Arc<AppState>>,
    path: String,
) -> Result<MagnetCatalogDto, String> {
    let (catalog, reference) =
        VideoEngine::load_torrent_file(Path::new(&path)).map_err(|e| e.to_string())?;
    let dto = to_magnet_dto(&reference, &catalog);
    state
        .magnet_catalogs
        .lock()
        .unwrap()
        .insert(reference.url.clone(), catalog);
    Ok(dto)
}

fn to_magnet_dto(
    reference: &MagnetReference,
    catalog: &shizhen_bt::MagnetCatalog,
) -> MagnetCatalogDto {
    MagnetCatalogDto {
        url: reference.url.clone(),
        name: catalog.name.clone(),
        version: reference.version().to_string(),
        discovery: reference.discovery(),
        total_bytes: catalog.bytes,
        total_size: display::size(catalog.bytes as f64),
        files: catalog
            .files
            .iter()
            .map(|f| MagnetFileDto {
                index: f.index,
                path: f.path.clone(),
                bytes: f.bytes,
                size: f.size_display(),
                is_video: f.is_video(),
            })
            .collect(),
    }
}

#[tauri::command]
pub fn validate_clip_range(
    start: String,
    end: String,
    max_duration: Option<f64>,
) -> Result<Option<ClipRange>, String> {
    ClipRange::try_parse(&start, &end, max_duration)
}

fn same_active_job(old: &Job, new: &Job, old_candidate: Option<&str>, new_candidate: Option<&str>) -> bool {
    old.phase != Phase::Completed
        && old.source == new.source
        && old.quality.selector == new.quality.selector
        && old.quality.effective_kind() == new.quality.effective_kind()
        && old.quality.pixels == new.quality.pixels
        && old.quality.audio_format == new.quality.audio_format
        && old.quality.codec == new.quality.codec
        && old.magnet == new.magnet
        && old.gallery == new.gallery
        && old.clip == new.clip
        && old_candidate == new_candidate
}

#[tauri::command]
pub fn enqueue_job(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    req: EnqueueRequest,
) -> Result<Job, String> {
    let _guard = state.editing()?;
    let prefs = state.prefs.lock().unwrap().clone();
    let dir = req
        .directory
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| prefs.directory.clone());
    fs::create_dir_all(&dir).map_err(|_| "无法创建保存目录，请检查路径权限。".to_string())?;

    let detected_site = req.site.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
        if MagnetReference::starts(&req.source.url) {
            "磁力任务".to_string()
        } else {
            site_label(&req.source.url)
        }
    });

    let mut job = Job {
        id: Uuid::new_v4(),
        source: req.source,
        title: file_title(&req.title, 120),
        author: req.author.unwrap_or_default(),
        site: detected_site,
        filename_template: prefs.filename_template.clone(),
        quality: req.quality,
        magnet: req.magnet,
        direct: req.direct,
        gallery: req.gallery.map(|mut g| {
            g.convert_webp_to_jpg = prefs.convert_webp_to_jpg;
            g
        }),
        companions: req.companions,
        clip: req.clip,
        thumbnail: req.thumbnail.unwrap_or_default(),
        directory: dir,
        duration: req.duration.unwrap_or_default(),
        phase: Phase::Queued,
        error: String::new(),
        percent: 0.0,
        file_path: String::new(),
        file_size: 0,
        saved_pixels: 0,
        saved_duration: String::new(),
        companion_files: vec![],
        completed_at: None,
    };

    let media = if let Some(cand_url) = req.sniffer_candidate_url {
        let proxy = (!prefs.proxy_url.trim().is_empty()).then_some(prefs.proxy_url.as_str());
        job.source.from_page = true;
        Some(state.sniffer.build_page_media(&app, &cand_url, proxy).map_err(|e| e.to_string())?)
    } else {
        None
    };

    {
        // Check and insert atomically. Candidate URLs stay in the private session only.
        let mut jobs = state.jobs.lock().unwrap();
        let mut sessions = state.page_media.lock().unwrap();
        let candidate = media.as_ref().map(|m| m.address.as_str());
        if jobs.iter().any(|old| {
            let existing = sessions.get(&old.id).map(|m| m.address.as_str());
            same_active_job(old, &job, existing, candidate)
        }) {
            return Err("该任务已在下载队列中，无需重复添加。".into());
        }
        if job.magnet.is_some()
            && let Some(cat) = state.magnet_catalogs.lock().unwrap().get(&job.source.url).cloned()
        {
            VideoEngine::prepare_magnet(&job, &cat).map_err(|e| e.to_string())?;
        }
        if let Some(pm) = media {
            sessions.insert(job.id, pm);
        }
        jobs.insert(0, job.clone());
    }
    state.persist();
    state.emit_jobs(&app);
    state.notify.notify_one();
    Ok(job)
}

#[tauri::command]
pub fn pause_job(app: AppHandle, state: State<'_, Arc<AppState>>, id: String) -> Result<(), String> {
    let _guard = state.editing()?;
    let uid = Uuid::parse_str(&id).map_err(|_| "无效的任务 ID".to_string())?;
    {
        let mut jobs = state.jobs.lock().unwrap();
        if let Some(j) = jobs.iter_mut().find(|j| j.id == uid) {
            match j.phase {
                Phase::Queued => j.phase = Phase::Paused,
                Phase::Downloading | Phase::Processing => j.phase = Phase::Pausing,
                _ => {}
            }
        }
    }
    state.cancel_job_token(uid);
    state.persist();
    state.emit_jobs(&app);
    state.refresh_tray(&app);
    Ok(())
}

#[tauri::command]
pub fn resume_job(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<(), String> {
    let _guard = state.editing()?;
    let uid = Uuid::parse_str(&id).map_err(|_| "无效的任务 ID".to_string())?;
    {
        let mut jobs = state.jobs.lock().unwrap();
        if let Some(j) = jobs.iter_mut().find(|j| j.id == uid)
            && matches!(j.phase, Phase::Paused | Phase::Failed)
        {
            j.phase = Phase::Queued;
            j.error.clear();
        }
    }
    state.persist();
    state.emit_jobs(&app);
    state.notify.notify_one();
    Ok(())
}

#[tauri::command]
pub fn pause_all(app: AppHandle, state: State<'_, Arc<AppState>>) {
    state.pause_all_jobs(&app);
}

#[tauri::command]
pub fn resume_all(app: AppHandle, state: State<'_, Arc<AppState>>) {
    state.resume_all_jobs(&app);
}

#[tauri::command]
pub fn retry_failed(app: AppHandle, state: State<'_, Arc<AppState>>) -> usize {
    let Ok(_guard) = state.editing() else { return 0 };
    let mut retried = 0usize;
    {
        let mut jobs = state.jobs.lock().unwrap();
        for j in jobs.iter_mut() {
            if j.phase == Phase::Failed {
                j.phase = Phase::Queued;
                j.error.clear();
                retried += 1;
            }
        }
    }
    if retried > 0 {
        state.persist();
        state.emit_jobs(&app);
        state.notify.notify_one();
    }
    retried
}

fn delete_saved_path_safely(base_dir: &Path, target: &Path) {
    if !target.exists() || is_symlink(target) {
        return;
    }
    let Ok(base_canon) = fs::canonicalize(base_dir) else {
        return;
    };
    let Ok(target_canon) = fs::canonicalize(target) else {
        return;
    };
    if target_canon == base_canon || !target_canon.starts_with(&base_canon) {
        return;
    }
    if target.is_file() {
        let _ = fs::remove_file(target);
    } else if target.is_dir() {
        // Recursive removal without ever following symlinks
        fn rm_dir_safe(dir: &Path) {
            if is_symlink(dir) {
                return;
            }
            if let Ok(entries) = fs::read_dir(dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if is_symlink(&p) {
                        if fs::remove_file(&p).is_err() {
                            let _ = fs::remove_dir(&p);
                        }
                    } else if p.is_dir() {
                        rm_dir_safe(&p);
                    } else {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
            let _ = fs::remove_dir(dir);
        }
        rm_dir_safe(target);
    }
}

#[tauri::command]
pub fn remove_job(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    id: String,
    delete_temp: bool,
    delete_files: Option<bool>,
) -> Result<(), String> {
    let _guard = state.editing()?;
    let uid = Uuid::parse_str(&id).map_err(|_| "无效的任务 ID".to_string())?;
    let was_running = state.cancels.lock().unwrap().contains_key(&uid);
    state.cancel_job_token(uid);
    if let Some(pm) = state.page_media.lock().unwrap().remove(&uid) {
        pm.reader.release();
    }
    let removed = {
        let mut jobs = state.jobs.lock().unwrap();
        if let Some(pos) = jobs.iter().position(|j| j.id == uid) {
            Some(jobs.remove(pos))
        } else {
            None
        }
    };
    if let Some(job) = removed {
        if job.phase != Phase::Completed && delete_temp {
            clean_work_dir(&job, false);
            if was_running {
                // Retry shortly after child processes/handles finish unwinding on Windows
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(750));
                    clean_work_dir(&job, false);
                });
            }
        } else if job.phase == Phase::Completed && delete_files == Some(true) {
            let base = Path::new(&job.directory);
            if !job.file_path.trim().is_empty() {
                delete_saved_path_safely(base, Path::new(&job.file_path));
            }
            for comp in &job.companion_files {
                if !comp.trim().is_empty() {
                    delete_saved_path_safely(base, Path::new(comp));
                }
            }
        }
    }
    state.persist();
    state.emit_jobs(&app);
    state.refresh_tray(&app);
    Ok(())
}

#[tauri::command]
pub fn clear_completed(app: AppHandle, state: State<'_, Arc<AppState>>) {
    let Ok(_guard) = state.editing() else { return };
    state.jobs.lock().unwrap().retain(|j| j.phase != Phase::Completed);
    state.persist();
    state.emit_jobs(&app);
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieProfileViewDto {
    pub id: String,
    pub name: String,
    pub path: String,
    pub file_name: String,
    pub enabled: bool,
    pub valid: bool,
    pub exists: bool,
    pub error: String,
    pub cookie_count: usize,
    pub valid_cookie_count: usize,
    pub expired_count: usize,
    pub domains: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieProfilesVm {
    pub profiles: Vec<CookieProfileViewDto>,
    pub enabled_count: usize,
    pub conflicts: Vec<String>,
}

fn build_cookie_profiles_vm(prefs: &Preferences) -> CookieProfilesVm {
    let mut profiles = Vec::with_capacity(prefs.cookie_profiles.len());
    let mut enabled_domains = Vec::new();
    let mut enabled_count = 0usize;

    for p in &prefs.cookie_profiles {
        let path_obj = Path::new(&p.path);
        let info = VideoEngine::inspect_cookie_file(path_obj);
        let file_name = path_obj
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&p.path)
            .to_string();
        let display_name = if p.name.trim().is_empty() {
            info.suggested_name.clone()
        } else {
            p.name.clone()
        };
        if p.enabled {
            enabled_count += 1;
            if info.valid && !info.domains.is_empty() {
                enabled_domains.push(info.domains.clone());
            }
        }
        profiles.push(CookieProfileViewDto {
            id: p.id.clone(),
            name: display_name,
            path: p.path.clone(),
            file_name,
            enabled: p.enabled,
            valid: info.valid,
            exists: info.exists,
            error: info.error,
            cookie_count: info.cookie_count,
            valid_cookie_count: info.valid_cookie_count,
            expired_count: info.expired_count,
            domains: info.domains,
        });
    }

    let conflicts = detect_domain_conflicts(&enabled_domains);
    CookieProfilesVm {
        profiles,
        enabled_count,
        conflicts,
    }
}

#[tauri::command]
pub fn view_cookie_profiles(state: State<'_, Arc<AppState>>) -> CookieProfilesVm {
    let prefs = state.prefs.lock().unwrap();
    build_cookie_profiles_vm(&prefs)
}

#[tauri::command]
pub fn add_cookie_profile(
    state: State<'_, Arc<AppState>>,
    path: String,
    name: Option<String>,
) -> Result<CookieProfilesVm, String> {
    let _guard = state.editing()?;
    let trimmed = path.trim().to_string();
    if trimmed.is_empty() {
        return Err("请选择有效的 cookies.txt 文件。".into());
    }
    let info = VideoEngine::inspect_cookie_file(Path::new(&trimmed));
    if !info.valid {
        return Err(if info.error.is_empty() {
            "请选择 Netscape 格式的 cookies.txt 文件。".into()
        } else {
            info.error
        });
    }
    let clean_name = name
        .map(|n| display::clean(&n, 60))
        .filter(|n| !n.is_empty())
        .unwrap_or(info.suggested_name);

    let vm = {
        let mut prefs = state.prefs.lock().unwrap();
        if let Some(existing) = prefs
            .cookie_profiles
            .iter_mut()
            .find(|p| p.path.eq_ignore_ascii_case(&trimmed))
        {
            existing.enabled = true;
            if existing.name.trim().is_empty() {
                existing.name = clean_name;
            }
        } else {
            prefs.cookie_profiles.push(CookieProfile {
                id: Uuid::new_v4().to_string(),
                name: clean_name,
                path: trimmed,
                enabled: true,
            });
        }
        prefs.sync_legacy_cookie_file();
        build_cookie_profiles_vm(&prefs)
    };
    state.sync_engine_cookies();
    state.persist();
    Ok(vm)
}

#[tauri::command]
pub fn toggle_cookie_profile(
    state: State<'_, Arc<AppState>>,
    id: String,
    enabled: bool,
) -> Result<CookieProfilesVm, String> {
    let _guard = state.editing()?;
    let vm = {
        let mut prefs = state.prefs.lock().unwrap();
        let Some(profile) = prefs.cookie_profiles.iter_mut().find(|p| p.id == id) else {
            return Err("未找到对应的登录凭证条目。".into());
        };
        if enabled {
            VideoEngine::check_cookie_file(Path::new(&profile.path)).map_err(|e| e.to_string())?;
        }
        profile.enabled = enabled;
        prefs.sync_legacy_cookie_file();
        build_cookie_profiles_vm(&prefs)
    };
    state.sync_engine_cookies();
    state.persist();
    Ok(vm)
}

#[tauri::command]
pub fn rename_cookie_profile(
    state: State<'_, Arc<AppState>>,
    id: String,
    name: String,
) -> Result<CookieProfilesVm, String> {
    let _guard = state.editing()?;
    let clean = display::clean(&name, 60);
    let vm = {
        let mut prefs = state.prefs.lock().unwrap();
        let Some(profile) = prefs.cookie_profiles.iter_mut().find(|p| p.id == id) else {
            return Err("未找到对应的登录凭证条目。".into());
        };
        profile.name = clean;
        build_cookie_profiles_vm(&prefs)
    };
    state.persist();
    Ok(vm)
}

#[tauri::command]
pub fn remove_cookie_profile(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<CookieProfilesVm, String> {
    let _guard = state.editing()?;
    let vm = {
        let mut prefs = state.prefs.lock().unwrap();
        prefs.cookie_profiles.retain(|p| p.id != id);
        prefs.sync_legacy_cookie_file();
        build_cookie_profiles_vm(&prefs)
    };
    state.sync_engine_cookies();
    state.persist();
    Ok(vm)
}

#[tauri::command]
pub fn update_prefs(
    state: State<'_, Arc<AppState>>,
    mut prefs: Preferences,
) -> Result<Preferences, String> {
    let _guard = state.editing()?;
    prefs.concurrency = prefs.concurrency.clamp(1, 5);
    prefs.direct_threads = prefs.direct_threads.clamp(1, 8);
    if prefs.directory.trim().is_empty() {
        prefs.directory = state.default_download_dir.to_string_lossy().into_owned();
    }
    if !matches!(prefs.theme.as_str(), "system" | "light" | "dark") {
        prefs.theme = "system".into();
    }
    if !matches!(prefs.nav_layout.as_str(), "top" | "left") {
        prefs.nav_layout = "top".into();
    }
    if !matches!(
        prefs.post_action.as_str(),
        "none" | "open_dir" | "sleep" | "shutdown"
    ) {
        prefs.post_action = "none".into();
    }
    prefs.filename_template = prefs.filename_template.trim().chars().take(120).collect();
    prefs.proxy_url =
        Preferences::validate_proxy_url(&prefs.proxy_url).map_err(|e| e.to_string())?;
    prefs.companions = prefs.companions.clone().normalize();

    // Preserve authoritative multi-cookie profiles managed via dedicated cookie commands.
    {
        let existing = state.prefs.lock().unwrap();
        prefs.cookie_profiles = existing.cookie_profiles.clone();
        prefs.sync_legacy_cookie_file();
    }
    {
        let mut eng = state.engine.write().unwrap();
        eng.direct_threads = prefs.direct_threads;
        eng.apply_network_config(
            (!prefs.proxy_url.is_empty()).then(|| prefs.proxy_url.clone()),
            prefs.speed_limit_kbps,
        );
        eng.set_cookie_files(crate::state::valid_cookie_paths(&prefs));
    }
    state
        .clipboard_enabled
        .store(prefs.clipboard_watch, Ordering::Relaxed);
    *state.prefs.lock().unwrap() = prefs.clone();
    state.persist();
    state.notify.notify_one();
    Ok(prefs)
}

#[tauri::command]
pub async fn setup_engines(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let _guard = state.editing()?;
    let engine = state.engine.read().unwrap().clone();
    shizhen_engine::setup::install(&engine.folder, engine.proxy_url.as_deref(), |msg| {
        let _ = app.emit("engine:setup", msg);
    }).await?;
    Ok(engine.version().await.unwrap_or_else(|_| "2026.12.12".into()))
}

#[tauri::command]
pub async fn check_engine_update(
    state: State<'_, Arc<AppState>>,
) -> Result<EngineUpdateInfo, String> {
    let engine = state.engine.read().unwrap().clone();
    let cur = engine.version().await.unwrap_or_default();
    check_yt_dlp_update(&engine.folder, &cur, engine.proxy_url.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn apply_engine_update(
    state: State<'_, Arc<AppState>>,
) -> Result<EngineUpdateResult, String> {
    let _guard = state.editing()?;
    if *state.running_count.lock().unwrap() > 0 {
        return Err("请先暂停所有正在进行的下载任务，再更新 yt-dlp 引擎。".into());
    }
    let engine = state.engine.read().unwrap().clone();
    let cur = engine.version().await.unwrap_or_default();
    update_yt_dlp(&engine.folder, &cur, engine.proxy_url.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn export_diagnostics(state: State<'_, Arc<AppState>>) -> Result<String, String> {
    let engine = state.engine.read().unwrap().clone();
    let version = engine.version().await.unwrap_or_default();
    let prefs = state.prefs.lock().unwrap().clone();
    let jobs = state.jobs.lock().unwrap().clone();
    Ok(build_diagnostic_report(&engine, &version, &prefs, &jobs))
}

#[tauri::command]
pub fn trigger_post_action(app: AppHandle, state: State<'_, Arc<AppState>>, action: String) {
    if crate::app_update::pending() { return; }
    if matches!(action.as_str(), "sleep" | "shutdown")
        && state.jobs.lock().unwrap().iter().any(|j| !matches!(j.phase, Phase::Completed | Phase::Paused))
    {
        return;
    }
    let dir = {
        let mut prefs = state.prefs.lock().unwrap();
        if matches!(action.as_str(), "sleep" | "shutdown") && prefs.post_action != "none" {
            prefs.post_action = "none".into();
            let snapshot = prefs.clone();
            drop(prefs);
            state.persist();
            let _ = app.emit("prefs:changed", snapshot);
            state.prefs.lock().unwrap().directory.clone()
        } else {
            prefs.directory.clone()
        }
    };
    tray::execute_post_action(&action, &dir);
}

#[tauri::command]
pub async fn get_supported_sites(state: State<'_, Arc<AppState>>) -> Result<Vec<String>, String> {
    let engine = state.engine.read().unwrap().clone();
    engine.sites().await.map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_path(path: String) -> Result<(), String> {
    if path.trim().is_empty() || !Path::new(&path).exists() {
        return Err("目标文件或文件夹不存在。".into());
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer").arg(&path).spawn();
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(&path).spawn();
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
        return Ok(());
    }
}

#[tauri::command]
pub fn reveal_in_folder(path: String) -> Result<(), String> {
    let p = Path::new(&path);
    if !p.exists() {
        return Err("文件已被移动或删除。".into());
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", p.display()))
            .spawn();
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .args(["-R", &path])
            .spawn();
        return Ok(());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = p.parent().unwrap_or(p);
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
        return Ok(());
    }
}

#[tauri::command]
pub async fn sniffer_open(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    url: String,
) -> Result<SnifferStatusDto, String> {
    let sniffer = state.sniffer.clone();
    let data_dir = state.data_dir.clone();
    let (theme, proxy) = {
        let p = state.prefs.lock().unwrap();
        (p.theme.clone(), p.proxy_url.clone())
    };
    let app_c = app.clone();
    // CRITICAL on Windows: WebviewWindowBuilder::build() MUST NOT execute on the main UI thread
    // (synchronous command) or it deadlocks the WebView2 COM creation pump, leaving a white unclosable window!
    tokio::task::spawn_blocking(move || {
        sniffer.open_or_navigate(
            &app_c,
            &data_dir,
            &url,
            (!proxy.trim().is_empty()).then_some(proxy.as_str()),
            false,
        )
    })
    .await
    .map_err(|e| format!("打开隐私识别窗口失败：{e}"))?
    .map_err(|e| e.to_string())?;
    if let Some(win) = app.get_webview_window(crate::sniffer::SNIFFER_LABEL) {
        let _ = win_chrome::apply_window_theme(&win, &theme);
    }
    Ok(state.sniffer.snapshot_current(&app))
}

#[tauri::command]
pub async fn sniffer_close(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), String> {
    state.sniffer.close(&app);
    Ok(())
}

#[tauri::command]
pub async fn sniffer_toggle_mute(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    Ok(state.sniffer.toggle_mute(&app))
}

#[tauri::command]
pub fn sniffer_focus(app: AppHandle, state: State<'_, Arc<AppState>>) -> bool {
    state.sniffer.focus_window(&app)
}

#[tauri::command]
pub fn sniffer_back(app: AppHandle, state: State<'_, Arc<AppState>>) {
    state.sniffer.go_back(&app);
}

#[tauri::command]
pub fn sniffer_reload(app: AppHandle, state: State<'_, Arc<AppState>>) {
    state.sniffer.reload(&app);
}

#[tauri::command]
pub fn sniffer_status(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    include_secondary: bool,
) -> SnifferStatusDto {
    state.sniffer.set_include_secondary(include_secondary);
    state.sniffer.snapshot(&app, include_secondary)
}

#[tauri::command]
pub async fn sniffer_inspect_candidate(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    candidate_url: String,
) -> Result<ProbeResult, String> {
    let proxy = state.prefs.lock().unwrap().proxy_url.clone();
    let mut pm = state
        .sniffer
        .build_page_media(
            &app,
            &candidate_url,
            (!proxy.trim().is_empty()).then_some(proxy.as_str()),
        )
        .map_err(|e| e.to_string())?;
    let target = Target {
        url: state.sniffer.catalog.page_url(),
        item: None,
        from_page: true,
    };
    let engine = state.engine.read().unwrap().clone();
    let res = engine
        .inspect(&target, 0, Some(&mut pm))
        .await
        .map_err(|e| e.to_string())?;
    state
        .sniffer
        .remember_inspected_manifest(&candidate_url, pm.manifest.as_ref());
    Ok(res)
}

fn rebind_quality<'a>(old: &Quality, formats: &'a [Quality]) -> Option<&'a Quality> {
    let kind = old.effective_kind();
    let mut compatible = formats.iter().filter(|q| {
        q.effective_kind() == kind
            && (kind != MediaKind::Audio || old.audio_format.is_empty() || q.audio_format == old.audio_format)
    });
    compatible.clone().find(|q| {
        (old.pixels > 0 && q.pixels == old.pixels)
            || (old.pixels == 0 && old.kbps > 0 && q.kbps == old.kbps)
    }).or_else(|| compatible.next()).or_else(|| {
        if kind == MediaKind::Audio { None } else { formats.first() }
    })
}

#[tauri::command]
pub async fn sniffer_rebind_job(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    job_id: String,
    candidate_url: String,
) -> Result<Job, String> {
    let _guard = state.editing()?;
    let uid = Uuid::parse_str(&job_id).map_err(|_| "无效的任务 ID".to_string())?;
    let existing = {
        let jobs = state.jobs.lock().unwrap();
        jobs.iter()
            .find(|j| j.id == uid)
            .cloned()
            .ok_or_else(|| "找不到该下载任务。".to_string())?
    };
    if !matches!(existing.phase, Phase::Paused | Phase::Failed) {
        return Err("仅可对已暂停或下载失败的任务重新绑定网页会话。".into());
    }
    let proxy = state.prefs.lock().unwrap().proxy_url.clone();
    let mut pm = state
        .sniffer
        .build_page_media(
            &app,
            &candidate_url,
            (!proxy.trim().is_empty()).then_some(proxy.as_str()),
        )
        .map_err(|e| e.to_string())?;
    let page_url = state.sniffer.catalog.page_url();
    let target = Target {
        url: page_url,
        item: None,
        from_page: true,
    };
    let engine = state.engine.read().unwrap().clone();
    let probe = engine
        .inspect(&target, 0, Some(&mut pm))
        .await
        .map_err(|e| e.to_string())?;
    state
        .sniffer
        .remember_inspected_manifest(&candidate_url, pm.manifest.as_ref());

    let chosen_quality = rebind_quality(&existing.quality, &probe.formats)
        .cloned()
        .ok_or_else(|| "选中的网页源没有匹配的音视频格式，请重新选择。".to_string())?;

    let updated = {
        let mut jobs = state.jobs.lock().unwrap();
        let job = jobs
            .iter_mut()
            .find(|j| j.id == uid)
            .ok_or_else(|| "找不到该下载任务。".to_string())?;
        if !matches!(job.phase, Phase::Paused | Phase::Failed) {
            return Err("任务状态已改变，请暂停后重试。".into());
        }
        if let Some(old_pm) = state.page_media.lock().unwrap().insert(uid, pm) {
            old_pm.reader.release();
        }
        job.source = target;
        job.quality = chosen_quality;
        if probe.direct.is_some() {
            job.direct = probe.direct;
        }
        job.phase = Phase::Queued;
        job.error.clear();
        job.clone()
    };

    state.persist();
    state.emit_jobs(&app);
    state.notify.notify_one();
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Job {
        serde_json::from_value(serde_json::json!({
            "Source": {"Url": "https://example.org/page"},
            "Title": "test", "Directory": "test",
            "Quality": {"Selector": "share", "Pixels": 1080}
        })).unwrap()
    }

    #[test]
    fn rebind_preserves_zero_bitrate_mp3() {
        let mut mp3 = sample().quality;
        mp3.kind = MediaKind::Audio;
        mp3.pixels = 0;
        mp3.audio_format = "mp3".into();
        let mut original = mp3.clone();
        original.audio_format = "original".into();
        let formats = [original, mp3.clone()];
        assert_eq!(rebind_quality(&mp3, &formats), Some(&mp3));
        assert!(rebind_quality(&mp3, &formats[..1]).is_none());
    }

    #[test]
    fn active_duplicates_require_same_output_selection_and_candidate() {
        let old = sample();
        let duplicate = |new: &Job| same_active_job(&old, new, None, None);
        assert!(duplicate(&old));
        assert!(!same_active_job(&old, &old, Some("a"), Some("b")));
        assert!(same_active_job(&old, &old, Some("a"), Some("a")));
        let mut new = old.clone();
        new.quality.pixels = 720;
        assert!(!duplicate(&new));
        new = old.clone();
        new.quality.kind = MediaKind::Audio;
        assert!(!duplicate(&new));
        new = old.clone();
        new.quality.audio_format = "mp3".into();
        assert!(!duplicate(&new));
        new = old.clone();
        new.magnet = Some(MagnetSelection { indices: vec![1] });
        assert!(!duplicate(&new));
        new = old.clone();
        new.gallery = Some(GallerySelection {
            indices: vec![1], include_live_photos: true, include_music: false, convert_webp_to_jpg: false,
        });
        assert!(!duplicate(&new));
        new = old.clone();
        new.phase = Phase::Completed;
        assert!(!same_active_job(&new, &old, None, None));
    }
}
