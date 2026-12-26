//! Shared strongly-typed operations for `shizhen-cli` and the built-in Stdio MCP Server.
//!
//! Every operation returns a deterministic `Serialize` DTO and a `CliError` with a semantic
//! exit code so AI Agents and scripts can branch reliably without scraping prose.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use serde::Serialize;
use shizhen_bt::{MagnetCatalog, MagnetReference};
use shizhen_direct::output::file_title;
use shizhen_engine::VideoEngine;
use shizhen_engine::state::StateStore;
use shizhen_model::{
    ClipRange, CompanionOptions, DirectMeta, EngineError, GalleryItem, GallerySelection, Job,
    MagnetSelection, MediaKind, Part, Phase, Preferences, Quality, SubtitleMode, Target, Transfer,
    display,
};
use shizhen_platforms::{extract_links, site_label};
use shizhen_probe::probe_file;
use shizhen_view_logic::{
    CategoryCountsVm, CompletedItemVm, QualityGroupsVm, filter_completed, group_qualities,
    quality_badge,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Semantic exit codes tailored for AI Agents & automation pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitKind {
    InvalidArgs = 2,
    UnsupportedOrAuth = 3,
    NetworkOrEngine = 4,
    DrmProtected = 5,
    IoOrNotFound = 6,
}

impl ExitKind {
    pub fn code_str(self) -> &'static str {
        match self {
            Self::InvalidArgs => "invalid_args",
            Self::UnsupportedOrAuth => "unsupported_or_auth",
            Self::NetworkOrEngine => "network_or_engine",
            Self::DrmProtected => "drm_protected",
            Self::IoOrNotFound => "io_error",
        }
    }

    pub fn exit_code(self) -> i32 {
        self as i32
    }
}

#[derive(Debug, Clone)]
pub struct CliError {
    pub kind: ExitKind,
    pub message: String,
}

impl CliError {
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self {
            kind: ExitKind::InvalidArgs,
            message: msg.into(),
        }
    }

    pub fn io(msg: impl Into<String>) -> Self {
        Self {
            kind: ExitKind::IoOrNotFound,
            message: msg.into(),
        }
    }

    pub fn from_engine(err: EngineError) -> Self {
        match err {
            EngineError::ProtectedMedia => Self {
                kind: ExitKind::DrmProtected,
                message: err.to_string(),
            },
            EngineError::UnsupportedPage(m) => Self {
                kind: ExitKind::UnsupportedOrAuth,
                message: m,
            },
            EngineError::Cancelled => Self {
                kind: ExitKind::NetworkOrEngine,
                message: "操作已取消。".into(),
            },
            EngineError::Message(m) => {
                let kind = if m.contains("不支持")
                    || m.contains("登录")
                    || m.contains("Cookie")
                    || m.contains("网页识别")
                    || m.contains("权限")
                    || m.contains("403")
                    || m.contains("付费")
                {
                    ExitKind::UnsupportedOrAuth
                } else if m.contains("不存在") || m.contains("无法读取") || m.contains("无法打开")
                {
                    ExitKind::IoOrNotFound
                } else {
                    ExitKind::NetworkOrEngine
                };
                Self { kind, message: m }
            }
        }
    }
}

pub type CliResult<T> = std::result::Result<T, CliError>;

#[derive(Debug, Clone, Default)]
pub struct EnvOverrides {
    pub engine_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub proxy_url: Option<String>,
    pub speed_limit_kbps: Option<u64>,
    pub direct_threads: Option<usize>,
    pub cookie_file: Option<String>,
}

pub struct RuntimeEnv {
    pub engine_dir: PathBuf,
    pub data_dir: PathBuf,
    pub default_download_dir: PathBuf,
    pub prefs: Preferences,
    pub engine: VideoEngine,
}

