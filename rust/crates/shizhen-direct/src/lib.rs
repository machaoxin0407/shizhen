pub mod output;
pub mod throttle;

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use regex::Regex;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, COOKIE, ETAG, HeaderMap, HeaderName, HeaderValue, LAST_MODIFIED, LOCATION, RANGE, REFERER, USER_AGENT};
use reqwest::{Client, Method, Response, StatusCode};
use serde::{Deserialize, Serialize};
use shizhen_model::{DirectMeta, EngineError, Job, MediaKind, ProbeResult, Quality, Result, SavedFile, Target, Transfer, display};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};

use crate::output::{commit_file, file_title};
use crate::throttle::{BandwidthLimiter, build_http_client};

const MIN_PARALLEL_BYTES: u64 = 512 * 1024;
const SINGLE_RESTART_LIMIT: u64 = 2 * 1024 * 1024;

enum ParallelOutcome {
    Complete,
    RestartSingle,
}
const MIN_STEAL_BYTES: u64 = 256 * 1024;
const MAX_WRITE_SLICE: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 8;
const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const DIRECT_EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".tgz", ".bz2", ".xz", ".zst",
    ".exe", ".msi", ".iso", ".dmg", ".pkg", ".apk", ".ipa", ".deb", ".rpm", ".appimage",
    ".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".epub", ".mobi",
    ".bin", ".whl", ".jar", ".nupkg", ".cab", ".img", ".csv", ".ttf", ".otf", ".woff2", ".wasm",
];

/// SSRF and scheme guard matching `PageMedia.Accepts` in C#.
pub fn accepts_url(origin: &Url, address: &Url) -> bool {
    let scheme = address.scheme();
    if scheme != "https" && scheme != "http" {
        return false;
    }
    if !address.username().is_empty() || address.password().is_some() || address.as_str().len() > 16384 {
        return false;
    }
    if origin.scheme() == "https" && scheme != "https" {
        return false;
    }
    let origin_loopback = is_loopback_host(origin);
    let addr_loopback = is_loopback_host(address);
    if origin_loopback && addr_loopback {
        return true;
    }
    if addr_loopback {
        return false;
    }
    match address.host() {
        Some(Host::Domain(d)) => {
            let h = d.trim_end_matches('.').to_ascii_lowercase();
            h.contains('.') && !h.ends_with(".local") && !h.ends_with(".localhost")
        }
        Some(Host::Ipv4(v4)) => {
            let o = v4.octets();
            o[0] != 0
                && o[0] != 10
                && o[0] != 127
                && o[0] < 224
                && !(o[0] == 169 && o[1] == 254)
                && !(o[0] == 172 && (16..32).contains(&o[1]))
                && !(o[0] == 192 && o[1] == 168)
                && !(o[0] == 100 && (64..128).contains(&o[1]))
        }
        Some(Host::Ipv6(v6)) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return accepts_url(
                    origin,
                    &Url::parse(&format!("{}://{}/", scheme, v4)).unwrap(),
                );
            }
            let b = v6.octets();
            (b[0] & 0xe0) == 0x20 && !v6.is_loopback() && !v6.is_unicast_link_local()
        }
        None => false,
    }
}

pub fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(v4)) => v4.is_loopback(),
        Some(Host::Ipv6(v6)) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
        None => false,
    }
}

pub fn is_ip_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
}

