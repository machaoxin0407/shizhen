pub mod cookies;
pub mod diagnostics;
pub mod metadata;
pub mod problems;
pub mod process;
pub mod state;
pub mod updater;
pub mod setup;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use regex::Regex;
use shizhen_bt::{MagnetCatalog, MagnetReference};
use shizhen_direct::output::{clean_work_dir, commit_file, is_audio, is_symlink, is_video, prepare_work_dir, validate_file, work_dir};
use shizhen_direct::throttle::BandwidthLimiter;
use shizhen_direct::{DirectClient, accepts_url, is_likely_direct_url};
use shizhen_hls::{PageKind, PageMedia, fetch_hls_track, select_clip_pieces};
use shizhen_model::{ClipRange, EngineError, Job, MediaKind, ProbeResult, Quality, Result, SavedFile, SubtitleMode, Target, Transfer, display};
use shizhen_platforms::{ShareClient, Site, check_http_url, convert_xml_file_to_ass, urls};
use shizhen_probe::{detect_image_extension, probe_file};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::metadata::{PAGE_SIZE, read_metadata};
use crate::process::{run_process, run_process_cancellable};

#[derive(Clone)]
pub struct VideoEngine {
    pub folder: PathBuf,
    sessions: PathBuf,
    direct: DirectClient,
    share: ShareClient,
    pub limiter: BandwidthLimiter,
    pub active_downloads: Arc<AtomicUsize>,
    pub proxy_url: Option<String>,
    pub cookie_file: Option<String>,
    pub cookie_files: Vec<String>,
    pub direct_threads: usize,
}

impl VideoEngine {
    pub fn new(folder: impl Into<PathBuf>, private_folder: impl Into<PathBuf>) -> Self {
        let private = private_folder.into();
        let limiter = BandwidthLimiter::unlimited();
        Self {
            folder: folder.into(),
            sessions: private.join("sessions"),
            direct: DirectClient::with_config(None, limiter.clone()),
            share: ShareClient::with_config(None, limiter.clone()),
            limiter,
            active_downloads: Arc::new(AtomicUsize::new(0)),
            proxy_url: None,
            cookie_file: None,
            cookie_files: Vec::new(),
            direct_threads: 4,
        }
    }

    fn sync_share_cookies(&mut self) {
        let files = self.effective_cookie_files();
        if files.is_empty() {
            self.share.set_cookie_lookup(None);
        } else {
            self.share.set_cookie_lookup(Some(Arc::new(move |url: &Url| {
                cookies::cookie_header_for_url(&files, url)
            })));
        }
    }

    pub fn set_cookie_files(&mut self, files: Vec<String>) {
        self.cookie_file = files.first().cloned();
        self.cookie_files = files;
        self.sync_share_cookies();
    }

    pub fn effective_cookie_files(&self) -> Vec<String> {
        if !self.cookie_files.is_empty() {
            return self.cookie_files.clone();
        }
        self.cookie_file
            .iter()
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .collect()
    }

    pub fn has_cookies(&self) -> bool {
        !self.effective_cookie_files().is_empty()
    }

    pub fn has_cookies_for_site(&self, site: Site, url: &Url) -> bool {
        let files = self.effective_cookie_files();
        if files.is_empty() {
            return false;
        }
        let domains: Vec<String> = match site {
            Site::Douyin => vec!["douyin.com".into(), "iesdouyin.com".into()],
            Site::RedNote => vec!["xiaohongshu.com".into()],
            Site::Kuaishou => vec!["kuaishou.com".into()],
            Site::WeChat => vec!["qq.com".into()],
            Site::Weibo => vec!["weibo.com".into(), "weibo.cn".into()],
            Site::Xiaoyuzhou => vec!["xiaoyuzhoufm.com".into()],
            Site::Ximalaya => vec!["ximalaya.com".into()],
            Site::Bilibili => vec!["bilibili.com".into()],
            Site::Other => url
                .host_str()
                .map(cookies::normalize_site_domain)
                .filter(|d| !d.is_empty())
                .into_iter()
                .collect(),
        };
        let refs: Vec<&str> = domains.iter().map(String::as_str).collect();
        cookies::has_valid_cookies_for_domains(&files, &refs)
    }

    /// Apply HTTP/SOCKS5 proxy URL and live global speed cap (KiB/s, 0 = unlimited).
    pub fn apply_network_config(&mut self, proxy_url: Option<String>, speed_limit_kbps: u64) {
        self.limiter.set_limit_kbps(speed_limit_kbps);
        let clean = proxy_url.filter(|s| !s.trim().is_empty());
        if self.proxy_url != clean {
            self.proxy_url = clean.clone();
            self.direct = DirectClient::with_config(clean.as_deref(), self.limiter.clone());
            self.share = ShareClient::with_config(clean.as_deref(), self.limiter.clone());
            self.sync_share_cookies();
        }
    }

    fn exe(&self, name: &str) -> PathBuf {
        #[cfg(windows)]
        let file = format!("{name}.exe");
        #[cfg(not(windows))]
        let file = name.to_string();
        self.folder.join(file)
    }

    fn yt_dlp(&self) -> PathBuf {
        self.exe("yt-dlp")
    }

    fn ffmpeg(&self) -> PathBuf {
        self.exe("ffmpeg")
    }

    /// Prefer lightweight QuickJS (~1.9 MB) over Deno (~96.5 MB) when available!
    pub fn js_runtime(&self) -> Option<(&'static str, PathBuf)> {
        let qjs = self.exe("qjs");
        if qjs.is_file() {
            return Some(("quickjs", qjs));
        }
        let deno = self.exe("deno");
        if deno.is_file() {
            return Some(("deno", deno));
        }
        None
    }

    /// Notice: `ffprobe` is NO LONGER required — replaced by pure-Rust `shizhen-probe` (-105 MB)!
    pub fn ready(&self) -> bool {
        self.yt_dlp().is_file() && self.ffmpeg().is_file() && self.js_runtime().is_some()
    }

    pub fn clear_expired_sessions(&self) {
        if let Ok(entries) = fs::read_dir(&self.sessions) {
            for e in entries.flatten() {
                let p = e.path();
                if let Some(name) = p.file_name().and_then(|s| s.to_str())
                    && name.starts_with("login-")
                    && name.ends_with(".tmp")
                {
                    let _ = fs::remove_file(p);
                }
            }
        }
    }