impl RuntimeEnv {
    pub fn init(ov: &EnvOverrides) -> CliResult<Self> {
        let data_dir = ov.data_dir.clone().unwrap_or_else(resolve_data_dir);
        let _ = fs::create_dir_all(&data_dir);
        let default_download_dir = resolve_download_dir();
        let engine_dir = ov.engine_dir.clone().unwrap_or_else(resolve_engine_dir);

        let mut store = StateStore::new(&data_dir);
        let loaded = store.load(&default_download_dir.to_string_lossy());
        let mut prefs = loaded.settings;

        if let Some(p) = &ov.proxy_url {
            prefs.proxy_url = Preferences::validate_proxy_url(p).map_err(CliError::from_engine)?;
        }
        if let Some(lim) = ov.speed_limit_kbps {
            prefs.speed_limit_kbps = lim;
        }
        if let Some(t) = ov.direct_threads {
            prefs.direct_threads = t.clamp(1, 8);
        }
        if let Some(cf) = &ov.cookie_file {
            if cf.trim().is_empty() {
                prefs.cookie_file.clear();
                prefs.cookie_profiles.clear();
            } else {
                VideoEngine::check_cookie_file(Path::new(cf)).map_err(CliError::from_engine)?;
                prefs.cookie_file = cf.clone();
                prefs.cookie_profiles.clear();
            }
        }

        let mut engine = VideoEngine::new(&engine_dir, &data_dir);
        engine.direct_threads = prefs.direct_threads.clamp(1, 8);
        engine.apply_network_config(
            (!prefs.proxy_url.trim().is_empty()).then(|| prefs.proxy_url.clone()),
            prefs.speed_limit_kbps,
        );
        let active_cookies: Vec<String> = prefs
            .active_cookie_paths()
            .into_iter()
            .filter(|p| VideoEngine::check_cookie_file(Path::new(p)).is_ok())
            .collect();
        engine.set_cookie_files(active_cookies);

        Ok(Self {
            engine_dir,
            data_dir,
            default_download_dir,
            prefs,
            engine,
        })
    }
}

