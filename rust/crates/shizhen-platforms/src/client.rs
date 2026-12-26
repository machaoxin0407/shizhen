use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, ACCEPT_LANGUAGE, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, COOKIE, ETAG, HeaderMap, HeaderValue, IF_RANGE, LOCATION, RANGE, REFERER, USER_AGENT};
use reqwest::{Client, Response, StatusCode};
use shizhen_direct::output::{clean_work_dir, file_title, mark_internet_zone, prepare_work_dir};
use shizhen_direct::throttle::{BandwidthLimiter, build_http_client};
use shizhen_model::{EngineError, GallerySelection, Job, MediaKind, Result, SavedFile, Target, Transfer};
use shizhen_probe::{convert_webp_to_jpg, detect_image_extension};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Mutex, Semaphore};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::parsers::{PublicShare, PublicStream, parse_share_page};
use crate::urls::{Site, extract_id, is_media, is_short_bili, mobile_page, normalize_bili, owner, query_field, referer_for, secure, web_address};

const MOBILE_UA: &str = "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36";
const HEADER_LIMIT: usize = 32768;
const MAX_GALLERY_IMAGE: usize = 32 * 1024 * 1024;
const MAX_GALLERY_VIDEO: usize = 128 * 1024 * 1024;

pub type CookieLookupFn = Arc<dyn Fn(&Url) -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct ShareClient {
    http: Client,
    limiter: BandwidthLimiter,
    cache: Arc<Mutex<HashMap<String, (Instant, PublicShare)>>>,
    cookie_lookup: Option<CookieLookupFn>,
}

impl ShareClient {
    pub fn new() -> Self {
        Self::with_config(None, BandwidthLimiter::unlimited())
    }

    pub fn with_config(proxy_url: Option<&str>, limiter: BandwidthLimiter) -> Self {
        let http = build_http_client(
            proxy_url,
            Duration::from_secs(12),
            None,
            reqwest::redirect::Policy::none(),
            None,
        );
        Self {
            http,
            limiter,
            cache: Arc::new(Mutex::new(HashMap::new())),
            cookie_lookup: None,
        }
    }

    pub fn set_cookie_lookup(&mut self, lookup: Option<CookieLookupFn>) {
        self.cookie_lookup = lookup;
        self.cache = Arc::new(Mutex::new(HashMap::new()));
    }