    pub fn check_cookie_file(path: &Path) -> Result<()> {
        cookies::check_cookie_file(path)
    }

    pub fn inspect_cookie_file(path: &Path) -> cookies::CookieInspection {
        cookies::inspect_cookie_file(path)
    }

    fn common_yt_args(&self, target: &Target, login_path: Option<&Path>) -> Result<Vec<String>> {
        if check_http_url(&target.url).is_none() || target.item.is_some_and(|i| i <= 0) {
            return Err(EngineError::msg("请输入有效的 HTTP 或 HTTPS 链接。"));
        }
        if !self.ready() {
            return Err(EngineError::msg("引擎不完整。请保留程序旁的整个 engine 文件夹。"));
        }
        let (js_kind, js_path) = self.js_runtime().unwrap();
        let mut opts: Vec<String> = vec![
            "--ignore-config", "--no-plugin-dirs", "--no-remote-components",
            "--no-js-runtimes", "--js-runtimes",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        opts.push(format!("{js_kind}:{}", js_path.display()));
        opts.extend(
            [
                "--ffmpeg-location", &self.folder.to_string_lossy(),
                "--color", "never", "--encoding", "utf-8", "--no-warnings",
                "--socket-timeout", "18", "--retries", "3", "--extractor-retries", "1",
                "--windows-filenames",
                if target.item.is_some() { "--yes-playlist" } else { "--no-playlist" },
            ]
            .into_iter()
            .map(String::from),
        );
        if let Some(lp) = login_path {
            opts.push("--cookies".to_string());
            opts.push(lp.to_string_lossy().into_owned());
        }
        if let Some(ref proxy) = self.proxy_url
            && !proxy.trim().is_empty()
        {
            opts.push("--proxy".to_string());
            opts.push(proxy.clone());
        }
        Ok(opts)
    }

    pub async fn version(&self) -> Result<String> {
        let out = run_process(
            &self.yt_dlp(),
            &["--ignore-config".into(), "--no-plugin-dirs".into(), "--version".into()],
            None,
            64 * 1024,
        )
        .await?;
        Ok(out.trim().to_string())
    }

    pub async fn sites(&self) -> Result<Vec<String>> {
        let out = run_process(
            &self.yt_dlp(),
            &[
                "--ignore-config".into(),
                "--no-plugin-dirs".into(),
                "--encoding".into(),
                "utf-8".into(),
                "--list-extractors".into(),
            ],
            None,
            4 * 1024 * 1024,
        )
        .await?;
        let mut list: Vec<String> = out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().contains("currently broken"))
            .map(String::from)
            .collect();
        list.sort_by_key(|a| a.to_ascii_lowercase());
        list.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        Ok(list)
    }

    pub async fn inspect(
        &self,
        target: &Target,
        page: usize,
        page_media: Option<&mut PageMedia>,
    ) -> Result<ProbeResult> {
        self.inspect_cancellable(target, page, page_media, CancellationToken::new())
            .await
    }

    pub async fn inspect_cancellable(
        &self,
        target: &Target,
        page: usize,
        mut page_media: Option<&mut PageMedia>,
        cancel: CancellationToken,
    ) -> Result<ProbeResult> {
        if cancel.is_cancelled() {
            return Err(EngineError::msg("已取消解析。"));
        }
        let address = check_http_url(&target.url)
            .ok_or_else(|| EngineError::msg("请输入有效的 HTTP 或 HTTPS 链接。"))?;
        let url = Url::parse(&address).map_err(|_| EngineError::msg("无效的链接。"))?;
        let site = urls::owner(&url);
        let cancel_inner = cancel.clone();

        let fut = async {
            if target.from_page {
                let media = page_media
                    .as_deref_mut()
                    .filter(|m| m.reader.available() && accepts_url(&url, &m.address))
                    .ok_or_else(|| EngineError::msg("网页会话已结束。请重新识别原网页并选择视频。"))?;
                if media.kind == PageKind::Hls {
                    return media.inspect(target).await;
                }
                if media.kind == PageKind::File {
                    return self.inspect_page_file(target, media).await;
                }
                let inspected = self
                    .inspect_with_engine(target, page, Some(media), cancel_inner.clone())
                    .await?;
                if inspected.is_collection() {
                    return Err(EngineError::msg("请选择播放器中的具体视频。"));
                }
                return Ok(ProbeResult {
                    title: if !media.title.is_empty() { media.title.clone() } else { inspected.title },
                    author: "网页视频".to_string(),
                    thumbnail: String::new(),
                    ..inspected
                });
            }

            let mut target = target.clone();
            if site == Site::Bilibili {
                target = self.share.bili_target(&target).await?;
            }
            if urls::needs_share_page(&url, site) {
                // Only route through yt-dlp first when enabled cookies actually contain
                // valid credentials for THIS platform — never let YouTube/Bilibili cookies
                // hijack Douyin / Xiaohongshu / Kuaishou / Weibo / Xiaoyuzhou parsing!
                // And even when site cookies exist, fall back to built-in ShareClient on any
                // yt-dlp failure (e.g. photo galleries / 403) so native resolution still works.
                if target.item.is_none() && self.has_cookies_for_site(site, &url) {
                    if let Ok(res) = self
                        .inspect_with_engine(&target, page, None, cancel_inner.clone())
                        .await
                    {
                        return Ok(res);
                    }
                    if cancel_inner.is_cancelled() {
                        return Err(EngineError::msg("已取消解析。"));
                    }
                }
                let share = self.share.resolve(&target, false).await?;
                return share.inspect(&target, page);
            }

            if site == Site::Other && target.item.is_none() && is_likely_direct_url(&url)
                && let Some(direct) = self.direct.try_probe(&target, None, None, None, false).await?
            {
                return Ok(direct);
            }

            match self
                .inspect_with_engine(&target, page, None, cancel_inner.clone())
                .await
            {
                Ok(res) => Ok(res),
                Err(EngineError::UnsupportedPage(msg)) if site == Site::Other && target.item.is_none() => {
                    if let Some(direct) = self.direct.try_probe(&target, None, None, None, false).await? {
                        Ok(direct)
                    } else {
                        Err(EngineError::UnsupportedPage(msg))
                    }
                }
                Err(e) => Err(e),
            }
        };

        tokio::select! {
            _ = cancel.cancelled() => Err(EngineError::msg("已取消解析。")),
            res = tokio::time::timeout(Duration::from_secs(95), fut) => {
                res.map_err(|_| EngineError::msg("解析超时。请检查网络或稍后重试。"))?
            }
        }
    }

