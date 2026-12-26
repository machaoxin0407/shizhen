use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;
use serde::Serialize;
use shizhen_bt::MagnetCatalog;
use shizhen_direct::output::{clean_work_dir, cleanup_orphan_work_dirs};
use shizhen_engine::VideoEngine;
use shizhen_engine::state::StateStore;
use shizhen_hls::PageMedia;
use shizhen_model::{Job, MediaKind, Phase, Preferences, Transfer, display};
use shizhen_view_logic::{QueueDashboardVm, SpeedRingBuffer, build_queue_dashboard};
use tauri::{AppHandle, Emitter};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::sniffer::SnifferManager;
use crate::tray;
use crate::win_chrome::SystemChromeInfo;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgressEvent {
    pub id: String,
    pub phase: Phase,
    pub transfer: Transfer,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PostActionEvent {
    pub action: String,
    pub seconds: u32,
}

pub(super) fn valid_cookie_paths(prefs: &Preferences) -> Vec<String> {
    prefs.active_cookie_paths()
        .into_iter()
        .filter(|p| VideoEngine::check_cookie_file(Path::new(p)).is_ok())
        .collect()
}

struct LiveProgress {
    updated: std::time::Instant,
    pending: bool,
    event: JobProgressEvent,
}

impl LiveProgress {
    // A burst may end between two UI frames. Flush its last sample even when
    // there are no further callbacks, without resetting the stall deadline.
    fn needs_publish(&mut self, now: std::time::Instant) -> bool {
        let pending = std::mem::take(&mut self.pending);
        self.expire(now) || pending
    }

    fn expire(&mut self, now: std::time::Instant) -> bool {
        let t = &mut self.event.transfer;
        if now.duration_since(self.updated).as_secs() < 4 || (t.speed == 0.0 && t.eta == 0) {
            return false;
        }
        t.speed = 0.0;
        t.eta = 0;
        true
    }
}

pub struct AppState {
    pub data_dir: PathBuf,
    pub default_download_dir: PathBuf,
    pub engine: RwLock<VideoEngine>,
    pub store: Mutex<StateStore>,
    pub prefs: Mutex<Preferences>,
    pub jobs: Mutex<Vec<Job>>,
    pub cancels: Mutex<HashMap<Uuid, CancellationToken>>,
    pub inspect_cancels: Mutex<Vec<CancellationToken>>,
    live_transfers: Mutex<HashMap<Uuid, LiveProgress>>,
    pub speed_history: Mutex<SpeedRingBuffer>,
    pub chrome_info: RwLock<SystemChromeInfo>,
    pub magnet_catalogs: Mutex<HashMap<String, MagnetCatalog>>,
    /// In-memory-only WebView2 InPrivate page media sessions. Never persisted to disk!
    pub page_media: Mutex<HashMap<Uuid, PageMedia>>,
    pub sniffer: Arc<SnifferManager>,
    pub notify: Arc<Notify>,
    pub running_count: Mutex<usize>,
    pub clipboard_enabled: Arc<AtomicBool>,
    pub quitting: AtomicBool,
    pub upgrade: tokio::sync::RwLock<bool>,
    pub pending_external: Mutex<Vec<String>>,
    pub recent: Mutex<HashMap<Uuid, (std::time::Instant, shizhen_engine::queue::Status)>>,
}

impl AppState {
    pub fn initialize(initial_external: Vec<String>) -> Arc<Self> {
        let data_dir = resolve_data_dir();
        let _ = fs::create_dir_all(&data_dir);
        let default_download_dir = resolve_download_dir();
        let _ = fs::create_dir_all(&default_download_dir);

        let engine_dir = resolve_engine_dir();
        let mut store = StateStore::new(&data_dir);
        let mut loaded = store.load(&default_download_dir.to_string_lossy());

        // Safety (P0-7): one-shot power actions (`sleep` / `shutdown`) must NEVER carry over
        // across restarts and accidentally shut down the PC on the next day's download!
        if matches!(loaded.settings.post_action.as_str(), "sleep" | "shutdown") {
            loaded.settings.post_action = "none".into();
            let _ = store.save_snapshot(&loaded.settings, &mut loaded.jobs);
        }

        // Safety (P0-3): reclaim any orphaned `.shizhen-*` temporary dirs left behind by crashes
        // or previous runs where Windows held a file handle briefly.
        {
            let active_ids: HashSet<String> = loaded
                .jobs
                .iter()
                .filter(|j| j.phase != Phase::Completed)
                .map(|j| j.id.simple().to_string())
                .collect();
            let mut dirs: HashSet<PathBuf> = HashSet::new();
            dirs.insert(default_download_dir.clone());
            if !loaded.settings.directory.trim().is_empty() {
                dirs.insert(PathBuf::from(&loaded.settings.directory));
            }
            for j in &loaded.jobs {
                if !j.directory.trim().is_empty() {
                    dirs.insert(PathBuf::from(&j.directory));
                }
            }
            let data = data_dir.clone();
            std::thread::spawn(move || {
                let Ok(_hold) = shizhen_engine::state::work_guard(&data, true) else { return };
                for d in dirs {
                    cleanup_orphan_work_dirs(&d, &active_ids);
                }
            });
        }

        let mut engine = VideoEngine::new(&engine_dir, &data_dir);
        engine.clear_expired_sessions();
        engine.direct_threads = loaded.settings.direct_threads.clamp(1, 8);
        engine.apply_network_config(
            (!loaded.settings.proxy_url.trim().is_empty()).then(|| loaded.settings.proxy_url.clone()),
            loaded.settings.speed_limit_kbps,
        );
        engine.set_cookie_files(valid_cookie_paths(&loaded.settings));

        let clip_on = loaded.settings.clipboard_watch;

        Arc::new(Self {
            data_dir,
            default_download_dir,
            engine: RwLock::new(engine),
            store: Mutex::new(store),
            prefs: Mutex::new(loaded.settings),
            jobs: Mutex::new(loaded.jobs),
            cancels: Mutex::new(HashMap::new()),
            inspect_cancels: Mutex::new(Vec::new()),
            live_transfers: Mutex::new(HashMap::new()),
            speed_history: Mutex::new(SpeedRingBuffer::new(60)),
            chrome_info: RwLock::new(SystemChromeInfo::default()),
            magnet_catalogs: Mutex::new(HashMap::new()),
            page_media: Mutex::new(HashMap::new()),
            sniffer: Arc::new(SnifferManager::new()),
            notify: Arc::new(Notify::new()),
            running_count: Mutex::new(0),
            clipboard_enabled: Arc::new(AtomicBool::new(clip_on)),
            quitting: AtomicBool::new(false),
            upgrade: tokio::sync::RwLock::new(false),
            pending_external: Mutex::new(initial_external),
            recent: Mutex::default(),
        })
    }

    // A writer takes a final snapshot only once all mutating operations have drained.
    pub fn editing(&self) -> Result<tokio::sync::RwLockReadGuard<'_, bool>, String> {
        let guard = self.upgrade.try_read().map_err(|_| "正在准备升级，请稍候。")?;
        if *guard { return Err("正在安装新版，请稍后重试。".into()); }
        Ok(guard)
    }

    pub fn save_checked(&self) -> std::io::Result<()> {
        let mut store = self.store.lock().unwrap();
        let prefs = self.prefs.lock().unwrap().clone();
        let mut jobs = self.jobs.lock().unwrap();
        store.save_snapshot(&prefs, &mut jobs)
    }

    pub fn persist(&self) {
        let _ = self.save_checked();
    }

    pub fn sync_engine_cookies(&self) {
        let active = valid_cookie_paths(&self.prefs.lock().unwrap());
        self.engine.write().unwrap().set_cookie_files(active);
    }

    pub fn emit_jobs(&self, app: &AppHandle) {
        let jobs = self.jobs.lock().unwrap().clone();
        let _ = app.emit("jobs:changed", jobs);
    }

    pub fn live_transfer(&self, id: Uuid) -> Option<Transfer> {
        self.live_transfers.lock().unwrap().get(&id).map(|p| p.event.transfer.clone())
    }

    fn total_speed(&self) -> f64 {
        self.live_transfers.lock().unwrap().values().map(|p| p.event.transfer.speed).sum()
    }

    pub fn refresh_tray(&self, app: &AppHandle) {
        let active = *self.running_count.lock().unwrap();
        let speed: f64 = self.total_speed();
        tray::update_tray_tooltip(app, active, speed);
    }

    pub fn begin_inspect_token(&self, replace_existing: bool) -> CancellationToken {
        let mut list = self.inspect_cancels.lock().unwrap();
        if replace_existing {
            for prev in list.drain(..) {
                prev.cancel();
            }
        } else {
            list.retain(|t| !t.is_cancelled());
        }
        let tok = CancellationToken::new();
        list.push(tok.clone());
        tok
    }

    pub fn cancel_inspect_token(&self) {
        let mut list = self.inspect_cancels.lock().unwrap();
        for tok in list.drain(..) {
            tok.cancel();
        }
    }

    pub fn cancel_job_token(&self, id: Uuid) {
        if let Some(tok) = self.cancels.lock().unwrap().get(&id) {
            tok.cancel();
        }
        self.live_transfers.lock().unwrap().remove(&id);
    }

    pub fn build_dashboard_vm(&self) -> QueueDashboardVm {
        let jobs = self.jobs.lock().unwrap();
        let ring = self.speed_history.lock().unwrap();
        let limit = self.prefs.lock().unwrap().speed_limit_kbps;
        build_queue_dashboard(&jobs, &ring, limit)
    }

    /// 1 Hz Argus-style throughput sampler (zero CPU when completely idle).
    pub fn spawn_telemetry(self: &Arc<Self>, app: AppHandle) {
        let state = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
            let mut cooldown = 0u8;
            loop {
                interval.tick().await;
                let imported = {
                    let mut store = state.store.lock().unwrap();
                    let mut jobs = state.jobs.lock().unwrap();
                    store.refresh(&mut jobs).unwrap_or(false)
                };
                if imported { state.emit_jobs(&app); }
                state.recent.lock().unwrap().retain(|_, (time, _)| time.elapsed().as_secs() < 90);
                // Publish each transition once, serialized with fresh progress for the same job.
                let mut changed = false;
                {
                    let mut live = state.live_transfers.lock().unwrap();
                    let now = std::time::Instant::now();
                    for p in live.values_mut() {
                        if p.needs_publish(now) {
                            changed = true;
                            let _ = app.emit("jobs:progress", &p.event);
                        }
                    }
                }
                if changed {
                    state.refresh_tray(&app);
                }
                let running = *state.running_count.lock().unwrap();
                let total_bps: f64 = state.total_speed();
                if running > 0 || total_bps > 1.0 {
                    cooldown = 62;
                } else if cooldown > 0 {
                    cooldown -= 1;
                } else {
                    continue;
                }
                {
                    let mut ring = state.speed_history.lock().unwrap();
                    ring.push(total_bps);
                }
                let vm = state.build_dashboard_vm();
                let _ = app.emit("dashboard:metrics", vm);
            }
        });
    }

    pub fn pause_all_jobs(&self, app: &AppHandle) {
        let Ok(_guard) = self.editing() else { return };
        let ids: Vec<Uuid> = {
            let mut jobs = self.jobs.lock().unwrap();
            let mut to_cancel = Vec::new();
            for j in jobs.iter_mut() {
                match j.phase {
                    Phase::Queued => j.phase = Phase::Paused,
                    Phase::Downloading | Phase::Processing => {
                        j.phase = Phase::Pausing;
                        to_cancel.push(j.id);
                    }
                    _ => {}
                }
            }
            to_cancel
        };
        for id in ids {
            self.cancel_job_token(id);
        }
        self.persist();
        self.emit_jobs(app);
        self.refresh_tray(app);
    }

    pub fn resume_all_jobs(&self, app: &AppHandle) {
        let Ok(_guard) = self.editing() else { return };
        {
            let mut jobs = self.jobs.lock().unwrap();
            for j in jobs.iter_mut() {
                if matches!(j.phase, Phase::Paused | Phase::Failed) {
                    j.phase = Phase::Queued;
                    j.error.clear();
                }
            }
        }
        self.persist();
        self.emit_jobs(app);
        self.notify.notify_one();
    }

    pub fn spawn_scheduler(self: &Arc<Self>, app: AppHandle) {
        let state = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let next_jobs = state.pick_next_queued_jobs();
                for job in next_jobs {
                    let st = state.clone();
                    let app_c = app.clone();
                    tauri::async_runtime::spawn(async move {
                        st.execute_job(app_c, job).await;
                    });
                }
                state.notify.notified().await;
            }
        });
    }

    fn pick_next_queued_jobs(&self) -> Vec<Job> {
        let max_conc = self.prefs.lock().unwrap().concurrency.clamp(1, 5);
        let mut running = self.running_count.lock().unwrap();
        let mut jobs = self.jobs.lock().unwrap();
        let mut picked = Vec::new();
        // UI prepends newest jobs at index 0; iterate in reverse so queued jobs run strictly FIFO!
        for job in jobs.iter_mut().rev() {
            if *running >= max_conc {
                break;
            }
            if job.phase == Phase::Queued {
                job.phase = Phase::Downloading;
                job.error.clear();
                *running += 1;
                self.cancels.lock().unwrap().insert(job.id, CancellationToken::new());
                picked.push(job.clone());
            }
        }
        self.engine
            .read()
            .unwrap()
            .active_downloads
            .store(*running, Ordering::Relaxed);
        picked
    }

    async fn execute_job(self: Arc<Self>, app: AppHandle, mut job: Job) {
        let id = job.id;
        // Keep the token registered by the scheduler even if paused before our first poll.
        let cancel = self.cancels.lock().unwrap().get(&id).cloned().expect("scheduled worker");
        self.persist();
        self.emit_jobs(&app);
        self.refresh_tray(&app);

        let engine = self.engine.read().unwrap().clone();
        let page_media = self.page_media.lock().unwrap().get(&id).cloned();

        let app_prog = app.clone();
        let st_prog = self.clone();
        let last_emit = Arc::new(Mutex::new(
            std::time::Instant::now() - std::time::Duration::from_secs(1),
        ));
        let progress_cb: Arc<dyn Fn(Transfer) + Send + Sync> = Arc::new(move |t: Transfer| {
            let mut le = last_emit.lock().unwrap();
            let now = std::time::Instant::now();
            // Only throttle notifications. Never discard the latest recorded bytes or percent.
            let pending = now.duration_since(*le).as_millis() < 160 && t.percent < 99.5 && t.speed > 0.0;
            let phase = if t.step.contains("合并")
                || t.step.contains("转码")
                || t.step.contains("校验")
                || t.step.contains("保存")
            {
                Phase::Processing
            } else {
                Phase::Downloading
            };
            {
                let mut jobs = st_prog.jobs.lock().unwrap();
                let Some(j) = jobs.iter_mut().find(|j| j.id == id) else { return };
                if !matches!(j.phase, Phase::Downloading | Phase::Processing) {
                    return;
                }
                j.percent = t.percent;
                j.phase = phase;
                let event = JobProgressEvent { id: id.to_string(), phase, transfer: t };
                let mut live = st_prog.live_transfers.lock().unwrap();
                let sample = LiveProgress { updated: now, pending, event };
                let saved = live.entry(id).insert_entry(sample);
                if pending {
                    return;
                }
                *le = now;
                let _ = app_prog.emit("jobs:progress", &saved.get().event);
            }
            st_prog.refresh_tray(&app_prog);
        });

        let result = if job.quality.effective_kind() == MediaKind::Magnet {
            let cat = self
                .magnet_catalogs
                .lock()
                .unwrap()
                .get(&job.source.url)
                .cloned();
            engine
                .download_magnet(&job, cat.as_ref(), progress_cb, cancel.clone())
                .await
        } else {
            engine
                .download_cancellable(&job, progress_cb, page_media.as_ref(), cancel.clone())
                .await
        };

        self.cancels.lock().unwrap().remove(&id);
        self.live_transfers.lock().unwrap().remove(&id);
        let mut completed = None;
        match result {
            Ok(saved) => {
                if let Some(pm) = self.page_media.lock().unwrap().remove(&id) {
                    pm.reader.release();
                }
                let mut jobs = self.jobs.lock().unwrap();
                if let Some(j) = jobs.iter_mut().find(|j| j.id == id) {
                    j.phase = Phase::Completed;
                    j.percent = 100.0;
                    j.error.clear();
                    j.file_path = saved.path;
                    j.file_size = saved.bytes;
                    j.saved_pixels = saved.pixels;
                    j.saved_duration = saved.duration;
                    j.companion_files = saved.companions;
                    j.completed_at = Some(Utc::now());
                    completed = Some((j.title.clone(), saved.bytes, j.file_path.clone()));
                    if j.transient {
                        self.recent.lock().unwrap().insert(id, (
                            std::time::Instant::now(), shizhen_engine::queue::Status::new(j, None),
                        ));
                        jobs.retain(|j| j.id != id);
                    }
                }
            }
            Err(err) => {
                let was_cancelled = cancel.is_cancelled();
                let mut jobs = self.jobs.lock().unwrap();
                if let Some(j) = jobs.iter_mut().find(|j| j.id == id) {
                    if was_cancelled || j.phase == Phase::Pausing {
                        j.phase = Phase::Paused;
                        j.error.clear();
                    } else {
                        j.phase = Phase::Failed;
                        j.error = err.to_string();
                    }
                } else {
                    job.phase = Phase::Paused;
                    clean_work_dir(&job, false);
                }
            }
        }

        self.persist();
        self.emit_jobs(&app);

        if let Some((title, bytes, output_path)) = completed {
            let prefs = self.prefs.lock().unwrap().clone();
            if prefs.notify_on_complete {
                let body = if bytes > 0 {
                    format!("{title}（{}）", display::size(bytes as f64))
                } else {
                    title
                };
                tray::send_notification(&app, "拾帧 · 下载完成", &body);
            }
            let (any_pending, any_failed) = {
                let jobs = self.jobs.lock().unwrap();
                let pending = jobs.iter().any(|j| {
                    matches!(
                        j.phase,
                        Phase::Queued | Phase::Downloading | Phase::Processing | Phase::Pausing
                    )
                });
                let failed = jobs.iter().any(|j| j.phase == Phase::Failed);
                (pending, failed)
            };
            if !any_pending && prefs.post_action != "none" && !crate::app_update::pending() {
                match prefs.post_action.as_str() {
                    "open_dir" => tray::execute_post_action("open_dir", &output_path),
                    "sleep" | "shutdown" => {
                        if any_failed {
                            tray::send_notification(
                                &app,
                                "拾帧 · 已取消自动关机/休眠",
                                "队列中仍有失败任务，为防止丢数据已跳过自动关机/休眠。",
                            );
                        } else {
                            let action = prefs.post_action.clone();
                            // Reset one-shot power action immediately so it cannot re-trigger later!
                            let reset_prefs = {
                                let mut p = self.prefs.lock().unwrap();
                                p.post_action = "none".into();
                                p.clone()
                            };
                            self.persist();
                            let _ = app.emit("prefs:changed", reset_prefs);

                            // Force-restore main window from tray & push high-visibility OS notification
                            // so the user ALWAYS sees the 15-second cancellable countdown.
                            tray::restore_main_window(&app);
                            let action_cn = if action == "shutdown" { "自动关机" } else { "休眠电脑" };
                            tray::send_notification(
                                &app,
                                &format!("拾帧 · 15 秒后{action_cn}"),
                                "全部下载已完成，如需取消请在主窗口顶部横幅点击「取消」。",
                            );
                            let _ = app.emit(
                                "app:post-action-countdown",
                                PostActionEvent {
                                    action,
                                    seconds: 15,
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }
        }

        {
            let mut running = self.running_count.lock().unwrap();
            *running = running.saturating_sub(1);
            self.engine
                .read()
                .unwrap()
                .active_downloads
                .store(*running, Ordering::Relaxed);
        }

        self.refresh_tray(&app);
        self.notify.notify_one();
    }
}

pub(crate) fn test_home() -> Option<PathBuf> {
    std::env::var("SHIZHEN_TEST_HOME").ok()
        .filter(|path| !path.trim().is_empty())
        .map(PathBuf::from)
}

fn resolve_data_dir() -> PathBuf {
    if let Some(dir) = test_home() {
        return dir;
    }
    #[cfg(windows)]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("Shizhen");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".shizhen");
    }
    std::env::temp_dir().join("Shizhen")
}

fn resolve_download_dir() -> PathBuf {
    // Startup scans the default directory for orphaned work folders.
    if let Some(dir) = test_home() {
        return dir.join("downloads");
    }
    #[cfg(windows)]
    if let Ok(profile) = std::env::var("USERPROFILE") {
        return PathBuf::from(profile).join("Downloads").join("拾帧下载");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join("Downloads").join("拾帧下载");
    }
    std::env::temp_dir().join("ShizhenDownloads")
}

fn resolve_engine_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("SHIZHEN_ENGINE_DIR") {
        let p = PathBuf::from(custom);
        if p.is_dir() {
            return p;
        }
    }
    if let Some(dir) = shizhen_engine::setup::portable_dir() { return dir; }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("engine");
        if sibling.is_dir() {
            return sibling;
        }
    }
    if let Ok(mut cur) = std::env::current_dir() {
        for _ in 0..5 {
            let cand = cur.join("engine");
            if cand.is_dir() {
                return cand;
            }
            if !cur.pop() {
                break;
            }
        }
    }
    PathBuf::from("engine")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn stall_zeroes_speed_and_eta_once_without_losing_progress() {
        let now = Instant::now();
        let mut p = LiveProgress {
            updated: now,
            pending: true,
            event: JobProgressEvent {
                id: "job".into(),
                phase: Phase::Downloading,
                transfer: Transfer { speed: 125.0, eta: 12, bytes: 72, ..Default::default() },
            },
        };
        assert!(p.needs_publish(now + Duration::from_secs(1)));
        assert!(!p.needs_publish(now + Duration::from_millis(3999)));
        assert!(p.needs_publish(now + Duration::from_secs(4)));
        assert_eq!(p.event.transfer.speed, 0.0);
        assert_eq!(p.event.transfer.eta, 0);
        assert_eq!(p.event.transfer.bytes, 72);
        assert!(!p.needs_publish(now + Duration::from_secs(5)));
    }

    #[test]
    fn cookie_refresh_skips_invalid_and_deleted_files() {
        let dir = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let good = dir.join("good");
        let bad = dir.join("bad");
        fs::write(&good, "# Netscape HTTP Cookie File").unwrap();
        fs::write(&bad, "invalid").unwrap();
        let mut prefs = Preferences::default();
        for path in [&bad, &good] {
            prefs.cookie_profiles.push(shizhen_model::CookieProfile {
                id: Uuid::new_v4().to_string(),
                path: path.to_string_lossy().into_owned(),
                name: String::new(),
                enabled: true,
            });
        }
        assert_eq!(valid_cookie_paths(&prefs), vec![good.to_string_lossy()]);
        fs::remove_dir_all(dir).unwrap();
        assert!(valid_cookie_paths(&prefs).is_empty());
    }
}