/* ==================== Output DTOs ==================== */

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorOut {
    pub ok: bool,
    pub version: String,
    pub engine_ready: bool,
    pub engine_version: String,
    pub engine_dir: String,
    pub js_runtime: String,
    pub data_dir: String,
    pub default_dir: String,
    pub proxy_url: String,
    pub speed_limit_kbps: u64,
    pub direct_threads: usize,
    pub concurrency: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedLinkOut {
    pub url: String,
    pub site: String,
    pub is_magnet: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseOut {
    pub ok: bool,
    pub count: usize,
    pub links: Vec<ParsedLinkOut>,
    pub invalid_magnets: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SitesOut {
    pub ok: bool,
    pub total: usize,
    pub matched: usize,
    pub sites: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeFileOut {
    pub ok: bool,
    pub path: String,
    pub bytes: u64,
    pub size_label: String,
    pub container: String,
    pub width: u32,
    pub height: u32,
    pub pixels: i32,
    pub duration_seconds: f64,
    pub duration: String,
    pub has_video: bool,
    pub has_audio: bool,
    pub audio_codec: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagnetFileOut {
    pub index: usize,
    pub path: String,
    pub bytes: i64,
    pub size: String,
    pub is_video: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagnetInfoOut {
    pub url: String,
    pub name: String,
    pub version: String,
    pub discovery: String,
    pub total_bytes: i64,
    pub total_size: String,
    pub files: Vec<MagnetFileOut>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectOut {
    pub ok: bool,
    pub kind: String,
    pub url: String,
    pub site: String,
    pub title: String,
    pub author: String,
    pub duration: String,
    pub duration_seconds: f64,
    pub has_subtitles: bool,
    pub has_danmaku: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qualities: Option<QualityGroupsVm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direct: Option<DirectMeta>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gallery_items: Option<Vec<GalleryItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gallery_music_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub magnet: Option<MagnetInfoOut>,
}

#[derive(Debug, Clone, Default)]
pub struct DownloadParams {
    pub target: String,
    pub directory: Option<String>,
    pub quality: String,
    pub item: Option<i32>,
    pub clip: Option<String>,
    pub subtitles: String,
    pub subtitle_langs: Option<String>,
    pub include_auto_subs: bool,
    pub save_cover: bool,
    pub save_danmaku: bool,
    pub file_indices: Option<Vec<usize>>,
    pub videos_only: bool,
    pub image_indices: Option<Vec<i32>>,
    pub include_live: bool,
    pub include_music: bool,
    pub convert_webp_to_jpg: Option<bool>,
    pub filename_template: Option<String>,
    pub sync_history: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadOut {
    pub ok: bool,
    pub kind: String,
    pub title: String,
    pub site: String,
    pub quality: String,
    pub file_path: String,
    pub bytes: u64,
    pub size_label: String,
    pub pixels: i32,
    pub duration: String,
    pub companions: Vec<String>,
    pub directory: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryOut {
    pub ok: bool,
    pub active_queue_count: usize,
    pub counts: CategoryCountsVm,
    pub items: Vec<CompletedItemVm>,
}

/* ==================== Core Operations ==================== */

pub async fn op_doctor(env: &RuntimeEnv) -> CliResult<DoctorOut> {
    let ready = env.engine.ready();
    let engine_version = if ready {
        env.engine.version().await.unwrap_or_default()
    } else {
        String::new()
    };
    let js_runtime = match env.engine.js_runtime() {
        Some(("quickjs", _)) => "quickjs".into(),
        Some(("deno", _)) => "deno".into(),
        _ => "none".into(),
    };
    Ok(DoctorOut {
        ok: true,
        version: APP_VERSION.into(),
        engine_ready: ready,
        engine_version,
        engine_dir: env.engine_dir.to_string_lossy().into_owned(),
        js_runtime,
        data_dir: env.data_dir.to_string_lossy().into_owned(),
        default_dir: env.prefs.directory.clone(),
        proxy_url: env.prefs.proxy_url.clone(),
        speed_limit_kbps: env.prefs.speed_limit_kbps,
        direct_threads: env.prefs.direct_threads,
        concurrency: env.prefs.concurrency,
    })
}

pub fn op_parse(text: &str) -> ParseOut {
    let (urls, invalid_magnets) = extract_links(text);
    let links: Vec<ParsedLinkOut> = urls
        .into_iter()
        .map(|u| {
            let is_magnet = MagnetReference::starts(&u);
            let site = if is_magnet {
                "磁力链接".into()
            } else {
                site_label(&u)
            };
            ParsedLinkOut {
                url: u,
                site,
                is_magnet,
            }
        })
        .collect();
    ParseOut {
        ok: true,
        count: links.len(),
        links,
        invalid_magnets,
    }
}

pub async fn op_sites(env: &RuntimeEnv, search: Option<&str>, limit: usize) -> CliResult<SitesOut> {
    let all = env.engine.sites().await.map_err(CliError::from_engine)?;
    let total = all.len();
    let q = search.unwrap_or("").trim().to_ascii_lowercase();
    let filtered: Vec<String> = all
        .into_iter()
        .filter(|s| q.is_empty() || s.to_ascii_lowercase().contains(&q))
        .collect();
    let matched = filtered.len();
    let sites = if limit > 0 {
        filtered.into_iter().take(limit).collect()
    } else {
        filtered
    };
    Ok(SitesOut {
        ok: true,
        total,
        matched,
        sites,
    })
}

pub fn op_probe(path_str: &str) -> CliResult<ProbeFileOut> {
    let p = Path::new(path_str);
    if !p.is_file() {
        return Err(CliError::io(format!("找不到本地文件：{path_str}")));
    }
    let bytes = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let info = probe_file(p).map_err(CliError::from_engine)?;
    Ok(ProbeFileOut {
        ok: true,
        path: p.to_string_lossy().into_owned(),
        bytes,
        size_label: display::size(bytes as f64),
        container: info.container,
        width: info.width,
        height: info.height,
        pixels: info.pixels,
        duration_seconds: info.duration_seconds,
        duration: info.duration,
        has_video: info.has_video,
        has_audio: info.has_audio,
        audio_codec: info.audio_codec,
    })
}

enum ResolvedInput {
    TorrentFile(PathBuf),
    Magnet(String),
    Url(String),
}

fn resolve_input(raw: &str) -> CliResult<ResolvedInput> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::invalid(
            "请提供网址、分享文案、磁力链接或 .torrent 文件路径。",
        ));
    }
    let p = Path::new(trimmed);
    if p.is_file()
        && p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
    {
        return Ok(ResolvedInput::TorrentFile(p.to_path_buf()));
    }
    if MagnetReference::starts(trimmed) {
        return Ok(ResolvedInput::Magnet(trimmed.to_string()));
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return Ok(ResolvedInput::Url(trimmed.to_string()));
    }
    // Automatically extract first URL/magnet if an Agent passed raw share text!
    let (links, invalid_mags) = extract_links(trimmed);
    if let Some(first) = links.into_iter().next() {
        if MagnetReference::starts(&first) {
            return Ok(ResolvedInput::Magnet(first));
        }
        return Ok(ResolvedInput::Url(first));
    }
    if invalid_mags > 0 {
        return Err(CliError::invalid(
            "磁力链接格式不完整，请提供完整的 magnet:? 链接。",
        ));
    }
    Err(CliError::invalid(format!(
        "无法识别输入目标（既不是有效链接也不是 .torrent 文件）：{trimmed}"
    )))
}

fn catalog_to_out(reference: &MagnetReference, cat: &MagnetCatalog) -> MagnetInfoOut {
    MagnetInfoOut {
        url: reference.url.clone(),
        name: cat.name.clone(),
        version: reference.version().to_string(),
        discovery: reference.discovery(),
        total_bytes: cat.bytes,
        total_size: display::size(cat.bytes as f64),
        files: cat
            .files
            .iter()
            .map(|f| MagnetFileOut {
                index: f.index,
                path: f.path.clone(),
                bytes: f.bytes,
                size: f.size_display(),
                is_video: f.is_video(),
            })
            .collect(),
    }
}

pub async fn op_inspect(
    env: &RuntimeEnv,
    raw_input: &str,
    item: Option<i32>,
    page: usize,
) -> CliResult<InspectOut> {
    match resolve_input(raw_input)? {
        ResolvedInput::TorrentFile(path) => {
            let (cat, reference) =
                VideoEngine::load_torrent_file(&path).map_err(CliError::from_engine)?;
            let mag = catalog_to_out(&reference, &cat);
            Ok(InspectOut {
                ok: true,
                kind: "torrent".into(),
                url: reference.url,
                site: "BitTorrent".into(),
                title: cat.name,
                author: String::new(),
                duration: String::new(),
                duration_seconds: 0.0,
                has_subtitles: false,
                has_danmaku: false,
                qualities: None,
                direct: None,
                entries: vec![],
                gallery_items: None,
                gallery_music_url: None,
                magnet: Some(mag),
            })
        }
        ResolvedInput::Magnet(url) => {
            let reference = MagnetReference::parse(&url).map_err(CliError::from_engine)?;
            let cat = env
                .engine
                .get_magnet_files(&reference.url, CancellationToken::new())
                .await
                .map_err(CliError::from_engine)?;
            let mag = catalog_to_out(&reference, &cat);
            Ok(InspectOut {
                ok: true,
                kind: "magnet".into(),
                url: reference.url,
                site: "磁力链接".into(),
                title: cat.name,
                author: String::new(),
                duration: String::new(),
                duration_seconds: 0.0,
                has_subtitles: false,
                has_danmaku: false,
                qualities: None,
                direct: None,
                entries: vec![],
                gallery_items: None,
                gallery_music_url: None,
                magnet: Some(mag),
            })
        }
        ResolvedInput::Url(url) => {
            let target = Target {
                url: url.clone(),
                item,
                from_page: false,
            };
            let res = env
                .engine
                .inspect(&target, page, None)
                .await
                .map_err(CliError::from_engine)?;
            let kind = if res.is_collection() {
                "playlist"
            } else if res.is_gallery() {
                "gallery"
            } else if res
                .formats
                .first()
                .is_some_and(|q| q.effective_kind() == MediaKind::File)
            {
                "file"
            } else if res
                .formats
                .first()
                .is_some_and(|q| q.effective_kind() == MediaKind::Audio)
            {
                "audio"
            } else {
                "video"
            };
            let qualities = if !res.formats.is_empty() {
                Some(group_qualities(&res.formats, env.prefs.preferred_pixels))
            } else {
                None
            };
            Ok(InspectOut {
                ok: true,
                kind: kind.into(),
                url: url.clone(),
                site: site_label(&url),
                title: res.title,
                author: res.author,
                duration: res.duration,
                duration_seconds: res.duration_seconds,
                has_subtitles: res.has_subtitles,
                has_danmaku: res.has_danmaku,
                qualities,
                direct: res.direct,
                entries: res.entries,
                gallery_items: res.gallery_items,
                gallery_music_url: res.gallery_music_url,
                magnet: None,
            })
        }
    }
}

pub async fn op_download(
    env: &RuntimeEnv,
    params: DownloadParams,
    on_progress: Arc<dyn Fn(Transfer) + Send + Sync>,
) -> CliResult<DownloadOut> {
    let _worker = shizhen_engine::state::work_guard(&env.data_dir, false)
        .map_err(|e| CliError::io(e.to_string()))?;
    let keep = params.sync_history;
    let job = prepare_job(env, params).await?;
    execute(env, job, keep, on_progress).await
}

async fn execute(
    env: &RuntimeEnv,
    mut job: Job,
    keep: bool,
    on_progress: Arc<dyn Fn(Transfer) + Send + Sync>,
) -> CliResult<DownloadOut> {
    let saved = env
        .engine
        .download_cancellable(&job, on_progress, None, CancellationToken::new())
        .await
        .map_err(CliError::from_engine)?;
    job.phase = Phase::Completed;
    job.percent = 100.;
    job.file_path = saved.path;
    job.file_size = saved.bytes;
    job.saved_pixels = saved.pixels;
    job.saved_duration = saved.duration;
    job.companion_files = saved.companions;
    job.completed_at = Some(Utc::now());
    let out = download_result(&job);
    if keep {
        StateStore::new(&env.data_dir)
            .append_completed(job)
            .map_err(|e| {
                CliError::io(format!(
                    "文件已保存到 {}，历史记录写入失败：{e}",
                    out.file_path
                ))
            })?;
    }
    Ok(out)
}

fn download_result(job: &Job) -> DownloadOut {
    DownloadOut {
        ok: true,
        kind: format!("{:?}", job.quality.effective_kind()).to_ascii_lowercase(),
        title: job.title.clone(),
        site: job.site.clone(),
        quality: if job.magnet.is_some() {
            "原文件".into()
        } else {
            quality_badge(&job.quality)
        },
        file_path: job.file_path.clone(),
        bytes: job.file_size,
        size_label: display::size(job.file_size as f64),
        pixels: job.saved_pixels,
        duration: job.saved_duration.clone(),
        companions: job.companion_files.clone(),
        directory: job.directory.clone(),
    }
}

pub async fn mcp_download(
    env: &RuntimeEnv,
    params: DownloadParams,
    wait: bool,
    overrides: bool,
) -> CliResult<serde_json::Value> {
    use serde_json::json;
    use shizhen_engine::queue::{Request, call};
    let _worker = shizhen_engine::state::work_guard(&env.data_dir, false)
        .map_err(|e| CliError::io(e.to_string()))?;
    let keep = params.sync_history;
    let desktop = call(&env.data_dir, Request::List)
        .await
        .map_err(CliError::io)?
        .is_some();
    if !desktop && !wait {
        return Err(CliError::invalid(
            "异步入队需要先启动同一数据目录的拾帧桌面端",
        ));
    }
    if desktop && overrides {
        return Err(CliError::invalid(
            "桌面队列使用统一网络设置。请移除单独的代理、限速、Cookie 或线程参数，或退出桌面端后独立下载。",
        ));
    }
    let mut job = prepare_job(env, params).await?;
    job.mcp = true;
    let id = job.id;
    if !desktop {
        let result = execute(env, job, keep, Arc::new(|_| {})).await?;
        let mut value = json!(result);
        value["jobId"] = json!(id);
        value["mode"] = json!("standalone");
        return Ok(value);
    }
    let mut request = Request::Submit(Box::new(job.clone()), keep);
    loop {
        let status = call(&env.data_dir, request)
            .await
            .map_err(|e| CliError::io(format!("{e}（任务 {id}）")))?
            .and_then(|mut rows| rows.pop())
            .ok_or_else(|| CliError::io(format!("桌面端已退出，请重新打开并检查任务 {id}")))?;
        if !wait {
            return Ok(json!({"ok":true,"mode":"desktop","jobId":id,"phase":status.phase}));
        }
        match status.phase {
            Phase::Completed => {
                job.file_path = status.file_path;
                job.file_size = status.bytes;
                job.saved_pixels = status.pixels;
                job.saved_duration = status.duration;
                job.companion_files = status.companions;
                let mut value = json!(download_result(&job));
                value["jobId"] = json!(id);
                value["mode"] = json!("desktop");
                return Ok(value);
            }
            Phase::Failed => {
                return Err(CliError {
                    kind: ExitKind::NetworkOrEngine,
                    message: format!("{}（任务 {id}）", status.error),
                });
            }
            _ => {}
        }
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        request = Request::Status(id);
    }
}

async fn prepare_job(env: &RuntimeEnv, params: DownloadParams) -> CliResult<Job> {
    let dir = params
        .directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| env.prefs.directory.clone());
    fs::create_dir_all(&dir).map_err(|_| CliError::io(format!("无法创建输出目录：{dir}")))?;

    let dir = std::path::absolute(&dir)
        .map_err(|e| CliError::io(e.to_string()))?
        .to_string_lossy()
        .into_owned();
    let tpl = params
        .filename_template
        .clone()
        .unwrap_or_else(|| env.prefs.filename_template.clone());

    let cancel = CancellationToken::new();

    match resolve_input(&params.target)? {
        ResolvedInput::TorrentFile(path) => {
            let (cat, reference) =
                VideoEngine::load_torrent_file(&path).map_err(CliError::from_engine)?;
            prepare_catalog(
                reference,
                cat,
                dir,
                tpl,
                params.file_indices,
                params.videos_only,
            )
        }
        ResolvedInput::Magnet(url) => {
            let reference = MagnetReference::parse(&url).map_err(CliError::from_engine)?;
            let cat = env
                .engine
                .get_magnet_files(&reference.url, cancel.clone())
                .await
                .map_err(CliError::from_engine)?;
            prepare_catalog(
                reference,
                cat,
                dir,
                tpl,
                params.file_indices,
                params.videos_only,
            )
        }
        ResolvedInput::Url(url) => {
            let target = Target {
                url: url.clone(),
                item: params.item,
                from_page: false,
            };
            let probe = env
                .engine
                .inspect(&target, 0, None)
                .await
                .map_err(CliError::from_engine)?;

            if probe.is_collection() {
                return Err(CliError::invalid(format!(
                    "该链接是包含 {} 集的合集/播放列表；请先运行 inspect 查看分集索引，并通过 --item <序号> 下载指定分集。",
                    probe.entries.len()
                )));
            }

            let site = site_label(&url);
            let title = file_title(
                if probe.title.is_empty() {
                    "未命名媒体"
                } else {
                    &probe.title
                },
                120,
            );

            let (quality, gallery_sel, direct_meta) = if probe.is_gallery() {
                let items = probe.gallery_items.as_deref().unwrap_or(&[]);
                let indices: Vec<i32> = match params.image_indices {
                    Some(ref wanted) if !wanted.is_empty() => wanted
                        .iter()
                        .copied()
                        .filter(|idx| items.iter().any(|it| it.index == *idx))
                        .collect(),
                    _ => items.iter().map(|it| it.index).collect(),
                };
                if indices.is_empty() {
                    return Err(CliError::invalid("未选中任何有效的图集图片序号。"));
                }
                let q = Quality {
                    selector: "gallery".into(),
                    kind: MediaKind::Gallery,
                    ..default_quality()
                };
                let sel = GallerySelection {
                    indices,
                    include_live_photos: params.include_live,
                    include_music: params.include_music && probe.gallery_music_url.is_some(),
                    convert_webp_to_jpg: params
                        .convert_webp_to_jpg
                        .unwrap_or(env.prefs.convert_webp_to_jpg),
                };
                (q, Some(sel), None)
            } else {
                if probe.formats.is_empty() {
                    return Err(CliError {
                        kind: ExitKind::UnsupportedOrAuth,
                        message: "未能从该页面找到可下载的媒体流。".into(),
                    });
                }
                let q =
                    select_quality(&probe.formats, &params.quality, env.prefs.preferred_pixels)?;
                (q, None, probe.direct.clone())
            };

            let clip = match params
                .clip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(spec) => parse_clip_spec(
                    spec,
                    (probe.duration_seconds > 0.0).then_some(probe.duration_seconds),
                )?,
                None => None,
            };

            let sub_mode = match params.subtitles.trim().to_ascii_lowercase().as_str() {
                "" | "none" | "off" => SubtitleMode::None,
                "external" | "srt" | "vtt" => SubtitleMode::External,
                "embed" | "mux" => SubtitleMode::Embed,
                other => {
                    return Err(CliError::invalid(format!(
                        "不支持的字幕模式 '{other}'，请使用 none / external / embed。"
                    )));
                }
            };
            let comp = CompanionOptions {
                subtitles: sub_mode,
                subtitle_langs: params
                    .subtitle_langs
                    .unwrap_or_else(CompanionOptions::default_langs),
                include_auto_subs: params.include_auto_subs,
                save_cover: params.save_cover,
                save_danmaku: params.save_danmaku,
            }
            .normalize();
            let companions = comp.has_any().then_some(comp);

            let job = Job {
                id: Uuid::new_v4(),
                source: target,
                title: title.clone(),
                author: probe.author.clone(),
                site: site.clone(),
                filename_template: tpl,
                quality: quality.clone(),
                magnet: None,
                direct: direct_meta,
                gallery: gallery_sel,
                companions,
                clip,
                thumbnail: probe.thumbnail.clone(),
                directory: dir.clone(),
                duration: probe.duration.clone(),
                phase: Phase::Downloading,
                error: String::new(),
                percent: 0.0,
                file_path: String::new(),
                file_size: 0,
                saved_pixels: 0,
                saved_duration: String::new(),
                companion_files: vec![],
                completed_at: None,
                mcp: false,
                transient: false,
            };

            Ok(job)
        }
    }
}

fn prepare_catalog(
    reference: MagnetReference,
    cat: MagnetCatalog,
    dir: String,
    tpl: String,
    file_indices: Option<Vec<usize>>,
    videos_only: bool,
) -> CliResult<Job> {
    let indices: Vec<usize> = if let Some(wanted) = file_indices
        && !wanted.is_empty()
    {
        wanted
            .into_iter()
            .filter(|i| cat.files.iter().any(|f| f.index == *i))
            .collect()
    } else if videos_only {
        cat.files
            .iter()
            .filter(|f| f.is_video())
            .map(|f| f.index)
            .collect()
    } else {
        cat.files.iter().map(|f| f.index).collect()
    };
    if indices.is_empty() {
        return Err(CliError::invalid("种子中没有匹配所选条件的文件。"));
    }

    let title = file_title(&cat.name, 120);
    let job = Job {
        id: Uuid::new_v4(),
        source: Target::new(reference.url),
        title: title.clone(),
        author: String::new(),
        site: "BitTorrent".into(),
        filename_template: tpl,
        quality: Quality::magnet(),
        magnet: Some(MagnetSelection { indices }),
        direct: None,
        gallery: None,
        companions: None,
        clip: None,
        thumbnail: String::new(),
        directory: dir.clone(),
        duration: String::new(),
        phase: Phase::Downloading,
        error: String::new(),
        percent: 0.0,
        file_path: String::new(),
        file_size: 0,
        saved_pixels: 0,
        saved_duration: String::new(),
        companion_files: vec![],
        completed_at: None,
        mcp: false,
        transient: false,
    };

    VideoEngine::prepare_magnet(&job, &cat).map_err(CliError::from_engine)?;
    Ok(job)
}

pub fn op_history(env: &RuntimeEnv, kind_filter: &str, query: &str, limit: usize) -> HistoryOut {
    let mut store = StateStore::new(&env.data_dir);
    let loaded = store.load(&env.default_download_dir.to_string_lossy());
    let active_queue_count = loaded
        .jobs
        .iter()
        .filter(|j| j.phase != Phase::Completed)
        .count();
    let mut view = filter_completed(&loaded.jobs, kind_filter, query);
    if limit > 0 && view.items.len() > limit {
        view.items.truncate(limit);
    }
    HistoryOut {
        ok: true,
        active_queue_count,
        counts: view.counts,
        items: view.items,
    }
}

/* ==================== Parsing & Selection Helpers ==================== */

fn default_quality() -> Quality {
    Quality {
        selector: String::new(),
        pixels: 0,
        resolution: String::new(),
        container: String::new(),
        bytes: 0,
        estimated: false,
        fps: 0,
        separate_audio: false,
        codec: String::new(),
        share_key: String::new(),
        convert_from: 0,
        kbps: 0,
        kind: MediaKind::Video,
        audio_format: String::new(),
    }
}

pub fn select_quality(
    formats: &[Quality],
    spec: &str,
    default_preferred: i32,
) -> CliResult<Quality> {
    let s = spec.trim().to_ascii_lowercase();
    if s.is_empty() || s == "auto" {
        return Ok(Quality::pick(formats, default_preferred, false));
    }
    if s == "best" || s == "max" {
        return Ok(Quality::pick(formats, 0, false));
    }
    if let Some(rest) = s.strip_prefix("index:") {
        let idx: usize = rest
            .parse()
            .map_err(|_| CliError::invalid(format!("无效的画质索引：{spec}")))?;
        return formats.get(idx).cloned().ok_or_else(|| {
            CliError::invalid(format!(
                "画质索引 {idx} 超出范围（共 {} 项）。",
                formats.len()
            ))
        });
    }
    if matches!(s.as_str(), "audio" | "original" | "m4a") {
        return Ok(Quality::pick(formats, -1, false));
    }
    if s == "mp3" {
        return Ok(Quality::pick(formats, -2, false));
    }
    if s == "flac" {
        return Ok(Quality::pick(formats, -3, false));
    }
    let pixels = match s.as_str() {
        "4k" | "2160" | "2160p" => 2160,
        "2k" | "1440" | "1440p" => 1440,
        other => other
            .trim_end_matches('p')
            .parse::<i32>()
            .map_err(|_| {
                CliError::invalid(format!(
                    "不支持的画质参数 '{spec}'，可用：best / 4k / 1080p / 720p / 480p / audio / mp3 / flac / index:<n>"
                ))
            })?,
    };
    Ok(Quality::pick(formats, pixels, false))
}

pub fn parse_clip_spec(spec: &str, max_duration: Option<f64>) -> CliResult<Option<ClipRange>> {
    let normalized = spec.replace('–', "-").replace('—', "-");
    let (start, end) = normalized.split_once('-').ok_or_else(|| {
        CliError::invalid("截取范围请使用「开始-结束」格式，例如 00:15-01:30 或 00:30-。")
    })?;
    ClipRange::try_parse(start.trim(), end.trim(), max_duration).map_err(CliError::invalid)
}

pub fn parse_usize_list(raw: &str) -> CliResult<Vec<usize>> {
    let mut out = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let v: usize = part
            .parse()
            .map_err(|_| CliError::invalid(format!("无效的文件序号：{part}")))?;
        out.push(v);
    }
    Ok(out)
}

pub fn parse_i32_list(raw: &str) -> CliResult<Vec<i32>> {
    let mut out = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let v: i32 = part
            .parse()
            .map_err(|_| CliError::invalid(format!("无效的图片序号：{part}")))?;
        out.push(v);
    }
    Ok(out)
}

pub fn resolve_data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("SHIZHEN_TEST_HOME")
        && !custom.trim().is_empty()
    {
        return PathBuf::from(custom);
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
    if let Some(dir) = shizhen_engine::setup::portable_dir() {
        return dir;
    }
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