    async fn inspect_page_file(&self, target: &Target, media: &PageMedia) -> Result<ProbeResult> {
        let cookies = media.reader.cookie_header(&media.address).await;
        let origin = Url::parse(&target.url).unwrap();
        let referer = media
            .headers
            .as_ref()
            .and_then(|h| h.get("Referer").cloned())
            .unwrap_or_else(|| format!("{}://{}/", origin.scheme(), origin.host_str().unwrap_or_default()));
        let probe_target = Target::new(media.address.as_str());
        let direct = self
            .direct
            .try_probe(&probe_target, media.headers.as_ref(), cookies.as_deref(), Some(&referer), true)
            .await?;
        let ext = direct
            .as_ref()
            .and_then(|d| d.direct.as_ref())
            .map(|m| m.extension.as_str())
            .filter(|e| is_video(Path::new(&format!("x{e}"))))
            .unwrap_or(".mp4");
        let container = ext.trim_start_matches('.').to_ascii_uppercase();
        let size = direct.as_ref().and_then(|d| d.direct.as_ref()).map(|m| m.content_length).unwrap_or(0);
        let formats = vec![
            Quality {
                selector: "web-file".into(), pixels: 0, resolution: String::new(), container,
                bytes: size, estimated: false, fps: 0, separate_audio: false,
                codec: if direct.as_ref().and_then(|d| d.direct.as_ref()).is_some_and(|m| m.supports_range) {
                    "支持断点续传".into()
                } else { String::new() },
                share_key: String::new(), convert_from: 0, kbps: 0, kind: MediaKind::Video, audio_format: String::new(),
            },
            Quality {
                selector: "web-file-audio".into(), pixels: 0, resolution: String::new(), container: "M4A".into(),
                bytes: 0, estimated: true, fps: 0, separate_audio: false, codec: String::new(),
                share_key: String::new(), convert_from: 0, kbps: 0, kind: MediaKind::Audio, audio_format: "original".into(),
            },
            Quality {
                selector: "web-file-mp3".into(), pixels: 0, resolution: String::new(), container: "MP3".into(),
                bytes: 0, estimated: true, fps: 0, separate_audio: false, codec: "MP3".into(),
                share_key: String::new(), convert_from: 0, kbps: 0, kind: MediaKind::Audio, audio_format: "mp3".into(),
            },
        ];
        Ok(ProbeResult {
            title: if !media.title.is_empty() {
                media.title.clone()
            } else {
                direct.as_ref().map(|d| d.title.clone()).unwrap_or_else(|| target.url.clone())
            },
            author: "网页视频".into(),
            duration: String::new(),
            thumbnail: String::new(),
            formats,
            entries: vec![],
            has_more: false,
            duration_seconds: 0.0,
            has_subtitles: false,
            subtitle_tracks: vec![],
            has_danmaku: false,
            direct: direct.and_then(|d| d.direct),
            gallery_items: None,
            gallery_music_url: None,
        })
    }

    async fn inspect_with_engine(
        &self,
        target: &Target,
        page: usize,
        page_media: Option<&PageMedia>,
        cancel: CancellationToken,
    ) -> Result<ProbeResult> {
        let page_cookies = match page_media {
            Some(m) => m.reader.netscape_cookies(&m.address).await,
            None => None,
        };
        let sources = if target.from_page {
            Vec::new()
        } else {
            self.effective_cookie_files()
        };
        let login = LoginCopy::new(&sources, &self.sessions, page_cookies.as_deref())?;
        let mut opts = self.common_yt_args(target, login.path())?;
        let start = 1 + page * PAGE_SIZE;
        opts.extend(
            [
                "--dump-single-json".into(),
                "--skip-download".into(),
                "--no-progress".into(),
                "--playlist-items".into(),
                target
                    .item
                    .map(|i| i.to_string())
                    .unwrap_or_else(|| format!("{start}:{}", start + PAGE_SIZE)),
            ],
        );
        if target.item.is_none() {
            opts.push("--flat-playlist".into());
        }
        add_media_address(&mut opts, target, page_media)?;
        let output = run_process_cancellable(&self.yt_dlp(), &opts, None, 48 * 1024 * 1024, cancel)
            .await
            .map_err(|e| {
                if e.to_string().contains("已暂停") {
                    EngineError::msg("已取消解析。")
                } else {
                    e
                }
            })?;
        if output.trim().is_empty() {
            return Err(EngineError::msg("未找到可解析的媒体。"));
        }
        read_metadata(&output, target, page)
    }

    pub async fn get_magnet_files(
        &self,
        url: &str,
        cancel: CancellationToken,
    ) -> Result<MagnetCatalog> {
        shizhen_bt::get_magnet_files_with_proxy(url, self.proxy_url.as_deref(), cancel).await
    }

    pub fn load_torrent_file(path: &Path) -> Result<(MagnetCatalog, MagnetReference)> {
        MagnetCatalog::load_torrent_file(path)
    }

    pub fn prepare_magnet(job: &Job, catalog: &MagnetCatalog) -> Result<()> {
        shizhen_bt::prepare_magnet(job, catalog)
    }