    fn headers(site: Site, media: bool, range: Option<(u64, Option<u64>)>, if_range: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(USER_AGENT, HeaderValue::from_static(MOBILE_UA));
        h.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("zh-CN,zh;q=0.9"));
        h.insert(
            ACCEPT,
            HeaderValue::from_static(if media { "*/*" } else { "text/html,application/xhtml+xml" }),
        );
        if media {
            if let Ok(rv) = HeaderValue::from_str(referer_for(site)) {
                h.insert(REFERER, rv);
            }
            h.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        }
        if let Some((from, to)) = range {
            let s = match to {
                Some(e) => format!("bytes={from}-{e}"),
                None => format!("bytes={from}-"),
            };
            if let Ok(v) = HeaderValue::from_str(&s) {
                h.insert(RANGE, v);
            }
        }
        if let Some(tag) = if_range
            && !tag.trim().is_empty()
            && !tag.starts_with("W/")
            && let Ok(v) = HeaderValue::from_str(tag)
        {
            h.insert(IF_RANGE, v);
        }
        h
    }

    fn redirect(resp: &Response, current: &Url) -> Result<Option<Url>> {
        if !matches!(
            resp.status(),
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            return Ok(None);
        }
        let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
            return Err(EngineError::msg("站点返回了无效的分享跳转。请重新复制链接。"));
        };
        let next = current
            .join(loc)
            .map_err(|_| EngineError::msg("站点返回了无效的分享跳转。请重新复制链接。"))?;
        if !web_address(&next) {
            return Err(EngineError::msg("站点返回了无效的分享跳转。请重新复制链接。"));
        }
        Ok(Some(secure(&next)))
    }

    async fn read_prefix(resp: Response, limit: usize, require_end: bool) -> Result<Vec<u8>> {
        if require_end
            && let Some(len) = resp.content_length()
            && len as usize > limit
        {
            return Err(EngineError::msg("分享页面过大，请尝试单条视频链接。"));
        }
        let mut out = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(item) = stream.next().await {
            let chunk = item.map_err(|_| EngineError::msg("读取分享页面中断，请重试。"))?;
            let remain = limit.saturating_sub(out.len());
            if remain == 0 {
                if require_end {
                    return Err(EngineError::msg("分享页面过大，请尝试单条视频链接。"));
                }
                break;
            }
            if chunk.len() > remain {
                if require_end {
                    return Err(EngineError::msg("分享页面过大，请尝试单条视频链接。"));
                }
                out.extend_from_slice(&chunk[..remain]);
                break;
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    pub async fn bili_target(&self, source: &Target) -> Result<Target> {
        let mut url = normalize_bili(
            &Url::parse(&source.url).map_err(|_| EngineError::msg("无效的 B 站链接。"))?,
        )?;
        for _ in 0..5 {
            if !is_short_bili(&url) {
                return Ok(Target {
                    url: url.to_string(),
                    item: source.item,
                    from_page: source.from_page,
                });
            }
            let resp = self
                .http
                .get(url.clone())
                .headers(Self::headers(Site::Bilibili, false, None, None))
                .send()
                .await
                .map_err(|_| EngineError::msg("B 站短链连接失败，请重试。"))?;
            if let Some(mut next) = Self::redirect(&resp, &url)? {
                let p = query_field(&url, "p");
                if p.parse::<u32>().is_ok_and(|n| n > 0) && query_field(&next, "p").is_empty() {
                    next.query_pairs_mut().append_pair("p", &p);
                }
                url = normalize_bili(&next)?;
                continue;
            }
            if resp.status() == StatusCode::NOT_FOUND {
                return Err(EngineError::msg("B 站短链已失效，请复制最新分享链接或 BV 播放页。"));
            }
            if !resp.status().is_success() {
                return Err(EngineError::msg("B 站短链访问失败，请重试。"));
            }
            let bytes = Self::read_prefix(resp, 2048, false).await?;
            let head = String::from_utf8_lossy(&bytes);
            if head.contains("-404") || head.contains("啥都木有") {
                return Err(EngineError::msg("B 站短链已失效，请复制最新分享链接或 BV 播放页。"));
            }
            return Err(EngineError::msg("B 站没有返回视频地址。请从视频播放页重新复制链接。"));
        }
        Err(EngineError::msg("B 站短链多次跳转，请使用 BV 播放页链接。"))
    }

    fn check_page(uri: &Url, site: Site) -> Result<()> {
        if owner(uri) != site || !web_address(uri) {
            return Err(EngineError::msg("分享链接跳到了其他站点，已停止解析。请使用原始的分享链接。"));
        }
        let path_low = uri.path().to_ascii_lowercase();
        if path_low.starts_with("/login") {
            return Err(EngineError::msg("此链接要求登录。请确认有权访问，可在设置中选择自己的登录文件再试。"));
        }
        if path_low.starts_with("/404") {
            return Err(EngineError::msg(if site == Site::RedNote {
                "小红书未提供这条笔记的网页内容。分享可能过期或仅限 App 查看，请重新复制完整分享链接。"
            } else {
                "分享已失效或不可访问，请重新复制链接。"
            }));
        }
        if site == Site::RedNote && path_low.starts_with("/user/profile/") && extract_id(uri, site).is_empty() {
            return Err(EngineError::msg("这是小红书个人主页，请打开具体笔记再复制链接。"));
        }
        Ok(())
    }

    pub async fn resolve(&self, source: &Target, refresh: bool) -> Result<PublicShare> {
        if !refresh {
            let guard = self.cache.lock().await;
            if let Some((until, page)) = guard.get(&source.url)
                && *until > Instant::now()
            {
                return Ok(page.clone());
            }
        }
        let original = Url::parse(&source.url).map_err(|_| EngineError::msg("无效的分享链接。"))?;
        let site = owner(&original);
        let mut current = mobile_page(&original, site)?;
        let mut id = extract_id(&current, site);

        for _ in 0..7 {
            Self::check_page(&current, site)?;
            let mut req_headers = Self::headers(site, false, None, None);
            if let Some(ref lookup) = self.cookie_lookup
                && let Some(ck) = lookup(&current)
                && !ck.is_empty()
                && let Ok(v) = HeaderValue::from_str(&ck)
            {
                req_headers.insert(COOKIE, v);
            }
            let resp = self
                .http
                .get(current.clone())
                .headers(req_headers)
                .send()
                .await
                .map_err(|_| EngineError::msg("分享页连接失败，请检查网络后重试。"))?;
            if let Some(next) = Self::redirect(&resp, &current)? {
                Self::check_page(&next, site)?;
                let next_id = extract_id(&next, site);
                if !next_id.is_empty() && !id.is_empty() && next_id != id {
                    return Err(EngineError::msg("分享页跳转到了另一条作品，已停止解析。"));
                }
                if !next_id.is_empty() {
                    id = next_id;
                }
                current = next;
                continue;
            }
            if !resp.status().is_success() {
                return Err(EngineError::msg(format!("分享页访问失败（HTTP {}）。", resp.status().as_u16())));
            }
            if id.is_empty() {
                return Err(EngineError::msg("没有找到具体作品，可能是主页或已失效的短链。请重新复制视频链接。"));
            }
            let bytes = Self::read_prefix(resp, 4 * 1024 * 1024, true).await?;
            let html = String::from_utf8_lossy(&bytes);
            let mut parsed = parse_share_page(site, &id, &html)?;
            for clip in &mut parsed.clips {
                for stream in &mut clip.streams {
                    if site == Site::Douyin || stream.pixels() == 0 {
                        *stream = self.inspect_header(site, stream.clone()).await;
                    }
                }
            }
            let mut guard = self.cache.lock().await;
            let now = Instant::now();
            guard.retain(|_, (until, _)| *until > now);
            if guard.len() >= 128
                && let Some(first_key) = guard.keys().next().cloned()
            {
                guard.remove(&first_key);
            }
            guard.insert(source.url.clone(), (now + Duration::from_secs(180), parsed.clone()));
            return Ok(parsed);
        }
        Err(EngineError::msg("分享页跳转过多，请重新复制链接。"))
    }

    async fn open_media(
        &self,
        url: &str,
        site: Site,
        start: u64,
        end: Option<u64>,
        etag: Option<&str>,
    ) -> Result<Response> {
        let mut current = Url::parse(url).map_err(|_| EngineError::msg("媒体地址无效。"))?;
        for _ in 0..7 {
            if !is_media(&current, site) || current.scheme() != "https" {
                return Err(EngineError::msg("视频地址不是平台提供的受支持媒体域名。"));
            }
            let range = if start > 0 || end.is_some() {
                Some((start, end))
            } else {
                None
            };
            let resp = self
                .http
                .get(current.clone())
                .headers(Self::headers(site, true, range, if start > 0 { etag } else { None }))
                .send()
                .await
                .map_err(|_| EngineError::msg("媒体连接中断，请重试。"))?;
            if let Some(dest) = Self::redirect(&resp, &current)? {
                current = dest;
                continue;
            }
            if !resp.status().is_success() {
                return Err(EngineError::msg(format!("媒体读取失败（HTTP {}）。", resp.status().as_u16())));
            }
            let ct = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ct.starts_with("text/") || ct.contains("json") || ct.starts_with("image/") {
                return Err(EngineError::msg("媒体地址返回了非音视频内容。"));
            }
            return Ok(resp);
        }
        Err(EngineError::msg("视频地址跳转过多，请重新解析分享链接。"))
    }

    async fn inspect_header(&self, site: Site, info: PublicStream) -> PublicStream {
        let Ok(Ok(resp)) = tokio::time::timeout(
            Duration::from_secs(14),
            self.open_media(&info.locations[0], site, 0, Some((HEADER_LIMIT - 1) as u64), None),
        )
        .await
        else {
            return info;
        };
        let total = parse_total_len(&resp);
        let Ok(bytes) = Self::read_prefix(resp, HEADER_LIMIT, false).await else {
            return info;
        };
        let (w, h) = read_mp4_dimensions(&bytes);
        let secs = read_mp4_seconds(&bytes);
        PublicStream {
            width: if w > 0 { w } else { info.width },
            height: if h > 0 { h } else { info.height },
            seconds: if secs > 0.0 { secs } else { info.seconds },
            size: if total > 0 { total } else { info.size },
            ..info
        }
    }

    pub async fn save_media(
        &self,
        job: &Job,
        work: &Path,
        progress: &(dyn Fn(Transfer) + Send + Sync),
    ) -> Result<PathBuf> {
        self.save_media_cancellable(job, work, progress, CancellationToken::new())
            .await
    }

    pub async fn save_media_cancellable(
        &self,
        job: &Job,
        work: &Path,
        progress: &(dyn Fn(Transfer) + Send + Sync),
        cancel: CancellationToken,
    ) -> Result<PathBuf> {
        if cancel.is_cancelled() {
            return Err(EngineError::msg("已暂停下载。"));
        }
        let direct_audio = job.quality.selector == "public-audio";
        for pass in 0..2 {
            if cancel.is_cancelled() {
                return Err(EngineError::msg("已暂停下载。"));
            }
            let page = self.resolve(&job.source, pass != 0).await?;
            if direct_audio {
                let Some(ref audio_url) = page.audio_url else {
                    return Err(EngineError::msg("分享链接对应的音频内容已变更，请重新解析。"));
                };
                if page.audio_key() != job.quality.share_key {
                    return Err(EngineError::msg("分享链接对应的音频内容已变更，请重新解析。"));
                }
                let ext = page.audio_ext.as_deref().unwrap_or("m4a").to_ascii_lowercase();
                let final_path = work.join(format!("clip.{ext}"));
                if final_path.exists() {
                    return Ok(final_path);
                }
                let part = work.join(format!("clip.{ext}.part"));
                match self
                    .transfer_one(page.site, audio_url, &part, 0, progress, &cancel)
                    .await
                {
                    Ok(()) => {
                        fs::rename(&part, &final_path).map_err(|_| EngineError::msg("无法重命名音频文件。"))?;
                        return Ok(final_path);
                    }
                    Err(e) if cancel.is_cancelled() => return Err(e),
                    Err(_) => continue,
                }
            }
            let final_path = work.join("clip.mp4");
            if final_path.exists() {
                return Ok(final_path);
            }
            let part = work.join("clip.mp4.part");
            let clip = page.select_clip(&job.source)?;
            if page.clip_key(clip) != job.quality.share_key {
                return Err(EngineError::msg("分享链接对应的作品已变更，请重新解析。"));
            }
            let choices = clip.best_per_resolution();
            let orig = if job.quality.convert_from > 0 {
                job.quality.convert_from
            } else {
                job.quality.pixels
            };
            let choice = if job.quality.effective_kind() == MediaKind::Audio {
                choices.last()
            } else {
                choices
                    .iter()
                    .find(|x| x.pixels() == orig)
                    .or_else(|| if orig == 0 && choices.len() == 1 { choices.first() } else { None })
            }
            .ok_or_else(|| EngineError::msg("分享页提供的画质已变化，请重新解析后选择。"))?;

            for loc in &choice.locations {
                match self
                    .transfer_one(page.site, loc, &part, choice.size, progress, &cancel)
                    .await
                {
                    Ok(()) => {
                        fs::rename(&part, &final_path).map_err(|_| EngineError::msg("无法保存视频文件。"))?;
                        return Ok(final_path);
                    }
                    Err(e) if cancel.is_cancelled() => return Err(e),
                    Err(_) => {}
                }
            }
            if pass == 0 {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::msg("已暂停下载。")),
                    _ = tokio::time::sleep(Duration::from_millis(450)) => {}
                }
            }
        }
        Err(EngineError::msg("视频地址已失效。请重新粘贴分享链接。"))
    }

    async fn transfer_one(
        &self,
        site: Site,
        url: &str,
        part: &Path,
        known_size: u64,
        progress: &(dyn Fn(Transfer) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<()> {
        let mut start = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
        let etag_path = part.with_extension("part.etag");
        let mut tag = if start > 0 {
            fs::read_to_string(&etag_path).ok().filter(|s| !s.trim().is_empty())
        } else {
            None
        };

        for _ in 0..2 {
            let overlap = start.min(4096) as usize;
            let resp = match self.open_media(url, site, start - overlap as u64, None, tag.as_deref()).await {
                Ok(r) => r,
                Err(_) if start > 0 => {
                    start = 0;
                    tag = None;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let total = parse_total_len(&resp);
            let resp_etag = resp.headers().get(ETAG).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            if resp.status() != StatusCode::PARTIAL_CONTENT {
                start = 0;
            }
            let mut stream = resp.bytes_stream();
            let mut leftover: Vec<u8> = Vec::new();
            if start > 0 && overlap > 0 {
                let mut new_block = Vec::with_capacity(overlap);
                while new_block.len() < overlap {
                    match stream.next().await {
                        Some(Ok(chunk)) => {
                            let need = overlap - new_block.len();
                            if chunk.len() > need {
                                new_block.extend_from_slice(&chunk[..need]);
                                leftover.extend_from_slice(&chunk[need..]);
                            } else {
                                new_block.extend_from_slice(&chunk);
                            }
                        }
                        _ => break,
                    }
                }
                let mut old_block = vec![0u8; overlap];
                let old_ok = if let Ok(mut f) = tokio::fs::File::open(part).await {
                    f.seek(std::io::SeekFrom::Start(start - overlap as u64)).await.is_ok()
                        && f.read_exact(&mut old_block).await.is_ok()
                } else {
                    false
                };
                if !old_ok || new_block.len() != overlap || old_block != new_block {
                    start = 0;
                    tag = None;
                    continue;
                }
            }
            let _ = fs::write(&etag_path, &resp_etag);
            let mut out = tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(start > 0)
                .truncate(start == 0)
                .open(part)
                .await
                .map_err(|_| EngineError::msg("无法写入临时视频文件。"))?;
            let mut written = start;
            if !leftover.is_empty() {
                out.write_all(&leftover)
                    .await
                    .map_err(|_| EngineError::msg("写入文件失败。"))?;
                written += leftover.len() as u64;
            }
            let clock = Instant::now();
            let mut last = Instant::now();
            let display_total = if total > 0 { total } else { known_size };
            loop {
                let next_item = tokio::select! {
                    _ = cancel.cancelled() => {
                        out.flush().await.ok();
                        return Err(EngineError::msg("已暂停下载。"));
                    }
                    item = tokio::time::timeout(Duration::from_secs(32), stream.next()) => {
                        item.map_err(|_| EngineError::msg("读取视频超时，请重试。"))?
                    }
                };
                let Some(item) = next_item else {
                    break;
                };
                let chunk = item.map_err(|_| EngineError::msg("视频传输中断，请重试。"))?;
                self.limiter.acquire(chunk.len(), cancel).await?;
                out.write_all(&chunk)
                    .await
                    .map_err(|_| EngineError::msg("写入文件失败，请检查磁盘空间。"))?;
                written += chunk.len() as u64;
                if last.elapsed() >= Duration::from_millis(250) {
                    last = Instant::now();
                    let speed = (written - start) as f64 / clock.elapsed().as_secs_f64().max(0.1);
                    let eta = if display_total > 0 && speed > 0.0 {
                        ((display_total.saturating_sub(written)) as f64 / speed).clamp(0.0, 2_592_000.0) as u64
                    } else {
                        0
                    };
                    progress(Transfer {
                        percent: if display_total > 0 {
                            (100.0 * written as f64 / display_total as f64).min(99.0)
                        } else {
                            0.0
                        },
                        bytes: written,
                        total: if display_total >= written { display_total } else { 0 },
                        total_estimated: total == 0 && display_total >= written,
                        speed,
                        eta,
                        ..Default::default()
                    });
                }
            }
            out.flush().await.ok();
            if written == 0 || (total > 0 && written != total) {
                return Err(EngineError::msg("视频文件不完整，请重试。"));
            }
            progress(Transfer {
                percent: 99.0,
                bytes: written,
                total: written,
                step: "正在整理文件".to_string(),
                ..Default::default()
            });
            return Ok(());
        }
        Err(EngineError::msg("源文件已变更，请重新解析分享链接。"))
    }

    pub async fn fetch_gallery_bytes(&self, site: Site, url: &str, max_bytes: usize) -> Option<Vec<u8>> {
        self.fetch_gallery_stream(site, url, max_bytes, &CancellationToken::new()).await
    }

    async fn fetch_gallery_stream(
        &self,
        site: Site,
        url: &str,
        max_bytes: usize,
        cancel: &CancellationToken,
    ) -> Option<Vec<u8>> {
        let mut current = Url::parse(url).ok()?;
        for _ in 0..6 {
            if !is_media(&current, site) || current.scheme() != "https" {
                return None;
            }
            let resp = self
                .http
                .get(current.clone())
                .headers(Self::headers(site, true, None, None))
                .send()
                .await
                .ok()?;
            if let Ok(Some(next)) = Self::redirect(&resp, &current) {
                current = next;
                continue;
            }
            if !resp.status().is_success() {
                return None;
            }
            if resp.content_length().is_some_and(|l| l as usize > max_bytes) {
                return None;
            }
            let ct = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ct.starts_with("text/html") || ct.contains("json") {
                return None;
            }
            let mut out = Vec::new();
            let mut stream = resp.bytes_stream();
            while let Some(item) = stream.next().await {
                let chunk = item.ok()?;
                if out.len() + chunk.len() > max_bytes {
                    return None;
                }
                self.limiter.acquire(chunk.len(), cancel).await.ok()?;
                out.extend_from_slice(&chunk);
            }
            return Some(out);
        }
        None
    }

    pub async fn download_gallery(
        &self,
        job: &Job,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
    ) -> Result<SavedFile> {
        self.download_gallery_cancellable(job, progress, CancellationToken::new())
            .await
    }

    pub async fn download_gallery_cancellable(
        &self,
        job: &Job,
        progress: Arc<dyn Fn(Transfer) + Send + Sync>,
        cancel: CancellationToken,
    ) -> Result<SavedFile> {
        if cancel.is_cancelled() {
            return Err(EngineError::msg("已暂停下载。"));
        }
        let sel = job.gallery.clone().unwrap_or(GallerySelection {
            indices: vec![],
            include_live_photos: true,
            include_music: false,
            convert_webp_to_jpg: false,
        });
        let work = prepare_work_dir(job)?;
        let root = work.join("gallery");
        fs::create_dir_all(&root).map_err(|_| EngineError::msg("无法创建图文临时目录。"))?;

        progress(Transfer {
            percent: 2.0,
            step: "正在获取图文原图列表".to_string(),
            ..Default::default()
        });
        let page = self.resolve(&job.source, false).await?;
        let all_images = page
            .images
            .as_ref()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| EngineError::msg("分享页未返回可下载的图文内容，请重新解析。"))?;
        let chosen: Vec<_> = if sel.indices.is_empty() {
            all_images.clone()
        } else {
            all_images
                .iter()
                .filter(|i| sel.indices.contains(&i.index))
                .cloned()
                .collect()
        };
        if chosen.is_empty() {
            return Err(EngineError::msg("未选择任何要下载的图片。"));
        }

        let total_items = chosen.len()
            + if sel.include_live_photos {
                chosen.iter().filter(|i| i.has_live_video()).count()
            } else {
                0
            }
            + usize::from(sel.include_music && page.music_url.is_some());

        let completed = Arc::new(AtomicUsize::new(0));
        let total_bytes = Arc::new(AtomicU64::new(0));
        let saved_paths = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let slots = Arc::new(Semaphore::new(3));
        let timer = Instant::now();
        let mut handles = tokio::task::JoinSet::new();

        for item in chosen {
            let client = self.clone();
            let site = page.site;
            let root = root.clone();
            let slots = slots.clone();
            let completed = completed.clone();
            let total_bytes = total_bytes.clone();
            let saved_paths = saved_paths.clone();
            let progress = progress.clone();
            let include_live = sel.include_live_photos;
            let convert_webp = sel.convert_webp_to_jpg;
            let cancel = cancel.clone();
            handles.spawn(async move {
                if cancel.is_cancelled() {
                    return Err(EngineError::msg("已暂停下载。"));
                }
                let _permit = tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::msg("已暂停下载。")),
                    p = slots.acquire() => p.map_err(|_| EngineError::Cancelled)?,
                };
                let mut candidates = vec![item.url.clone()];
                candidates.extend(item.fallbacks.clone());
                let mut data = None;
                for u in &candidates {
                    if cancel.is_cancelled() {
                        return Err(EngineError::msg("已暂停下载。"));
                    }
                    if let Some(bytes) = client.fetch_gallery_stream(site, u, MAX_GALLERY_IMAGE, &cancel).await
                        && bytes.len() > 16
                    {
                        data = Some(bytes);
                        break;
                    }
                }
                let data = data.ok_or_else(|| EngineError::msg(format!("第 {} 张图片下载失败，请稍后重试。", item.index)))?;
                let mut ext = detect_image_extension(&data).unwrap_or(".jpg");
                let final_bytes = if convert_webp && ext == ".webp" {
                    if let Ok(jpg) = convert_webp_to_jpg(&data) {
                        ext = ".jpg";
                        jpg
                    } else {
                        data
                    }
                } else {
                    data
                };
                let dest = root.join(format!("{:02}{ext}", item.index));
                tokio::fs::write(&dest, &final_bytes)
                    .await
                    .map_err(|_| EngineError::msg("写入图片失败，请检查磁盘空间。"))?;
                saved_paths.lock().await.push(dest);
                let tb = total_bytes.fetch_add(final_bytes.len() as u64, Ordering::Relaxed) + final_bytes.len() as u64;
                let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                progress(Transfer {
                    percent: (98.0 * done as f64 / total_items.max(1) as f64).min(98.0),
                    bytes: tb,
                    speed: tb as f64 / timer.elapsed().as_secs_f64().max(0.1),
                    step: if done >= total_items { "正在保存图文".to_string() } else { String::new() },
                    ..Default::default()
                });

                if include_live && !cancel.is_cancelled() && let Some(ref live_url) = item.live_video_url {
                    if let Some(vbytes) = client.fetch_gallery_stream(site, live_url, MAX_GALLERY_VIDEO, &cancel).await
                        && vbytes.len() > 100
                    {
                        let ldest = root.join(format!("{:02}_live.mp4", item.index));
                        tokio::fs::write(&ldest, &vbytes).await.ok();
                        saved_paths.lock().await.push(ldest);
                        total_bytes.fetch_add(vbytes.len() as u64, Ordering::Relaxed);
                    }
                    completed.fetch_add(1, Ordering::Relaxed);
                }
                Ok::<(), EngineError>(())
            });
        }

        if sel.include_music && let Some(ref music_url) = page.music_url {
            let client = self.clone();
            let site = page.site;
            let url = music_url.clone();
            let root = root.clone();
            let slots = slots.clone();
            let total_bytes = total_bytes.clone();
            let saved_paths = saved_paths.clone();
            let cancel = cancel.clone();
            handles.spawn(async move {
                let _permit = tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::Cancelled),
                    p = slots.acquire() => p.map_err(|_| EngineError::Cancelled)?,
                };
                if let Some(bytes) = client.fetch_gallery_stream(site, &url, MAX_GALLERY_VIDEO, &cancel).await
                    && bytes.len() > 100
                {
                    let ext = if url.to_ascii_lowercase().contains(".m4a") { ".m4a" } else { ".mp3" };
                    let dest = root.join(format!("背景音乐{ext}"));
                    tokio::fs::write(&dest, &bytes).await
                        .map_err(|_| EngineError::msg("写入背景音乐失败，请检查磁盘空间。"))?;
                    saved_paths.lock().await.push(dest);
                    total_bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                }
                Ok(())
            });
        }

        finish_gallery_tasks(handles, &cancel).await?;
        let paths = saved_paths.lock().await.clone();
        if paths.is_empty() {
            return Err(EngineError::msg("未能成功保存任何图片。"));
        }
        for p in &paths {
            mark_internet_zone(p);
        }

        let max_title = 220usize.saturating_sub(job.directory.chars().count()).clamp(24, 110);
        let title = file_title(&job.title, max_title);
        let single = paths.len() == 1;
        let single_ext = if single {
            paths[0].extension().and_then(|e| e.to_str()).map(|e| format!(".{}", e.to_ascii_lowercase())).unwrap_or_default()
        } else {
            String::new()
        };
        let target_dir = Path::new(&job.directory);
        for i in 1..=10000 {
            let leaf = if single {
                if i == 1 { format!("{title}{single_ext}") } else { format!("{title} ({i}){single_ext}") }
            } else if i == 1 {
                title.clone()
            } else {
                format!("{title} ({i})")
            };
            let dest = target_dir.join(&leaf);
            if dest.exists() {
                continue;
            }
            let moved = if single { fs::rename(&paths[0], &dest) } else { fs::rename(&root, &dest) };
            if moved.is_ok() {
                clean_work_dir(job, false);
                return Ok(SavedFile {
                    path: dest.to_string_lossy().into_owned(),
                    bytes: total_bytes.load(Ordering::Relaxed),
                    pixels: 0,
                    duration: String::new(),
                    companions: vec![],
                });
            }
        }
        Err(EngineError::msg("同名文件或目录过多，请更换保存位置。"))
    }
}