pub fn is_likely_direct_url(url: &Url) -> bool {
    let lower = url.path().to_ascii_lowercase();
    DIRECT_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

#[derive(Debug, Clone)]
struct ProbeHeaders {
    final_uri: Url,
    content_length: u64,
    supports_range: bool,
    file_name: String,
    extension: String,
    mime_type: String,
    etag: String,
    last_modified: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DirectCheckpoint {
    total_length: u64,
    etag: String,
    last_modified: String,
    chunks: Vec<ChunkState>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChunkState {
    start: u64,
    end: u64,
    written: u64,
}

#[derive(Clone)]
pub struct DirectClient {
    http: Client,
    limiter: BandwidthLimiter,
}

impl DirectClient {
    pub fn new() -> Self {
        Self::with_config(None, BandwidthLimiter::unlimited())
    }

    pub fn with_config(proxy_url: Option<&str>, limiter: BandwidthLimiter) -> Self {
        let http = build_http_client(
            proxy_url,
            Duration::from_secs(15),
            None,
            reqwest::redirect::Policy::none(),
            None,
        );
        Self { http, limiter }
    }

    pub fn http(&self) -> &Client {
        &self.http
    }

    pub fn limiter(&self) -> &BandwidthLimiter {
        &self.limiter
    }

    fn build_headers(
        extra: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        referer: Option<&str>,
        range: Option<(u64, Option<u64>)>,
    ) -> HeaderMap {
        let mut map = HeaderMap::new();
        let mut ua = DEFAULT_UA.to_string();
        if let Some(hdrs) = extra {
            for (k, v) in hdrs {
                if k.eq_ignore_ascii_case("user-agent") {
                    ua = v.clone();
                } else if k.eq_ignore_ascii_case("referer") {
                    if let Ok(hv) = HeaderValue::from_str(v) {
                        map.insert(REFERER, hv);
                    }
                } else if (k.eq_ignore_ascii_case("origin") || k.to_ascii_lowercase().starts_with("x-"))
                    && let (Ok(hn), Ok(hv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v))
                {
                    map.insert(hn, hv);
                }
            }
        }
        if !map.contains_key(REFERER)
            && let Some(r) = referer
            && !r.trim().is_empty()
            && let Ok(hv) = HeaderValue::from_str(r)
        {
            map.insert(REFERER, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&ua) {
            map.insert(USER_AGENT, hv);
        }
        map.insert(ACCEPT, HeaderValue::from_static("*/*"));
        map.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        if let Some(c) = cookies
            && !c.trim().is_empty()
            && let Ok(hv) = HeaderValue::from_str(c)
        {
            map.insert(COOKIE, hv);
        }
        if let Some((from, to)) = range {
            let spec = match to {
                Some(end) => format!("bytes={from}-{end}"),
                None => format!("bytes={from}-"),
            };
            if let Ok(hv) = HeaderValue::from_str(&spec) {
                map.insert(RANGE, hv);
            }
        }
        map
    }

    async fn send_with_redirects(
        &self,
        method: Method,
        origin: &Url,
        start_uri: &Url,
        range: Option<(u64, Option<u64>)>,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        referer: Option<&str>,
    ) -> Result<(Response, Url)> {
        let mut current = start_uri.clone();
        for _ in 0..=MAX_REDIRECTS {
            if !accepts_url(origin, &current) {
                return Err(EngineError::msg("直链地址不受支持或指向了受限制的网络位置。"));
            }
            let hdrs = Self::build_headers(headers, cookies, referer, range);
            let resp = self
                .http
                .request(method.clone(), current.clone())
                .headers(hdrs)
                .send()
                .await
                .map_err(|_| EngineError::msg("站点连接失败或文件传输中断，请检查网络后重试。"))?;
            if matches!(
                resp.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) && let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok())
            {
                let next = current
                    .join(loc)
                    .map_err(|_| EngineError::msg("文件链接跳转到了不受支持的地址。"))?;
                if !accepts_url(origin, &next) {
                    return Err(EngineError::msg("文件链接跳转到了不受支持的地址。"));
                }
                current = next;
                continue;
            }
            return Ok((resp, current));
        }
        Err(EngineError::msg("文件链接重定向次数过多。"))
    }

    pub async fn try_probe(
        &self,
        target: &Target,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        referer: Option<&str>,
        require_accept: bool,
    ) -> Result<Option<ProbeResult>> {
        let uri = Url::parse(&target.url).map_err(|_| EngineError::msg("请输入有效的 HTTP 或 HTTPS 链接。"))?;
        let Some(info) = self
            .probe_headers(&uri, &uri, headers, cookies, referer, require_accept)
            .await?
        else {
            return Ok(None);
        };
        let stem = if !info.extension.is_empty()
            && info
                .file_name
                .to_ascii_lowercase()
                .ends_with(&info.extension)
        {
            &info.file_name[..info.file_name.len() - info.extension.len()]
        } else {
            &info.file_name
        };
        let title = file_title(
            if stem.trim().is_empty() {
                info.final_uri.host_str().unwrap_or("文件")
            } else {
                stem
            },
            110,
        );
        let ext_label = info.extension.trim_start_matches('.').to_ascii_uppercase();
        let container = if ext_label.is_empty() {
            "文件".to_string()
        } else {
            ext_label
        };
        let quality = Quality {
            selector: "direct".to_string(),
            pixels: 0,
            resolution: String::new(),
            container,
            bytes: info.content_length,
            estimated: false,
            fps: 0,
            separate_audio: false,
            codec: if info.supports_range {
                "支持多线程续传".to_string()
            } else {
                "单线程下载".to_string()
            },
            share_key: String::new(),
            convert_from: 0,
            kbps: 0,
            kind: MediaKind::File,
            audio_format: String::new(),
        };
        let meta = DirectMeta {
            file_name: info.file_name,
            extension: info.extension,
            mime_type: info.mime_type,
            supports_range: info.supports_range,
            content_length: info.content_length,
            referer: referer.unwrap_or_default().to_string(),
        };
        Ok(Some(ProbeResult {
            title,
            author: info.final_uri.host_str().unwrap_or_default().to_string(),
            duration: String::new(),
            thumbnail: String::new(),
            formats: vec![quality],
            entries: vec![],
            has_more: false,
            duration_seconds: 0.0,
            has_subtitles: false,
            subtitle_tracks: vec![],
            has_danmaku: false,
            direct: Some(meta),
            gallery_items: None,
            gallery_music_url: None,
        }))
    }

    async fn probe_headers(
        &self,
        origin: &Url,
        url: &Url,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        referer: Option<&str>,
        require_accept: bool,
    ) -> Result<Option<ProbeHeaders>> {
        let (mut resp, mut final_uri) = self
            .send_with_redirects(Method::HEAD, origin, url, None, headers, cookies, referer)
            .await?;
        let head_len = header_u64(resp.headers(), CONTENT_LENGTH).unwrap_or(0);
        if !resp.status().is_success() || head_len == 0 {
            let (r2, u2) = self
                .send_with_redirects(Method::GET, origin, url, Some((0, Some(0))), headers, cookies, referer)
                .await?;
            if r2.status() == StatusCode::RANGE_NOT_SATISFIABLE {
                let (r3, u3) = self
                    .send_with_redirects(Method::GET, origin, url, None, headers, cookies, referer)
                    .await?;
                resp = r3;
                final_uri = u3;
            } else {
                resp = r2;
                final_uri = u2;
            }
        }
        if !resp.status().is_success() {
            if require_accept {
                return Err(http_status_error(resp.status()));
            }
            return Ok(None);
        }
        let mime = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let disp = resp
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let is_attachment = disp.to_ascii_lowercase().starts_with("attachment");
        if !require_accept && !is_attachment && (mime == "text/html" || mime == "application/xhtml+xml") {
            return Ok(None);
        }
        let cr_total = parse_content_range(resp.headers()).and_then(|(_, _, total)| total);
        let content_length = cr_total
            .or_else(|| {
                if resp.status() == StatusCode::OK {
                    header_u64(resp.headers(), CONTENT_LENGTH)
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let supports_range = resp.status() == StatusCode::PARTIAL_CONTENT
            || resp
                .headers()
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.to_ascii_lowercase().contains("bytes"));
        let mut raw_name = extract_filename(disp, &final_uri);
        let raw_ext = Path::new(&raw_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        let ext = normalize_extension(&raw_ext, &mime);
        if raw_name.is_empty() {
            raw_name = format!("download{ext}");
        } else if raw_ext.is_empty() && !ext.is_empty() {
            raw_name.push_str(&ext);
        }
        if !require_accept && !is_attachment && mime.starts_with("text/") && !DIRECT_EXTENSIONS.contains(&ext.as_str()) {
            return Ok(None);
        }
        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let last_modified = resp
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        Ok(Some(ProbeHeaders {
            final_uri,
            content_length,
            supports_range,
            file_name: raw_name,
            extension: ext,
            mime_type: mime,
            etag,
            last_modified,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download(
        &self,
        job: &Job,
        work: &Path,
        threads: usize,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        media_override: Option<&Url>,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
    ) -> Result<SavedFile> {
        self.download_cancellable(
            job,
            work,
            threads,
            progress,
            media_override,
            headers,
            cookies,
            CancellationToken::new(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_cancellable(
        &self,
        job: &Job,
        work: &Path,
        threads: usize,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        media_override: Option<&Url>,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        cancel: CancellationToken,
    ) -> Result<SavedFile> {
        let (bin_path, ext, total) = self
            .download_to_work_file_cancellable(
                job,
                work,
                threads,
                progress.clone(),
                media_override,
                headers,
                cookies,
                "clip.direct.bin",
                cancel,
            )
            .await?;
        progress(Transfer {
            percent: 99.5,
            bytes: total,
            total,
            step: "正在保存文件".to_string(),
            ..Default::default()
        });
        commit_file(job, &bin_path, &[], Some(&ext), true)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_to_work_file(
        &self,
        job: &Job,
        work: &Path,
        threads: usize,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        media_override: Option<&Url>,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        file_name: &str,
    ) -> Result<(PathBuf, String, u64)> {
        self.download_to_work_file_cancellable(
            job,
            work,
            threads,
            progress,
            media_override,
            headers,
            cookies,
            file_name,
            CancellationToken::new(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download_to_work_file_cancellable(
        &self,
        job: &Job,
        work: &Path,
        threads: usize,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        media_override: Option<&Url>,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        file_name: &str,
        cancel: CancellationToken,
    ) -> Result<(PathBuf, String, u64)> {
        if cancel.is_cancelled() {
            return Err(EngineError::msg("已暂停下载。"));
        }
        let origin = Url::parse(&job.source.url).map_err(|_| EngineError::msg("无效的链接。"))?;
        let download_url = media_override.unwrap_or(&origin);
        let referer = job
            .direct
            .as_ref()
            .filter(|d| !d.referer.is_empty())
            .map(|d| d.referer.clone())
            .or_else(|| {
                media_override.map(|_| {
                    format!(
                        "{}://{}{}/",
                        origin.scheme(),
                        origin.host_str().unwrap_or_default(),
                        origin.port().map(|p| format!(":{p}")).unwrap_or_default()
                    )
                })
            });
        let probed = self
            .probe_headers(&origin, download_url, headers, cookies, referer.as_deref(), true)
            .await?
            .ok_or_else(|| EngineError::msg("未能读取目标文件信息。请检查链接是否有效。"))?;
        let ext = job
            .direct
            .as_ref()
            .map(|d| d.extension.as_str())
            .filter(|e| is_safe_extension(e))
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_else(|| probed.extension.clone());

        let bin_path = work.join(file_name);
        let state_path = work.join(format!("{file_name}.state.json"));
        let workers = threads.clamp(1, 8);
        let use_parallel = probed.supports_range && probed.content_length >= MIN_PARALLEL_BYTES && workers > 1;
        if use_parallel {
            match self
                .download_parallel(
                    &origin,
                    &probed,
                    &bin_path,
                    &state_path,
                    workers,
                    headers,
                    cookies,
                    referer.as_deref(),
                    progress.clone(),
                    cancel.clone(),
                )
                .await
            {
                Ok(ParallelOutcome::Complete) => {}
                Ok(ParallelOutcome::RestartSingle) => {
                    if cancel.is_cancelled() {
                        return Err(EngineError::Cancelled);
                    }
                    let _ = std::fs::remove_file(&state_path);
                    let _ = std::fs::remove_file(&bin_path);
                    self.download_single(
                        &origin,
                        &probed,
                        &bin_path,
                        &state_path,
                        headers,
                        cookies,
                        referer.as_deref(),
                        progress,
                        cancel,
                    )
                    .await?;
                }
                Err(e) => return Err(e),
            }
        } else {
            self.download_single(
                &origin,
                &probed,
                &bin_path,
                &state_path,
                headers,
                cookies,
                referer.as_deref(),
                progress,
                cancel,
            )
            .await?;
        }
        let final_len = if probed.content_length > 0 {
            probed.content_length
        } else {
            std::fs::metadata(&bin_path).map(|m| m.len()).unwrap_or(0)
        };
        Ok((bin_path, ext, final_len))
    }

    /// Dynamic work-stealing parallel Range downloader:
    /// When any worker completes its slice early, it dynamically splits the slowest active
    /// slice (>= 256 KiB remaining) in half to eliminate tail-latency stalling.
    #[allow(clippy::too_many_arguments)]
    async fn download_parallel(
        &self,
        origin: &Url,
        info: &ProbeHeaders,
        bin_path: &Path,
        state_path: &Path,
        workers: usize,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        referer: Option<&str>,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<ParallelOutcome> {
        struct ParallelState {
            checkpoint: DirectCheckpoint,
            active: Vec<bool>,
        }

        let ckpt = load_or_create_checkpoint(info, bin_path, state_path, workers);
        let initial_done: u64 = ckpt.chunks.iter().map(|c| c.written).sum();
        let active = vec![false; ckpt.chunks.len()];
        let state = Arc::new(Mutex::new(ParallelState {
            checkpoint: ckpt,
            active,
        }));
        let total_done = Arc::new(AtomicU64::new(initial_done));
        let session_bytes = Arc::new(AtomicU64::new(0));
        let clock = Instant::now();

        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(bin_path)
            .map_err(|_| EngineError::msg("无法创建临时文件。请检查目录权限与剩余空间。"))?;
        if file.metadata().map(|m| m.len()).unwrap_or(0) != info.content_length {
            file.set_len(info.content_length)
                .map_err(|_| EngineError::msg("磁盘空间不足。请释放空间或更换保存位置。"))?;
        }
        let file = Arc::new(file);
        save_checkpoint(state_path, &state.lock().await.checkpoint);

        let worker_count = workers.max(1);
        let group_cancel = cancel.child_token();
        let mut handles = Vec::with_capacity(worker_count);
        for _w in 0..worker_count {
            let client = self.clone();
            let origin = origin.clone();
            let final_uri = info.final_uri.clone();
            let file = file.clone();
            let state = state.clone();
            let total_done = total_done.clone();
            let session_bytes = session_bytes.clone();
            let headers = headers.cloned();
            let cookies = cookies.map(str::to_string);
            let referer = referer.map(str::to_string);
            let state_path = state_path.to_path_buf();
            let progress = progress.clone();
            let total_len = info.content_length;
            let cancel = group_cancel.clone();

            handles.push(tokio::spawn(async move {
                loop {
                    if cancel.is_cancelled() {
                        return Err(EngineError::msg("已暂停下载。"));
                    }
                    // Claim an idle incomplete chunk, or dynamically steal half of the slowest active chunk.
                    let claimed: Option<usize> = {
                        let mut guard = state.lock().await;
                        let idle = guard
                            .checkpoint
                            .chunks
                            .iter()
                            .enumerate()
                            .find(|(i, c)| !guard.active[*i] && c.start + c.written <= c.end)
                            .map(|(i, _)| i);
                        if let Some(i) = idle {
                            guard.active[i] = true;
                            Some(i)
                        } else {
                            let best = guard
                                .checkpoint
                                .chunks
                                .iter()
                                .enumerate()
                                .filter_map(|(i, c)| {
                                    let cur = c.start + c.written;
                                    if cur <= c.end {
                                        let rem = c.end - cur + 1;
                                        (rem >= MIN_STEAL_BYTES).then_some((i, rem))
                                    } else {
                                        None
                                    }
                                })
                                .max_by_key(|&(_, rem)| rem);
                            if let Some((victim, rem)) = best {
                                let c = &mut guard.checkpoint.chunks[victim];
                                let cur = c.start + c.written;
                                let half = rem / 2;
                                let old_end = c.end;
                                let new_end = cur + half - 1;
                                c.end = new_end;
                                let stolen = ChunkState {
                                    start: new_end + 1,
                                    end: old_end,
                                    written: 0,
                                };
                                let new_idx = guard.checkpoint.chunks.len();
                                guard.checkpoint.chunks.push(stolen);
                                guard.active.push(true);
                                Some(new_idx)
                            } else {
                                None
                            }
                        }
                    };

                    let Some(idx) = claimed else {
                        return Ok(());
                    };

                    let mut completed_chunk = false;
                    let mut last_err: Option<EngineError> = None;

                    for attempt in 0..3 {
                        if cancel.is_cancelled() {
                            state.lock().await.active[idx] = false;
                            return Err(EngineError::msg("已暂停下载。"));
                        }
                        let (mut next_offset, initial_end) = {
                            let guard = state.lock().await;
                            let c = &guard.checkpoint.chunks[idx];
                            (c.start + c.written, c.end)
                        };
                        if next_offset > initial_end {
                            completed_chunk = true;
                            break;
                        }
                        let res = tokio::select! {
                            _ = cancel.cancelled() => {
                                state.lock().await.active[idx] = false;
                                return Err(EngineError::msg("已暂停下载。"));
                            }
                            r = client.send_with_redirects(
                                Method::GET,
                                &origin,
                                &final_uri,
                                Some((next_offset, Some(initial_end))),
                                headers.as_ref(),
                                cookies.as_deref(),
                                referer.as_deref(),
                            ) => r,
                        };
                        let (resp, _) = match res {
                            Ok(v) => v,
                            Err(e) if attempt < 2 => {
                                last_err = Some(e);
                                tokio::select! {
                                    _ = cancel.cancelled() => {
                                        state.lock().await.active[idx] = false;
                                        return Err(EngineError::msg("已暂停下载。"));
                                    }
                                    _ = tokio::time::sleep(Duration::from_millis(500 * (attempt + 1) as u64)) => {}
                                }
                                continue;
                            }
                            Err(e) => {
                                state.lock().await.active[idx] = false;
                                cancel.cancel();
                                return Err(e);
                            }
                        };
                        if matches!(
                            resp.status(),
                            StatusCode::NOT_FOUND
                                | StatusCode::FORBIDDEN
                                | StatusCode::UNAUTHORIZED
                                | StatusCode::TOO_MANY_REQUESTS
                                | StatusCode::SERVICE_UNAVAILABLE
                        ) {
                            state.lock().await.active[idx] = false;
                            cancel.cancel();
                            return Err(http_status_error(resp.status()));
                        }
                        let range_ok = resp.status() == StatusCode::PARTIAL_CONTENT
                            && parse_content_range(resp.headers())
                                .is_some_and(|(from, _, _)| from == next_offset);
                        if !range_ok {
                            state.lock().await.active[idx] = false;
                            cancel.cancel();
                            return Err(EngineError::msg("源站拒绝了分块范围请求，请重试。"));
                        }

                        let mut stream = resp.bytes_stream();
                        let mut last_report = Instant::now();
                        let mut io_err = false;
                        loop {
                            let cur_end = state.lock().await.checkpoint.chunks[idx].end;
                            if next_offset > cur_end {
                                completed_chunk = true;
                                break;
                            }
                            let next_item = tokio::select! {
                                _ = cancel.cancelled() => {
                                    state.lock().await.active[idx] = false;
                                    return Err(EngineError::msg("已暂停下载。"));
                                }
                                item = tokio::time::timeout(Duration::from_secs(35), stream.next()) => item,
                            };
                            match next_item {
                                Ok(Some(Ok(chunk))) => {
                                    let mut off = 0usize;
                                    while off < chunk.len() {
                                        let cur_end = state.lock().await.checkpoint.chunks[idx].end;
                                        if next_offset > cur_end {
                                            completed_chunk = true;
                                            break;
                                        }
                                        let remaining_in_chunk = (cur_end - next_offset + 1) as usize;
                                        let want = remaining_in_chunk
                                            .min(chunk.len() - off)
                                            .min(MAX_WRITE_SLICE);
                                        if let Err(e) = client.limiter.acquire(want, &cancel).await {
                                            state.lock().await.active[idx] = false;
                                            return Err(e);
                                        }
                                        let slice = &chunk[off..off + want];
                                        if write_at(&file, slice, next_offset).is_err() {
                                            state.lock().await.active[idx] = false;
                                            cancel.cancel();
                                            return Err(EngineError::msg("写入文件失败，请检查磁盘空间。"));
                                        }
                                        next_offset += want as u64;
                                        off += want;
                                        {
                                            let mut guard = state.lock().await;
                                            guard.checkpoint.chunks[idx].written += want as u64;
                                        }
                                        let done = total_done.fetch_add(want as u64, Ordering::Relaxed)
                                            + want as u64;
                                        let rec = session_bytes
                                            .fetch_add(want as u64, Ordering::Relaxed)
                                            + want as u64;
                                        if last_report.elapsed() >= Duration::from_millis(220) {
                                            last_report = Instant::now();
                                            let speed =
                                                rec as f64 / clock.elapsed().as_secs_f64().max(0.1);
                                            let eta = if speed > 0.0 {
                                                ((total_len.saturating_sub(done)) as f64 / speed)
                                                    .clamp(0.0, 2_592_000.0)
                                                    as u64
                                            } else {
                                                0
                                            };
                                            let pct = (100.0 * done as f64 / total_len as f64).min(99.0);
                                            progress(Transfer {
                                                percent: pct,
                                                bytes: done,
                                                total: total_len,
                                                speed,
                                                eta,
                                                ..Default::default()
                                            });
                                            // Serialize the entire temp-write/rename with checkpoint updates.
                                            let guard = state.lock().await;
                                            save_checkpoint(&state_path, &guard.checkpoint);
                                        }
                                    }
                                    if completed_chunk {
                                        break;
                                    }
                                }
                                Ok(None) => {
                                    let cur_end = state.lock().await.checkpoint.chunks[idx].end;
                                    if next_offset > cur_end {
                                        completed_chunk = true;
                                    } else {
                                        io_err = true;
                                    }
                                    break;
                                }
                                Ok(Some(Err(_))) | Err(_) => {
                                    io_err = true;
                                    break;
                                }
                            }
                        }

                        if completed_chunk {
                            break;
                        }
                        if io_err && attempt < 2 {
                            tokio::select! {
                                _ = cancel.cancelled() => {
                                    state.lock().await.active[idx] = false;
                                    return Err(EngineError::msg("已暂停下载。"));
                                }
                                _ = tokio::time::sleep(Duration::from_millis(500 * (attempt + 1) as u64)) => {}
                            }
                            continue;
                        }
                    }

                    state.lock().await.active[idx] = false;
                    if !completed_chunk {
                        cancel.cancel();
                        return Err(last_err.unwrap_or_else(|| {
                            EngineError::msg("分块下载中断，已保留进度，可点击重试继续。")
                        }));
                    }
                }
            }));
        }

        let mut first_err: Option<EngineError> = None;
        for h in handles {
            match h.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    group_cancel.cancel();
                    if first_err.is_none() || (!cancel.is_cancelled() && first_err.as_ref().is_some_and(|fe| fe.to_string().contains("已暂停"))) {
                        first_err = Some(e);
                    }
                }
                Err(_) => {
                    group_cancel.cancel();
                    if first_err.is_none() {
                        first_err = Some(EngineError::Cancelled);
                    }
                }
            }
        }
        let guard = state.lock().await;
        save_checkpoint(state_path, &guard.checkpoint);
        if let Some(err) = first_err {
            // The .bin is preallocated. Count both resumed and newly written ranges.
            let written = guard.checkpoint.chunks.iter().map(|c| c.written).sum();
            if !cancel.is_cancelled() && can_restart_single(&err, written) {
                return Ok(ParallelOutcome::RestartSingle);
            }
            return Err(err);
        }
        if guard.checkpoint.chunks.iter().any(|c| c.start + c.written <= c.end)
            || file.metadata().map(|m| m.len()).unwrap_or(0) != info.content_length
        {
            return Err(EngineError::msg("文件分块校验未通过，请重试。"));
        }
        Ok(ParallelOutcome::Complete)
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_single(
        &self,
        origin: &Url,
        info: &ProbeHeaders,
        bin_path: &Path,
        state_path: &Path,
        headers: Option<&HashMap<String, String>>,
        cookies: Option<&str>,
        referer: Option<&str>,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(EngineError::msg("已暂停下载。"));
        }
        let mut start = if info.supports_range && bin_path.exists() {
            std::fs::metadata(bin_path).map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        if start > 0 && info.content_length > 0 && start >= info.content_length {
            start = 0;
        }
        if start > 0 {
            let valid = std::fs::read_to_string(state_path)
                .ok()
                .and_then(|s| serde_json::from_str::<DirectCheckpoint>(&s).ok())
                .is_some_and(|old| {
                    (info.content_length == 0 || old.total_length == info.content_length)
                        && (info.etag.is_empty() || old.etag == info.etag)
                        && (info.last_modified.is_empty() || old.last_modified == info.last_modified)
                });
            if !valid {
                start = 0;
            }
        }

        let (resp, _) = tokio::select! {
            _ = cancel.cancelled() => return Err(EngineError::msg("已暂停下载。")),
            r = self.send_with_redirects(
                Method::GET,
                origin,
                &info.final_uri,
                if start > 0 { Some((start, None)) } else { None },
                headers,
                cookies,
                referer,
            ) => r?,
        };
        if !resp.status().is_success() {
            return Err(http_status_error(resp.status()));
        }
        if resp.status() != StatusCode::PARTIAL_CONTENT
            || parse_content_range(resp.headers()).is_none_or(|(from, _, _)| from != start)
        {
            start = 0;
        }
        let total = parse_content_range(resp.headers())
            .and_then(|(_, _, t)| t)
            .or_else(|| {
                if resp.status() == StatusCode::OK {
                    header_u64(resp.headers(), CONTENT_LENGTH)
                } else {
                    None
                }
            })
            .unwrap_or(info.content_length);

        save_checkpoint(
            state_path,
            &DirectCheckpoint {
                total_length: total,
                etag: info.etag.clone(),
                last_modified: info.last_modified.clone(),
                chunks: vec![],
            },
        );

        let mut out = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(start > 0)
            .truncate(start == 0)
            .open(bin_path)
            .await
            .map_err(|_| EngineError::msg("无法写入临时文件。"))?;
        let mut stream = resp.bytes_stream();
        let mut written = start;
        let clock = Instant::now();
        let mut last = Instant::now();
        loop {
            let next_item = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = out.flush().await;
                    return Err(EngineError::msg("已暂停下载。"));
                }
                item = tokio::time::timeout(Duration::from_secs(35), stream.next()) => {
                    item.map_err(|_| EngineError::msg("读取文件超时，请重试。"))?
                }
            };
            let Some(item) = next_item else {
                break;
            };
            let bytes = item.map_err(|_| EngineError::msg("文件传输中断，请重试。"))?;
            self.limiter.acquire(bytes.len(), &cancel).await?;
            out.write_all(&bytes)
                .await
                .map_err(|_| EngineError::msg("写入文件失败，请检查磁盘空间。"))?;
            written += bytes.len() as u64;
            if last.elapsed() >= Duration::from_millis(220) {
                last = Instant::now();
                let speed = (written - start) as f64 / clock.elapsed().as_secs_f64().max(0.1);
                let eta = if total > 0 && speed > 0.0 {
                    ((total.saturating_sub(written)) as f64 / speed).clamp(0.0, 2_592_000.0) as u64
                } else {
                    0
                };
                progress(Transfer {
                    percent: if total > 0 {
                        (100.0 * written as f64 / total as f64).min(99.0)
                    } else {
                        0.0
                    },
                    bytes: written,
                    total,
                    speed,
                    eta,
                    ..Default::default()
                });
            }
        }
        out.flush()
            .await
            .map_err(|_| EngineError::msg("刷新文件缓冲区失败。"))?;
        if written == 0 || (total > 0 && written != total) {
            return Err(EngineError::msg("文件下载不完整，请重试。"));
        }
        Ok(())
    }
}

impl Default for DirectClient {
    fn default() -> Self {
        Self::new()
    }
}

fn load_or_create_checkpoint(
    info: &ProbeHeaders,
    bin_path: &Path,
    state_path: &Path,
    workers: usize,
) -> DirectCheckpoint {
    if let Ok(raw) = std::fs::read_to_string(state_path)
        && let Ok(old) = serde_json::from_str::<DirectCheckpoint>(&raw)
    {
        let version_match = old.total_length == info.content_length
            && (info.etag.is_empty() || old.etag == info.etag)
            && (info.last_modified.is_empty() || old.last_modified == info.last_modified);
        let file_ok = std::fs::metadata(bin_path).map(|m| m.len()).unwrap_or(0) == info.content_length;
        let chunks_ok = !old.chunks.is_empty()
            && old.chunks.iter().all(|c| {
                c.end >= c.start && c.end < info.content_length && c.start + c.written <= c.end + 1
            });
        if version_match && file_ok && chunks_ok {
            return old;
        }
    }
    let size = info.content_length / workers as u64;
    let mut chunks = Vec::with_capacity(workers);
    for i in 0..workers {
        let start = i as u64 * size;
        let end = if i + 1 == workers {
            info.content_length - 1
        } else {
            (i as u64 + 1) * size - 1
        };
        chunks.push(ChunkState {
            start,
            end,
            written: 0,
        });
    }
    DirectCheckpoint {
        total_length: info.content_length,
        etag: info.etag.clone(),
        last_modified: info.last_modified.clone(),
        chunks,
    }
}

fn save_checkpoint(state_path: &Path, state: &DirectCheckpoint) {
    if let Ok(json) = serde_json::to_string(state) {
        let tmp = state_path.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, state_path);
        }
    }
}

#[cfg(windows)]
fn write_at(file: &std::fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut pos = 0;
    while pos < buf.len() {
        let n = file.seek_write(&buf[pos..], offset + pos as u64)?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "write zero"));
        }
        pos += n;
    }
    Ok(())
}

#[cfg(unix)]
fn write_at(file: &std::fs::File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

fn header_u64(headers: &HeaderMap, name: HeaderName) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn parse_content_range(headers: &HeaderMap) -> Option<(u64, u64, Option<u64>)> {
    let raw = headers.get(CONTENT_RANGE)?.to_str().ok()?.trim();
    let rest = raw.strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (from_s, to_s) = range_part.split_once('-')?;
    let from = from_s.parse().ok()?;
    let to = to_s.parse().ok()?;
    let total = if total_part == "*" {
        None
    } else {
        total_part.parse().ok()
    };
    Some((from, to, total))
}

fn extract_filename(disposition: &str, uri: &Url) -> String {
    if !disposition.is_empty() {
        // RFC 5987 filename*=UTF-8''...
        let lower = disposition.to_ascii_lowercase();
        if let Some(idx) = lower.find("filename*=") {
            let val = disposition[idx + 10..].split(';').next().unwrap_or("").trim().trim_matches('"');
            let encoded = val.split("''").nth(1).unwrap_or(val);
            if let Ok(decoded) = percent_encoding::percent_decode_str(encoded).decode_utf8() {
                let name = Path::new(decoded.as_ref())
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                if !name.is_empty() {
                    return display::clean(name, 180);
                }
            }
        }
        if let Some(idx) = lower.find("filename=") {
            let val = disposition[idx + 9..].split(';').next().unwrap_or("").trim().trim_matches('"');
            let decoded = percent_encoding::percent_decode_str(val).decode_utf8_lossy();
            let name = Path::new(decoded.as_ref())
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            if !name.is_empty() {
                return display::clean(name, 180);
            }
        }
    }
    if let Some(seg) = uri.path_segments().and_then(|mut s| s.next_back())
        && !seg.is_empty()
    {
        let decoded = percent_encoding::percent_decode_str(seg).decode_utf8_lossy();
        let name = Path::new(decoded.as_ref())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if !name.is_empty() {
            return display::clean(name, 180);
        }
    }
    String::new()
}

fn is_safe_extension(ext: &str) -> bool {
    let re = Regex::new(r"^\.[a-zA-Z0-9]{1,12}$").unwrap();
    re.is_match(ext)
}

fn normalize_extension(ext: &str, mime: &str) -> String {
    if is_safe_extension(ext) {
        return ext.to_ascii_lowercase();
    }
    match mime {
        "application/zip" | "application/x-zip-compressed" => ".zip",
        "application/pdf" => ".pdf",
        "application/x-7z-compressed" => ".7z",
        "application/gzip" => ".gz",
        "application/vnd.android.package-archive" => ".apk",
        "video/mp4" => ".mp4",
        "video/webm" => ".webm",
        "audio/mpeg" => ".mp3",
        "audio/mp4" => ".m4a",
        "audio/flac" => ".flac",
        "image/jpeg" => ".jpg",
        "image/png" => ".png",
        "image/webp" => ".webp",
        _ => ".bin",
    }
    .to_string()
}

fn http_status_error(status: StatusCode) -> EngineError {
    match status {
        StatusCode::NOT_FOUND => EngineError::msg("文件地址不存在或已失效，请检查链接。"),
        StatusCode::TOO_MANY_REQUESTS => EngineError::msg("站点请求过于频繁，请稍后重试。"),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            EngineError::msg("站点未允许访问，请检查链接是否仍有效，以及你是否有权查看。")
        }
        _ => EngineError::msg(format!("文件下载失败（HTTP {}）。", status.as_u16())),
    }
}

fn can_restart_single(err: &EngineError, written: u64) -> bool {
    if written >= SINGLE_RESTART_LIMIT {
        return false;
    }
    let msg = err.to_string();
    msg.contains("拒绝了分块")
        || msg.contains("请求过于频繁")
        || msg.contains("未允许访问")
        || msg.contains("HTTP 503")
        || msg.contains("HTTP 429")
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn parallel_restart_preserves_two_mib_or_more() {
        for status in [StatusCode::TOO_MANY_REQUESTS, StatusCode::SERVICE_UNAVAILABLE] {
            let err = http_status_error(status);
            assert!(can_restart_single(&err, 2 * 1024 * 1024 - 1));
            assert!(!can_restart_single(&err, 2 * 1024 * 1024));
            assert!(!can_restart_single(&err, 30 * 1024 * 1024));
        }
        assert!(!can_restart_single(&http_status_error(StatusCode::NOT_FOUND), 0));
    }
}