    pub async fn download_magnet(
        &self,
        job: &Job,
        catalog: Option<&MagnetCatalog>,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<SavedFile> {
        shizhen_bt::download_magnet_with_config(
            job,
            catalog,
            self.proxy_url.as_deref(),
            self.limiter.clone(),
            progress,
            cancel,
        )
        .await
    }

    pub async fn download(
        &self,
        job: &Job,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        page_media: Option<&PageMedia>,
    ) -> Result<SavedFile> {
        self.download_cancellable(job, progress, page_media, CancellationToken::new())
            .await
    }

    pub async fn download_cancellable(
        &self,
        job: &Job,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        page_media: Option<&PageMedia>,
        cancel: CancellationToken,
    ) -> Result<SavedFile> {
        if cancel.is_cancelled() {
            return Err(EngineError::msg("已暂停下载。"));
        }
        if job.quality.effective_kind() == MediaKind::Magnet {
            return shizhen_bt::download_magnet_with_config(
                job,
                None,
                self.proxy_url.as_deref(),
                self.limiter.clone(),
                progress,
                cancel,
            )
            .await;
        }
        if job.quality.effective_kind() == MediaKind::Gallery {
            return self.share.download_gallery_cancellable(job, progress, cancel).await;
        }
        if job.quality.effective_kind() == MediaKind::File {
            let work = prepare_work_dir(job)?;
            return self
                .direct
                .download_cancellable(job, &work, self.direct_threads, progress, None, None, None, cancel)
                .await;
        }
        if !self.ready() {
            return Err(EngineError::msg("引擎文件不完整，请检查 engine 目录。"));
        }

        let work = prepare_work_dir(job)?;
        let from_share = !job.quality.share_key.is_empty();
        let from_page_hls = page_media.is_some_and(|m| m.kind == PageKind::Hls);
        let from_page_file = page_media.is_some_and(|m| m.kind == PageKind::File);

        let artifact = if from_page_hls {
            self.save_page_hls(job, &work, page_media.unwrap(), &*progress, cancel.clone())
                .await?
        } else if from_page_file {
            let pm = page_media.unwrap();
            let cookies = pm.reader.cookie_header(&pm.address).await;
            let ext = job
                .direct
                .as_ref()
                .map(|d| d.extension.as_str())
                .filter(|e| is_video(Path::new(&format!("x{e}"))))
                .unwrap_or(".mp4");
            let (p, _, _) = self
                .direct
                .download_to_work_file_cancellable(
                    job,
                    &work,
                    self.direct_threads,
                    progress.clone(),
                    Some(&pm.address),
                    pm.headers.as_ref(),
                    cookies.as_deref(),
                    &format!("clip.webfile{ext}"),
                    cancel.clone(),
                )
                .await?;
            p
        } else if from_share {
            self.share
                .save_media_cancellable(job, &work, &*progress, cancel.clone())
                .await?
        } else {
            self.download_with_engine(job, &work, page_media, &*progress, cancel.clone())
                .await?
        };

        if cancel.is_cancelled() {
            return Err(EngineError::msg("已暂停下载。"));
        }
        let is_aud = job.quality.effective_kind() == MediaKind::Audio;
        let mut file = validate_file(job, &artifact, is_aud)?;

        if is_aud {
            file = self
                .extract_audio(
                    job,
                    &file,
                    (from_share || from_page_file) && job.clip.is_some(),
                    &*progress,
                    cancel.clone(),
                )
                .await?;
        } else if job.quality.convert_from > 0 {
            file = self.reduce_video(job, &file, &*progress, cancel.clone()).await?;
        } else if (from_share || from_page_file) && job.clip.is_some() {
            file = self.trim_video(job, &file, &*progress, cancel.clone()).await?;
        }

        progress(Transfer {
            percent: 99.0,
            step: if is_aud { "正在校验音频" } else { "正在校验视频" }.to_string(),
            ..Default::default()
        });

        // Pure-Rust media verification via `shizhen-probe` (replaces 105 MB ffprobe.exe!).
        let video_error = |reason: &str| {
            let status = if shizhen_direct::output::keep_unverified_video(job, &file) {
                "已在任务临时目录保留待核查文件，重试时将重新下载。"
            } else {
                "无法暂存待核查文件，请检查目录权限和文件占用。"
            };
            EngineError::msg(format!("视频校验失败，{reason}{status}"))
        };
        let probed = match probe_file(&file) {
            Ok(p) => p,
            Err(e) if !is_aud => return Err(video_error(&e.to_string())),
            Err(_) => {
                clean_work_dir(job, true);
                return Err(EngineError::msg("音频校验失败，文件可能不完整。请重试。"));
            }
        };
        if is_aud {
            if !probed.has_audio {
                clean_work_dir(job, true);
                return Err(EngineError::msg("文件缺少音频轨道。"));
            }
        } else if !probed.has_video || probed.pixels <= 0 {
            return Err(video_error("未识别到有效的视频轨道或分辨率。"));
        } else if job.quality.separate_audio && !probed.has_audio {
            return Err(video_error("合并后的文件缺少音轨。"));
        }

        let is_bili = Url::parse(&job.source.url)
            .map(|u| urls::owner(&u) == Site::Bilibili)
            .unwrap_or(false);
        if !is_aud
            && job.quality.pixels > 0
            && !resolution_matches(probed.width, probed.height, probed.pixels, job.quality.pixels)
            && (job.source.from_page || from_share || is_bili)
        {
            clean_work_dir(job, true);
            return Err(EngineError::msg(format!(
                "视频实际为 {}p，与所选的 {}p 不一致。请重新解析后再试。",
                probed.pixels, job.quality.pixels
            )));
        }

        let companions = self.collect_companions(job, &work).await;
        let mut saved = commit_file(job, &file, &companions, None, false)?;
        saved.pixels = probed.pixels;
        saved.duration = probed.duration;
        Ok(saved)
    }

    async fn download_with_engine(
        &self,
        job: &Job,
        work: &Path,
        page_media: Option<&PageMedia>,
        progress: &(dyn Fn(Transfer) + Send + Sync),
        cancel: CancellationToken,
    ) -> Result<PathBuf> {
        let mut target = job.source.clone();
        let is_bili = !target.from_page
            && Url::parse(&target.url).is_ok_and(|u| urls::owner(&u) == Site::Bilibili);
        if is_bili {
            target = tokio::time::timeout(Duration::from_secs(30), self.share.bili_target(&target))
                .await
                .map_err(|_| EngineError::msg("B 站分享链接响应超时，请重试。"))??;
        }
        let page_cookies = match page_media {
            Some(m) => m.reader.netscape_cookies(&m.address).await,
            None => None,
        };
        let sources = if target.from_page {
            Vec::new()
        } else {
            self.effective_cookie_files()
        };
        let login = LoginCopy::new(&sources, &self.sessions, page_cookies.as_deref())?;
        let valid_sel = Regex::new(r"^[A-Za-z0-9_:.~+*/=\[\]-]{1,700}$").unwrap();
        if !valid_sel.is_match(&job.quality.selector) {
            return Err(EngineError::msg("画质信息无效，请重新解析。"));
        }

        let mut opts = self.common_yt_args(&target, login.path())?;
        let is_aud = job.quality.effective_kind() == MediaKind::Audio;
        let template = "download:SZ|%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|%(info.format_id)j|%(progress.fragment_index)s|%(progress.fragment_count)s";
        opts.extend([
            "--playlist-items".into(),
            job.source.item.map(|i| i.to_string()).unwrap_or_else(|| "1".into()),
            "--format".into(),
            job.quality.selector.clone(),
            "--paths".into(),
            work.to_string_lossy().replace('%', "%%"),
            "--output".into(),
            "clip.%(ext)s".into(),
            "--no-simulate".into(), "--no-mtime".into(), "--continue".into(), "--part".into(), "--no-overwrites".into(),
            "--concurrent-fragments".into(), "3".into(), "--fragment-retries".into(), "5".into(),
            "--abort-on-unavailable-fragments".into(),
            "--progress".into(), "--newline".into(), "--progress-delta".into(), "0.3".into(),
            "--print".into(), "before_dl:SZNUM|%(requested_formats.:.format_id)j".into(),
            "--progress-template".into(), template.into(),
            "--print".into(), "post_process:SZPOST|%(ext)s".into(),
            "--print".into(), "after_move:SZEND|%(filepath)j".into(),
        ]);
        if !is_aud {
            opts.push("--merge-output-format".into());
            opts.push(if job.quality.container == "MP4" { "mp4/mkv" } else { "mkv/mp4" }.into());
        }
        if let Some(ref clip) = job.clip
            && clip.is_valid()
        {
            let end = clip
                .end_seconds
                .map(|e| format!("{e:.3}"))
                .unwrap_or_else(|| "inf".into());
            opts.push("--download-sections".into());
            opts.push(format!("*{:.3}-{end}", clip.start_seconds));
        }
        if !is_aud && let Some(ref comp) = job.companions {
            let norm = comp.clone().normalize();
            let mut langs = Vec::new();
            if norm.subtitles != SubtitleMode::None {
                langs.push(norm.subtitle_langs);
                opts.push("--write-subs".into());
                if norm.include_auto_subs {
                    opts.push("--write-auto-subs".into());
                }
                if norm.subtitles == SubtitleMode::Embed {
                    opts.push("--embed-subs".into());
                } else {
                    opts.extend(["--convert-subs".into(), "srt".into()]);
                }
            }
            if norm.save_danmaku && is_bili {
                if !opts.iter().any(|o| o == "--write-subs") {
                    opts.push("--write-subs".into());
                }
                langs.push("danmaku".into());
            }
            if !langs.is_empty() {
                opts.extend(["--sub-langs".into(), langs.join(",")]);
            }
        }
        let limit_kbps = self.limiter.limit_kbps();
        if limit_kbps > 0 {
            let active = self.active_downloads.load(Ordering::Relaxed).max(1) as u64;
            let per_job = (limit_kbps / active).max(32);
            opts.push("--limit-rate".into());
            opts.push(format!("{per_job}K"));
        }
        add_media_address(&mut opts, &target, page_media)?;

        let mut reader = ProgressState::new(job.quality.bytes);
        let mut cb = |line: &str| {
            if let Some(t) = reader.accept(line) {
                progress(t);
            }
        };
        run_process_cancellable(&self.yt_dlp(), &opts, Some(&mut cb), 48 * 1024 * 1024, cancel).await?;
        Ok(PathBuf::from(reader.file_path))
    }

    async fn save_page_hls(
        &self,
        job: &Job,
        work: &Path,
        media: &PageMedia,
        progress: &(dyn Fn(Transfer) + Send + Sync),
        cancel: CancellationToken,
    ) -> Result<PathBuf> {
        let master = match &media.manifest {
            Some(m) => m.clone(),
            None => media.get_hls(&media.address).await?,
        };
        let selected = if job.quality.effective_kind() == MediaKind::Audio && master.is_master() {
            master
                .variants
                .iter()
                .find(|v| v.audio.is_some())
                .or_else(|| master.variants.last())
                .cloned()
        } else {
            master
                .variants
                .iter()
                .find(|v| {
                    v.pixels() == job.quality.pixels
                        && (v.pixels() > 0 || ((v.bitrate + 500) / 1000) as i32 == job.quality.kbps)
                })
                .cloned()
        };
        if (master.is_master() && selected.is_none()) || (!master.is_master() && job.quality.separate_audio) {
            return Err(EngineError::msg("此网页的可用画质已变化，请重新识别。"));
        }
        let video = match &selected {
            Some(v) => media.get_hls(&v.url).await?,
            None => master.clone(),
        };
        let audio = match selected.as_ref().and_then(|v| v.audio.as_ref()) {
            Some(u) => Some(media.get_hls(u).await?),
            None => None,
        };
        if video.is_master() || audio.as_ref().is_some_and(|a| a.is_master()) {
            return Err(EngineError::msg("此视频使用多层播放清单。请选择播放器里正在播放的具体画质。"));
        }
        let (v_pieces, v_first) = select_clip_pieces(&video, job.clip.as_ref())?;
        let a_sel = match &audio {
            Some(a) => Some(select_clip_pieces(a, job.clip.as_ref())?),
            None => None,
        };
        let total_pieces = v_pieces.len() + a_sel.as_ref().map(|(p, _)| p.len()).unwrap_or(0);
        let mut completed = 0usize;
        let mut bytes = 0u64;
        let mut received = 0u64;
        let timer = Instant::now();
        let mut key_cache = HashMap::new();

        let picture = fetch_hls_track(
            &*media.reader,
            &v_pieces,
            v_first,
            work,
            false,
            total_pieces,
            job.quality.bytes,
            &mut completed,
            &mut bytes,
            &mut received,
            timer,
            &mut key_cache,
            &self.limiter,
            &cancel,
            progress,
        )
        .await?;
        let sound = match a_sel {
            Some((a_pieces, a_first)) => Some(
                fetch_hls_track(
                    &*media.reader,
                    &a_pieces,
                    a_first,
                    work,
                    true,
                    total_pieces,
                    job.quality.bytes,
                    &mut completed,
                    &mut bytes,
                    &mut received,
                    timer,
                    &mut key_cache,
                    &self.limiter,
                    &cancel,
                    progress,
                )
                .await?,
            ),
            None => None,
        };

        progress(Transfer {
            percent: 99.0,
            bytes,
            total: bytes,
            step: "正在合并网页视频".into(),
            ..Default::default()
        });
        let output = work.join("clip.web.mp4");
        let _ = fs::remove_file(&output);
        let mut args: Vec<String> = vec![
            "-hide_banner", "-nostdin", "-loglevel", "error", "-n",
            "-protocol_whitelist", "file", "-f", &picture.track_type, "-i",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        args.push(picture.path.to_string_lossy().into_owned());
        if let Some(ref snd) = sound {
            args.extend([
                "-protocol_whitelist".into(), "file".into(), "-f".into(), snd.track_type.clone(),
                "-i".into(), snd.path.to_string_lossy().into_owned(),
            ]);
        }
        if let Some(ref clip) = job.clip
            && clip.is_valid()
        {
            let rel_start = (clip.start_seconds - picture.offset_seconds).max(0.0);
            if rel_start > 0.05 {
                args.extend(["-ss".into(), format!("{rel_start:.3}")]);
            }
            if let Some(end_sec) = clip.end_seconds {
                args.extend(["-t".into(), format!("{:.3}", (end_sec - clip.start_seconds).max(0.2))]);
            }
            args.extend(["-avoid_negative_ts".into(), "make_zero".into()]);
        }
        args.extend([
            "-map".into(), "0:V:0".into(),
            "-map".into(), if sound.is_some() { "1:a:0" } else { "0:a:0?" }.into(),
            "-c".into(), "copy".into(), "-movflags".into(), "+faststart".into(),
            output.to_string_lossy().into_owned(),
        ]);
        if let Err(e) = run_process_cancellable(&self.ffmpeg(), &args, None, 1024 * 1024, cancel).await {
            if !e.to_string().contains("已暂停") {
                clean_work_dir(job, true);
            }
            return Err(if e.to_string().contains("空间不足") || e.to_string().contains("已暂停") {
                e
            } else {
                EngineError::msg("分段合并失败或时长不符。请确认网页能完整播放，或尝试其他画质。")
            });
        }
        if video.duration > 0.0 && job.clip.is_none() {
            let p = probe_file(&output).map_err(|_| {
                clean_work_dir(job, true);
                EngineError::msg("保存视频的时长与播放清单不符。")
            })?;
            if (p.duration_seconds - video.duration).abs() > (video.duration * 0.03).max(2.0) {
                clean_work_dir(job, true);
                return Err(EngineError::msg("保存视频的时长与播放清单不符。"));
            }
        }
        Ok(output)
    }

    async fn extract_audio(
        &self,
        job: &Job,
        input: &Path,
        apply_clip: bool,
        progress: &(dyn Fn(Transfer) + Send + Sync),
        cancel: CancellationToken,
    ) -> Result<PathBuf> {
        let fmt = job.quality.audio_format.as_str();
        if (fmt.is_empty() || fmt == "original") && is_audio(input) && !apply_clip {
            return validate_file(job, input, false);
        }
        let work = work_dir(job);
        let probed_codec = probe_file(input).map(|p| p.audio_codec).unwrap_or_default();
        let (ext, codec_args, step): (&str, Vec<&str>, &str) = match fmt {
            "mp3" => (".mp3", vec!["-c:a", "libmp3lame", "-q:a", "2", "-id3v2_version", "3"], "正在转换为 MP3 音频"),
            "flac" => (".flac", vec!["-c:a", "flac"], "正在封装为 FLAC 音频"),
            "m4a" => (
                ".m4a",
                if probed_codec == "aac" {
                    vec!["-c:a", "copy", "-movflags", "+faststart"]
                } else {
                    vec!["-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"]
                },
                "正在提取 M4A 音频",
            ),
            _ => match probed_codec.as_str() {
                "aac" | "alac" => (".m4a", vec!["-c:a", "copy", "-movflags", "+faststart"], "正在提取原音轨"),
                "opus" => (".opus", vec!["-c:a", "copy"], "正在提取原音轨"),
                "vorbis" => (".ogg", vec!["-c:a", "copy"], "正在提取原音轨"),
                "mp3" => (".mp3", vec!["-c:a", "copy"], "正在提取原音轨"),
                "flac" => (".flac", vec!["-c:a", "copy"], "正在提取原音轨"),
                _ => (".m4a", vec!["-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"], "正在提取原音轨"),
            },
        };
        progress(Transfer { percent: 99.0, step: step.into(), ..Default::default() });
        let output = work.join(format!("clip.audio{ext}"));
        let _ = fs::remove_file(&output);
        let mut args: Vec<String> = vec![
            "-hide_banner".into(), "-nostdin".into(), "-loglevel".into(), "error".into(), "-n".into(),
            "-protocol_whitelist".into(), "file".into(), "-i".into(), input.to_string_lossy().into_owned(),
        ];
        if apply_clip {
            add_clip_args(&mut args, job.clip.as_ref());
        }
        args.extend(["-vn".into(), "-map".into(), "0:a:0".into()]);
        args.extend(codec_args.into_iter().map(String::from));
        args.extend([
            "-metadata".into(),
            format!("title={}", display::clean(&job.title, 180)),
            output.to_string_lossy().into_owned(),
        ]);
        run_process_cancellable(&self.ffmpeg(), &args, None, 1024 * 1024, cancel)
            .await
            .map_err(|e| if e.to_string().contains("空间不足") || e.to_string().contains("已暂停") { e } else { EngineError::msg("音频提取失败。请确认源媒体包含音轨并检查磁盘空间。") })?;
        validate_file(job, &output, false)
    }

    async fn reduce_video(
        &self,
        job: &Job,
        input: &Path,
        progress: &(dyn Fn(Transfer) + Send + Sync),
        cancel: CancellationToken,
    ) -> Result<PathBuf> {
        let edge = job.quality.pixels;
        if job.quality.share_key.is_empty()
            || !matches!(edge, 1080 | 720 | 480 | 360)
            || edge >= job.quality.convert_from
        {
            return Err(EngineError::msg("转码参数无效，请重新选择清晰度。"));
        }
        let path = work_dir(job).join("clip.reduced.mp4");
        let _ = fs::remove_file(&path);
        let filter = format!("scale=w='if(lt(iw,ih),min(iw,{edge}),-2)':h='if(lt(iw,ih),-2,min(ih,{edge}))'");
        progress(Transfer { percent: 99.0, step: format!("正在本机转码为 {edge}p"), ..Default::default() });
        let mut args: Vec<String> = vec![
            "-hide_banner".into(), "-nostdin".into(), "-loglevel".into(), "error".into(), "-n".into(),
            "-protocol_whitelist".into(), "file".into(), "-f".into(), "mov".into(),
            "-i".into(), input.to_string_lossy().into_owned(),
        ];
        add_clip_args(&mut args, job.clip.as_ref());
        args.extend([
            "-map".into(), "0:V:0".into(), "-map".into(), "0:a:0?".into(),
            "-vf".into(), filter, "-c:v".into(), "libx264".into(), "-preset".into(), "veryfast".into(),
            "-crf".into(), "23".into(), "-pix_fmt".into(), "yuv420p".into(), "-threads".into(), "2".into(),
            "-c:a".into(), "copy".into(), "-movflags".into(), "+faststart".into(),
            path.to_string_lossy().into_owned(),
        ]);
        run_process_cancellable(&self.ffmpeg(), &args, None, 1024 * 1024, cancel)
            .await
            .map_err(|e| if e.to_string().contains("空间不足") || e.to_string().contains("已暂停") { e } else { EngineError::msg("本地转码失败。请检查磁盘空间或重新添加视频并选择原始画质。") })?;
        validate_file(job, &path, false)
    }

    async fn trim_video(
        &self,
        job: &Job,
        input: &Path,
        progress: &(dyn Fn(Transfer) + Send + Sync),
        cancel: CancellationToken,
    ) -> Result<PathBuf> {
        let Some(ref clip) = job.clip else {
            return Ok(input.to_path_buf());
        };
        if !clip.is_valid() {
            return Ok(input.to_path_buf());
        }
        let path = work_dir(job).join("clip.trimmed.mp4");
        let _ = fs::remove_file(&path);
        progress(Transfer { percent: 99.0, step: "正在截取视频片段".into(), ..Default::default() });
        let mut args: Vec<String> = vec![
            "-hide_banner".into(), "-nostdin".into(), "-loglevel".into(), "error".into(), "-n".into(),
            "-protocol_whitelist".into(), "file".into(), "-i".into(), input.to_string_lossy().into_owned(),
        ];
        add_clip_args(&mut args, Some(clip));
        args.extend([
            "-map".into(), "0:V:0".into(), "-map".into(), "0:a:0?".into(),
            "-c".into(), "copy".into(), "-avoid_negative_ts".into(), "make_zero".into(),
            "-movflags".into(), "+faststart".into(), path.to_string_lossy().into_owned(),
        ]);
        run_process_cancellable(&self.ffmpeg(), &args, None, 1024 * 1024, cancel)
            .await
            .map_err(|e| if e.to_string().contains("空间不足") || e.to_string().contains("已暂停") { e } else { EngineError::msg("截取视频片段失败，请检查起止时间是否超出视频长度。") })?;
        validate_file(job, &path, true)
    }

    async fn collect_companions(&self, job: &Job, work: &Path) -> Vec<(PathBuf, String)> {
        let mut list = Vec::new();
        let Some(ref comp) = job.companions else {
            return list;
        };
        if !comp.has_any() {
            return list;
        }
        if (comp.subtitles == SubtitleMode::External || comp.save_danmaku)
            && let Ok(entries) = fs::read_dir(work)
        {
            for entry in entries.flatten() {
                let p = entry.path();
                if is_symlink(&p) || !p.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                let ext = p.extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e.to_ascii_lowercase())).unwrap_or_default();
                if matches!(ext.as_str(), ".srt" | ".ass" | ".vtt") && name.to_ascii_lowercase().starts_with("clip.") {
                    list.push((p, name[4..].to_string()));
                } else if ext == ".xml" && comp.save_danmaku && name.to_ascii_lowercase().contains("danmaku") {
                    list.push((p.clone(), ".danmaku.xml".to_string()));
                    let ass_path = work.join("clip.danmaku.ass");
                    if convert_xml_file_to_ass(&p, &ass_path) {
                        list.push((ass_path, ".danmaku.ass".to_string()));
                    }
                }
            }
        }
        if comp.save_cover
            && let Some(thumb_link) = check_http_url(&job.thumbnail)
            && let (Ok(origin), Ok(mut thumb_uri)) = (Url::parse(&job.source.url), Url::parse(&thumb_link))
        {
            // Bilibili & some CDNs return `http://` cover URLs on `https://` pages; upgrade to https
            if origin.scheme() == "https" && thumb_uri.scheme() == "http" {
                let _ = thumb_uri.set_scheme("https");
            }
            if accepts_url(&origin, &thumb_uri)
                && let Ok(Ok(resp)) = tokio::time::timeout(
                    Duration::from_secs(15),
                    self.direct
                        .http()
                        .get(thumb_uri)
                        .header("User-Agent", "Shizhen/2.0")
                        .send(),
                )
                .await
                && resp.status().is_success()
                && resp.content_length().is_none_or(|l| l <= 16_777_216)
                && let Ok(bytes) = resp.bytes().await
                && bytes.len() <= 16_777_216
                && let Some(ext) = detect_image_extension(&bytes)
            {
                let cover_path = work.join(format!("clip.cover{ext}"));
                if fs::write(&cover_path, &bytes).is_ok() {
                    list.push((cover_path, ext.to_string()));
                }
            }
        }
        list
    }
}