// Observe the first failure in completion order. Abort and drain even workers
// blocked in HTTP reads or waiting for a slot before returning to the scheduler.
async fn finish_gallery_tasks(
    mut tasks: tokio::task::JoinSet<Result<()>>,
    cancel: &CancellationToken,
) -> Result<()> {
    let error = loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break EngineError::msg("已暂停下载。"),
            result = tasks.join_next() => match result {
                Some(Ok(Ok(()))) => continue,
                Some(Ok(Err(e))) => break e,
                Some(Err(_)) => break EngineError::Cancelled,
                None => return Ok(()),
            }
        }
    };
    tasks.shutdown().await;
    Err(error)
}

impl Default for ShareClient {
    fn default() -> Self {
        Self::new()
    }
}

fn parse_total_len(resp: &Response) -> u64 {
    if let Some(cr) = resp.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok())
        && let Some((_, total)) = cr.rsplit_once('/')
        && let Ok(n) = total.trim().parse::<u64>()
    {
        return n;
    }
    if resp.status() == StatusCode::OK
        && let Some(cl) = resp.headers().get(CONTENT_LENGTH).and_then(|v| v.to_str().ok())
        && let Ok(n) = cl.trim().parse::<u64>()
    {
        return n;
    }
    0
}

fn read_mp4_dimensions(data: &[u8]) -> (i32, i32) {
    if data.len() < 24 || &data[4..8] != b"ftyp" {
        return (0, 0);
    }
    let mut from = 8;
    while from + 4 < data.len() {
        let Some(pos) = data[from..].windows(4).position(|w| w == b"tkhd") else {
            break;
        };
        let start = from + pos - 4;
        from = start + 8;
        if start + 4 > data.len() {
            break;
        }
        let n = i32::from_be_bytes(data[start..start + 4].try_into().unwrap()) as usize;
        if (n == 92 || n == 104) && start + n <= data.len() {
            let w = u16::from_be_bytes([data[start + n - 8], data[start + n - 7]]) as i32;
            let h = u16::from_be_bytes([data[start + n - 4], data[start + n - 3]]) as i32;
            if (1..=16384).contains(&w) && (1..=16384).contains(&h) {
                return (w, h);
            }
        }
    }
    (0, 0)
}