/// Tolerant video resolution match: allows cinema widescreen (e.g. 1920x804 for 1080p,
/// 3840x1608 for 4K) and minor SAR/crop rounding while still catching genuine resolution downgrades.
fn resolution_matches(width: u32, height: u32, pixels: i32, expected_pixels: i32) -> bool {
    if expected_pixels <= 0 || pixels == expected_pixels {
        return true;
    }
    let tol = (expected_pixels / 16).max(16);
    if (pixels - expected_pixels).abs() <= tol {
        return true;
    }
    let long_edge = width.max(height) as i32;
    let expected_16_9_long = (expected_pixels * 16 + 4) / 9;
    if long_edge > 0
        && pixels >= expected_pixels / 3
        && (long_edge - expected_16_9_long).abs() <= (expected_16_9_long / 8).max(32)
    {
        return true;
    }
    false
}

fn add_clip_args(args: &mut Vec<String>, clip: Option<&ClipRange>) {
    let Some(c) = clip.filter(|c| c.is_valid()) else {
        return;
    };
    if c.start_seconds > 0.0 {
        args.extend(["-ss".into(), format!("{:.3}", c.start_seconds)]);
    }
    if let Some(end) = c.end_seconds {
        args.extend(["-t".into(), format!("{:.3}", (end - c.start_seconds).max(0.2))]);
    }
}

fn add_media_address(opts: &mut Vec<String>, target: &Target, page_media: Option<&PageMedia>) -> Result<()> {
    if !target.from_page {
        opts.extend(["--".into(), target.url.clone()]);
        return Ok(());
    }
    let media = page_media.ok_or_else(|| EngineError::msg("网页会话已结束。请重新识别原网页并选择视频。"))?;
    let origin = Url::parse(&target.url).map_err(|_| EngineError::msg("无效的网页地址。"))?;
    let referer = media
        .headers
        .as_ref()
        .and_then(|h| h.get("Referer").cloned())
        .unwrap_or_else(|| format!("{}://{}/", origin.scheme(), origin.host_str().unwrap_or_default()));
    opts.extend(["--referer".into(), referer]);
    if let Some(ua) = media.headers.as_ref().and_then(|h| h.get("User-Agent")) {
        opts.extend(["--user-agent".into(), ua.clone()]);
    }
    opts.extend(["--".into(), media.address.to_string()]);
    Ok(())
}

struct LoginCopy {
    path: Option<PathBuf>,
}

impl LoginCopy {
    fn new(sources: &[String], sessions_dir: &Path, raw_content: Option<&str>) -> Result<Self> {
        if let Some(raw) = raw_content {
            if raw.is_empty() || raw.len() > cookies::MAX_COOKIE_BYTES as usize {
                return Ok(Self { path: None });
            }
            fs::create_dir_all(sessions_dir).map_err(|_| EngineError::msg("无法创建临时会话目录。"))?;
            let p = sessions_dir.join(format!("login-{}.tmp", Uuid::new_v4().simple()));
            fs::write(&p, raw).map_err(|_| EngineError::msg("无法写入临时登录文件。"))?;
            return Ok(Self { path: Some(p) });
        }
        let active: Vec<String> = sources
            .iter()
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .collect();
        if active.is_empty() {
            return Ok(Self { path: None });
        }
        fs::create_dir_all(sessions_dir).map_err(|_| EngineError::msg("无法创建临时会话目录。"))?;
        let p = sessions_dir.join(format!("login-{}.tmp", Uuid::new_v4().simple()));
        if active.len() == 1 {
            VideoEngine::check_cookie_file(Path::new(&active[0]))?;
            fs::copy(&active[0], &p).map_err(|_| EngineError::msg("无法复制登录文件。"))?;
        } else {
            let merged = cookies::merge_cookie_files(&active)?;
            fs::write(&p, merged).map_err(|_| EngineError::msg("无法写入合并后的临时登录文件。"))?;
        }
        Ok(Self { path: Some(p) })
    }

    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

impl Drop for LoginCopy {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            let _ = fs::remove_file(p);
        }
    }
}