fn read_mp4_seconds(data: &[u8]) -> f64 {
    if data.len() < 32 || &data[4..8] != b"ftyp" {
        return 0.0;
    }
    let Some(pos) = data[8..].windows(4).position(|w| w == b"mvhd") else {
        return 0.0;
    };
    let box_data = &data[8 + pos - 4..];
    if box_data.len() < 28 || box_data[8] > 1 {
        return 0.0;
    }
    let wide = box_data[8] == 1;
    let offset = if wide { 28 } else { 20 };
    let len = i32::from_be_bytes(box_data[0..4].try_into().unwrap()) as usize;
    if len < (if wide { 40 } else { 28 }) || len > box_data.len() {
        return 0.0;
    }
    let scale = u32::from_be_bytes(box_data[offset..offset + 4].try_into().unwrap());
    let ticks = if wide {
        u64::from_be_bytes(box_data[offset + 4..offset + 12].try_into().unwrap())
    } else {
        u32::from_be_bytes(box_data[offset + 4..offset + 8].try_into().unwrap()) as u64
    };
    if scale == 0 || ticks == (if wide { u64::MAX } else { u32::MAX as u64 }) {
        return 0.0;
    }
    let secs = ticks as f64 / scale as f64;
    if secs > 0.0 && secs < 300_000_000.0 { secs } else { 0.0 }
}

#[cfg(test)]
mod gallery_tests {
    use super::*;

    #[tokio::test]
    async fn failed_image_aborts_blocked_sibling_and_preserves_cause() {
        let mut tasks = tokio::task::JoinSet::new();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tasks.spawn(async move {
            let _tx = tx;
            std::future::pending().await
        });
        tasks.spawn(async { Err(EngineError::msg("image failed")) });
        let cancel = CancellationToken::new();
        let error = tokio::time::timeout(Duration::from_secs(2), finish_gallery_tasks(tasks, &cancel))
            .await.unwrap().unwrap_err();
        assert_eq!(error.to_string(), "image failed");
        assert!(rx.await.is_err());
        assert!(!cancel.is_cancelled());
    }
}