struct ProgressState {
    expected_size: u64,
    stream_count: usize,
    finished: usize,
    done: u64,
    last: f64,
    file_path: String,
}

impl ProgressState {
    fn new(expected_size: u64) -> Self {
        Self {
            expected_size,
            stream_count: 1,
            finished: 0,
            done: 0,
            last: 0.0,
            file_path: String::new(),
        }
    }

    fn accept(&mut self, line: &str) -> Option<Transfer> {
        if let Some(rest) = line.strip_prefix("SZEND|") {
            if let Ok(path) = serde_json::from_str::<String>(rest) {
                self.file_path = path;
            }
            return None;
        }
        if let Some(rest) = line.strip_prefix("SZNUM|") {
            if let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(rest) {
                self.stream_count = arr.len().max(1);
            }
            return None;
        }
        if line.starts_with("SZPOST|") {
            return Some(Transfer {
                percent: 99.0,
                step: "正在整理文件".into(),
                ..Default::default()
            });
        }
        let rest = line.strip_prefix("SZ|")?;
        let p: Vec<&str> = rest.split('|').collect();
        if p.len() < 9 {
            return None;
        }
        let num = |s: &str| s.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0).unwrap_or(0.0);
        let size = num(p[1]) as u64;
        let mut total = num(p[2]) as u64;
        if total == 0 {
            total = num(p[3]) as u64;
        }
        let speed = num(p[4]);
        let eta = num(p[5]) as u64;
        let finished = p[0] == "finished";
        let fraction = if finished {
            1.0
        } else if total > 0 {
            size as f64 / total as f64
        } else if num(p[8]) > 0.0 {
            num(p[7]) / num(p[8])
        } else {
            0.0
        };
        let bytes = self.done + size;
        let mut combined = if self.stream_count > 1 { self.expected_size } else { total };
        if combined == 0 && self.finished + 1 == self.stream_count && total > 0 {
            combined = total + self.done;
        }
        let mut ratio = if combined > 0 && self.stream_count > 1 {
            bytes as f64 / combined as f64
        } else {
            (self.finished as f64 + fraction) / self.stream_count as f64
        };
        if finished {
            self.done = bytes;
            self.finished += 1;
            if self.finished >= self.stream_count {
                ratio = 1.0;
            }
        }
        self.last = (ratio * 100.0).clamp(self.last, 99.0);
        let step = if self.finished >= self.stream_count {
            if self.stream_count > 1 { "正在合并音视频" } else { "正在整理文件" }.to_string()
        } else {
            String::new()
        };
        Some(Transfer {
            percent: self.last,
            bytes,
            total: combined,
            speed,
            eta,
            step,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_check_allows_widescreen_and_rejects_downgrade() {
        assert!(resolution_matches(1920, 1080, 1080, 1080));
        assert!(resolution_matches(1920, 804, 804, 1080)); // 2.39:1 cinema 1080p
        assert!(resolution_matches(3840, 1608, 1608, 2160)); // 2.39:1 cinema 4K
        assert!(resolution_matches(1280, 536, 536, 720)); // widescreen 720p
        assert!(!resolution_matches(640, 360, 360, 1080)); // genuine downgrade to 360p
        assert!(!resolution_matches(1280, 720, 720, 1080)); // genuine downgrade to 720p
    }
}
