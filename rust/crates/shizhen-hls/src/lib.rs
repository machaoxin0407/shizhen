use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aes::Aes128;
use async_trait::async_trait;
use cbc::cipher::block_padding::Pkcs7;
use cbc::cipher::{BlockDecryptMut, KeyIvInit};
use futures_util::stream::{self, StreamExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shizhen_direct::accepts_url;
use shizhen_direct::throttle::BandwidthLimiter;
use shizhen_model::{ClipRange, EngineError, MediaKind, ProbeResult, Quality, Result, Target, Transfer, display};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use url::Url;

pub const MANIFEST_LIMIT: usize = 2 * 1024 * 1024;
pub const SEGMENT_LIMIT: usize = 32 * 1024 * 1024;
const HLS_CONCURRENCY: usize = 4;

type Aes128CbcDec = cbc::Decryptor<Aes128>;

#[async_trait]
pub trait PageReader: Send + Sync {
    fn available(&self) -> bool;
    async fn read(&self, address: &Url, limit: usize, offset: Option<u64>) -> Result<Vec<u8>>;
    async fn cookie_header(&self, _address: &Url) -> Option<String> {
        None
    }
    async fn netscape_cookies(&self, _address: &Url) -> Option<String> {
        None
    }
    fn release(&self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageKind {
    Hls,
    Dash,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsKey {
    pub uri: Url,
    pub explicit_iv: Option<[u8; 16]>,
}

#[derive(Debug, Clone)]
pub struct HlsVariant {
    pub url: Url,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub bitrate: i64,
    pub audio: Option<Url>,
    pub codec: String,
}

impl HlsVariant {
    pub fn pixels(&self) -> i32 {
        self.width.min(self.height)
    }
}

#[derive(Debug, Clone)]
pub struct HlsSegment {
    pub url: Url,
    pub offset: Option<u64>,
    pub length: usize,
    pub is_map: bool,
    pub start_time: f64,
    pub duration: f64,
    pub key: Option<HlsKey>,
    pub sequence: u64,
}

impl HlsSegment {
    pub fn identity(&self) -> String {
        // Signed URLs (including key URLs) rotate when the browser reconnects.
        format!(
            "{}{} {:?}+{} #{}",
            self.url.origin().ascii_serialization(),
            self.url.path(),
            self.offset,
            self.length,
            self.sequence,
        )
    }
}

#[derive(Debug, Clone, Default)]
pub struct HlsDocument {
    pub variants: Vec<HlsVariant>,
    pub pieces: Vec<HlsSegment>,
    pub duration: f64,
    pub is_encrypted: bool,
    hint: i32,
}

pub fn identify_page_media(url: &Url, content_type: &str) -> Option<PageKind> {
    let path = url.path().to_ascii_lowercase();
    let mime = content_type.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if path.ends_with(".m3u8") || mime.contains("mpegurl") {
        return Some(PageKind::Hls);
    }
    if path.ends_with(".mpd") || mime == "application/dash+xml" {
        return Some(PageKind::Dash);
    }
    if path.ends_with(".m4s")
        || path.ends_with(".ts")
        || path.ends_with(".m4a")
        || path.ends_with("/init.mp4")
        || path.ends_with("/index-init.mp4")
    {
        return None;
    }
    if path.ends_with(".mp4")
        || path.ends_with(".webm")
        || path.ends_with(".mov")
        || matches!(mime.as_str(), "video/mp4" | "video/webm" | "video/quicktime")
    {
        return Some(PageKind::File);
    }
    None
}

pub fn is_secondary_media(url: &Url) -> bool {
    let re = Regex::new(
        r"(?i)(?:^|[/_.-])(?:previews?|teasers?|ads?|preroll|promo|trailers?|adverts?|banners?|thumbs?|sprites?|_tpl_|300x250|480x480\.mp4\.m3u8)(?:[/_.-]|$)",
    )
    .unwrap();
    re.is_match(url.path())
}

impl HlsDocument {
    pub fn is_master(&self) -> bool {
        !self.variants.is_empty()
    }

    pub fn parse(origin: &Url, body: &str) -> Result<Self> {
        let trimmed_start = body.trim_start_matches(['\u{FEFF}', ' ', '\r', '\n', '\t']);
        if body.len() > MANIFEST_LIMIT || !trimmed_start.starts_with("#EXTM3U") {
            return Err(EngineError::msg("网页没有返回可识别的 HLS 播放清单。"));
        }
        let resolve = |relative: &str| -> Result<Url> {
            if relative.trim().is_empty() || relative.contains('\\') || relative.len() > 16384 {
                return Err(EngineError::msg("播放清单中包含不支持的媒体地址。"));
            }
            let resolved = origin
                .join(relative)
                .map_err(|_| EngineError::msg("播放清单中包含不支持的媒体地址。"))?;
            if !accepts_url(origin, &resolved) {
                return Err(EngineError::msg("播放清单中包含不支持的媒体地址。"));
            }
            Ok(resolved)
        };

        let height_re = Regex::new(r"(?i)(?:^|/)(\d{3,4})p(?:/|$)").unwrap();
        let mut doc = HlsDocument {
            hint: height_re
                .captures(origin.path())
                .and_then(|c| c[1].parse().ok())
                .unwrap_or(0),
            ..Default::default()
        };
        let mut audio_groups: HashMap<String, Url> = HashMap::new();
        let mut raw_choices: Vec<(HashMap<String, String>, Url)> = Vec::new();
        let mut pending: Option<HashMap<String, String>> = None;
        let mut pending_range: Option<String> = None;
        let mut pending_dur = 0.0f64;
        let mut sequence = 0u64;
        let mut current_key: Option<HlsKey> = None;
        let mut previous: Option<HlsSegment> = None;
        let mut ended = false;

        for raw_line in body.lines() {
            let line = raw_line.trim().trim_start_matches('\u{FEFF}');
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
                if let Ok(seq) = rest.trim().parse::<u64>() {
                    sequence = seq;
                }
            } else if line.starts_with("#EXT-X-KEY:") || line.starts_with("#EXT-X-SESSION-KEY:") {
                let attr = parse_attributes(line);
                let method = attr
                    .get("METHOD")
                    .map(|s| s.to_ascii_uppercase())
                    .unwrap_or_default();
                if method == "NONE" {
                    current_key = None;
                } else if method == "AES-128" {
                    let kf = attr.get("KEYFORMAT").map(String::as_str).unwrap_or("identity");
                    if !kf.eq_ignore_ascii_case("identity") {
                        return Err(EngineError::ProtectedMedia);
                    }
                    let Some(uri_raw) = attr.get("URI").filter(|s| !s.trim().is_empty()) else {
                        return Err(EngineError::ProtectedMedia);
                    };
                    let key_uri = resolve(uri_raw)?;
                    let iv = parse_iv(attr.get("IV").map(String::as_str))?;
                    doc.is_encrypted = true;
                    if line.starts_with("#EXT-X-KEY:") {
                        current_key = Some(HlsKey {
                            uri: key_uri,
                            explicit_iv: iv,
                        });
                    }
                } else {
                    return Err(EngineError::ProtectedMedia);
                }
            } else if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
                if pending_range.is_some() || pending.is_some() {
                    return Err(EngineError::msg("播放清单包含冲突的字节范围。"));
                }
                pending_range = Some(rest.trim().to_string());
            } else if line.starts_with("#EXT-X-PART:") || line.starts_with("#EXT-X-GAP") {
                return Err(EngineError::msg("此网页使用低延迟或缺片清单，暂不支持。"));
            } else if line.starts_with("#EXT-X-MAP:") {
                let attr = parse_attributes(line);
                let uri = resolve(attr.get("URI").map(String::as_str).unwrap_or(""))?;
                let mut map = build_segment(uri, attr.get("BYTERANGE").map(String::as_str), None)?;
                map.is_map = true;
                map.key = current_key.clone();
                map.sequence = sequence;
                doc.pieces.push(map);
            } else if line.starts_with("#EXT-X-MEDIA:") {
                let attr = parse_attributes(line);
                if attr.get("TYPE").map(String::as_str) == Some("AUDIO")
                    && let (Some(group), Some(uri_raw)) = (attr.get("GROUP-ID"), attr.get("URI"))
                    && (!audio_groups.contains_key(group)
                        || attr.get("DEFAULT").map(String::as_str) == Some("YES"))
                {
                    audio_groups.insert(group.clone(), resolve(uri_raw)?);
                }
            } else if line.starts_with("#EXT-X-STREAM-INF:") {
                pending = Some(parse_attributes(line));
            } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
                let dur = rest
                    .split(',')
                    .next()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(0.0);
                pending_dur = dur;
            } else if line == "#EXT-X-ENDLIST" {
                ended = true;
            } else if !line.starts_with('#') {
                let uri = resolve(line)?;
                if let Some(info) = pending.take() {
                    if pending_range.is_some() {
                        return Err(EngineError::msg("主清单不能指定分段字节范围。"));
                    }
                    raw_choices.push((info, uri));
                    pending_dur = 0.0;
                } else {
                    let start_time = doc.duration;
                    doc.duration += pending_dur;
                    let mut seg = build_segment(uri, pending_range.as_deref(), previous.as_ref())?;
                    seg.start_time = start_time;
                    seg.duration = pending_dur;
                    seg.key = current_key.clone();
                    seg.sequence = sequence;
                    sequence += 1;
                    pending_range = None;
                    pending_dur = 0.0;
                    previous = Some(seg.clone());
                    doc.pieces.push(seg);
                }
            }
            if raw_choices.len() > 100 || doc.pieces.len() > 60000 {
                return Err(EngineError::msg("播放清单过大，请选择较短的视频。"));
            }
        }
        if pending_range.is_some() || pending.is_some() {
            return Err(EngineError::msg("播放清单缺少分段地址。"));
        }

        for (info, url) in raw_choices {
            let mut width = 0i32;
            let mut height = 0i32;
            if let Some(res) = info.get("RESOLUTION") {
                let parts: Vec<&str> = res.split(['x', 'X']).collect();
                if parts.len() == 2 {
                    width = parts[0].parse().unwrap_or(0);
                    height = parts[1].parse().unwrap_or(0);
                }
            }
            if width > 16384 || height > 16384 {
                continue;
            }
            let codecs = info
                .get("CODECS")
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let codec = if codecs.contains("avc") {
                "H.264"
            } else if codecs.contains("hvc") || codecs.contains("hev") {
                "H.265"
            } else if codecs.contains("av01") {
                "AV1"
            } else {
                ""
            }
            .to_string();
            if width == 0 && height == 0 && codec.is_empty() && codecs.starts_with("mp4a") && !codecs.contains(',') {
                continue;
            }
            let bitrate = info
                .get("AVERAGE-BANDWIDTH")
                .or_else(|| info.get("BANDWIDTH"))
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let fps = info
                .get("FRAME-RATE")
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| v.round().clamp(0.0, 300.0) as i32)
                .unwrap_or(0);
            let linked_audio = info.get("AUDIO").and_then(|g| audio_groups.get(g)).cloned();
            doc.variants.push(HlsVariant {
                url,
                width,
                height,
                fps,
                bitrate,
                audio: linked_audio,
                codec,
            });
        }

        if doc.is_master() {
            if !doc.pieces.is_empty() {
                return Err(EngineError::msg("混合播放清单格式无效。"));
            }
            doc.variants.sort_by(|a, b| {
                b.pixels()
                    .cmp(&a.pixels())
                    .then_with(|| b.fps.cmp(&a.fps))
                    .then_with(|| (b.codec == "H.264").cmp(&(a.codec == "H.264")))
                    .then_with(|| b.bitrate.cmp(&a.bitrate))
            });
            let mut deduped: Vec<HlsVariant> = Vec::new();
            for v in doc.variants.drain(..) {
                let kbps = if v.pixels() == 0 { (v.bitrate + 500) / 1000 } else { 0 };
                if !deduped.iter().any(|x| {
                    x.pixels() == v.pixels()
                        && (if x.pixels() == 0 { (x.bitrate + 500) / 1000 } else { 0 }) == kbps
                }) {
                    deduped.push(v);
                }
            }
            let top_has_px = deduped.first().is_some_and(|v| v.pixels() > 0);
            doc.variants = deduped
                .into_iter()
                .filter(|v| v.pixels() > 0 || !top_has_px)
                .collect();
        } else {
            if previous.is_none() {
                return Err(EngineError::msg("播放清单未提供可用的视频分段。"));
            }
            if !ended {
                return Err(EngineError::msg("播放清单仍在更新，暂不支持直播。请在回放发布后再试。"));
            }
        }
        Ok(doc)
    }

    pub fn choices(&self) -> Vec<Quality> {
        if !self.is_master() {
            let height_re = Regex::new(r"(?i)(?:^|/)(\d{3,4})p(?:/|$)").unwrap();
            let pixels = if self.hint > 0 {
                self.hint
            } else {
                self.pieces
                    .first()
                    .and_then(|p| height_re.captures(p.url.path()))
                    .and_then(|c| c[1].parse().ok())
                    .unwrap_or(0)
            };
            let bytes = if self.pieces.iter().all(|p| p.offset.is_some()) {
                self.pieces.iter().map(|p| p.length as u64).sum()
            } else {
                0
            };
            return vec![Quality {
                selector: "web-0".to_string(),
                pixels,
                resolution: String::new(),
                container: "MP4".to_string(),
                bytes,
                estimated: false,
                fps: 0,
                separate_audio: false,
                codec: String::new(),
                share_key: String::new(),
                convert_from: 0,
                kbps: 0,
                kind: MediaKind::Video,
                audio_format: String::new(),
            }];
        }
        self.variants
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let bytes = if self.duration > 0.0 && self.duration < 1_000_000.0 {
                    ((v.bitrate as f64) * self.duration / 8.0) as u64
                } else {
                    0
                };
                Quality {
                    selector: format!("web-{i}"),
                    pixels: v.pixels(),
                    resolution: if v.pixels() > 0 {
                        format!("{} × {}", v.width, v.height)
                    } else {
                        String::new()
                    },
                    container: "MP4".to_string(),
                    bytes,
                    estimated: true,
                    fps: v.fps,
                    separate_audio: v.audio.is_some(),
                    codec: v.codec.clone(),
                    share_key: String::new(),
                    convert_from: 0,
                    kbps: if v.pixels() == 0 {
                        ((v.bitrate + 500) / 1000) as i32
                    } else {
                        0
                    },
                    kind: MediaKind::Video,
                    audio_format: String::new(),
                }
            })
            .collect()
    }
}

pub fn select_clip_pieces(doc: &HlsDocument, clip: Option<&ClipRange>) -> Result<(Vec<HlsSegment>, f64)> {
    let Some(c) = clip.filter(|c| c.is_valid()) else {
        return Ok((doc.pieces.clone(), 0.0));
    };
    if doc.duration <= 0.0 {
        return Ok((doc.pieces.clone(), 0.0));
    }
    let mut selected = Vec::new();
    let mut first_start = None;
    for piece in &doc.pieces {
        if piece.is_map {
            selected.push(piece.clone());
            continue;
        }
        let end = piece.start_time + piece.duration;
        if end <= c.start_seconds {
            continue;
        }
        if let Some(clip_end) = c.end_seconds
            && piece.start_time >= clip_end
        {
            continue;
        }
        if first_start.is_none() {
            first_start = Some(piece.start_time);
        }
        selected.push(piece.clone());
    }
    let Some(fs) = first_start else {
        return Err(EngineError::msg("截取时间段超出了网页视频的实际时长。"));
    };
    Ok((selected, fs))
}

pub fn decrypt_aes128(
    cipher: &[u8],
    key: &[u8],
    explicit_iv: Option<[u8; 16]>,
    sequence: u64,
) -> Result<Vec<u8>> {
    if key.len() != 16 {
        return Err(EngineError::msg("播放清单的 AES-128 密钥长度无效（需为 16 字节），已停止保存。"));
    }
    if cipher.len() < 16 || !cipher.len().is_multiple_of(16) {
        return Err(EngineError::msg("AES-128 加密分段长度无效，无法解密。"));
    }
    let iv = explicit_iv.unwrap_or_else(|| {
        let mut buf = [0u8; 16];
        buf[8..16].copy_from_slice(&sequence.to_be_bytes());
        buf
    });
    let mut buf = cipher.to_vec();
    let dec = Aes128CbcDec::new_from_slices(key, &iv)
        .map_err(|_| EngineError::msg("AES-128 密钥初始化失败。"))?;
    let plain = dec
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| EngineError::msg("AES-128 分段解密失败，密钥可能已失效或该内容受其他方式保护。"))?;
    Ok(plain.to_vec())
}

pub fn detect_track_type(start: &[u8], audio: bool) -> Result<&'static str> {
    if start.len() > 12 && (&start[4..8] == b"ftyp" || &start[4..8] == b"styp") {
        return Ok("mov");
    }
    if audio && start.len() > 2 && start[0] == 0xff && (start[1] & 0xf0) == 0xf0 {
        return Ok("aac");
    }
    if (start.len() > 188 && start[0] == 0x47 && start[188] == 0x47) || start.starts_with(b"ID3") {
        return Ok("mpegts");
    }
    Err(EngineError::msg("分段内容不是可用的音视频。请选择其他播放源或重新打开网页。"))
}

#[derive(Clone)]
pub struct PageMedia {
    pub address: Url,
    pub kind: PageKind,
    pub title: String,
    pub reader: Arc<dyn PageReader>,
    pub manifest: Option<HlsDocument>,
    pub headers: Option<HashMap<String, String>>,
}

impl std::fmt::Debug for PageMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageMedia")
            .field("address", &self.address)
            .field("kind", &self.kind)
            .field("title", &self.title)
            .field("manifest", &self.manifest)
            .finish()
    }
}

impl PageMedia {
    pub async fn get_hls(&self, url: &Url) -> Result<HlsDocument> {
        if !self.reader.available() {
            return Err(EngineError::msg("网页会话已结束。请重新识别原网页并选择视频。"));
        }
        let bytes = self.reader.read(url, MANIFEST_LIMIT, None).await?;
        let text = String::from_utf8(bytes)
            .map_err(|_| EngineError::msg("网页没有返回可识别的 HLS 播放清单。"))?;
        HlsDocument::parse(url, &text)
    }

    pub async fn inspect(&mut self, target: &Target) -> Result<ProbeResult> {
        if self.manifest.is_none() {
            self.manifest = Some(self.get_hls(&self.address).await?);
        }
        let mut list = self.manifest.clone().unwrap();
        if !list.variants.is_empty() && list.duration == 0.0
            && let Ok(child) = self.get_hls(&list.variants[0].url).await
        {
            list.duration = child.duration;
            self.manifest = Some(list.clone());
        }
        let mut choices = list.choices();
        if !choices.is_empty() {
            choices.push(Quality {
                selector: "web-audio".to_string(),
                pixels: 0,
                resolution: String::new(),
                container: "M4A".to_string(),
                bytes: 0,
                estimated: true,
                fps: 0,
                separate_audio: false,
                codec: String::new(),
                share_key: String::new(),
                convert_from: 0,
                kbps: 0,
                kind: MediaKind::Audio,
                audio_format: "original".to_string(),
            });
            choices.push(Quality {
                selector: "web-audio-mp3".to_string(),
                pixels: 0,
                resolution: String::new(),
                container: "MP3".to_string(),
                bytes: 0,
                estimated: true,
                fps: 0,
                separate_audio: false,
                codec: "MP3".to_string(),
                share_key: String::new(),
                convert_from: 0,
                kbps: 0,
                kind: MediaKind::Audio,
                audio_format: "mp3".to_string(),
            });
        }
        Ok(ProbeResult {
            title: if !self.title.is_empty() {
                self.title.clone()
            } else {
                target.url.clone()
            },
            author: "网页视频".to_string(),
            duration: display::duration(list.duration),
            thumbnail: String::new(),
            formats: choices,
            entries: vec![],
            has_more: false,
            duration_seconds: list.duration,
            has_subtitles: false,
            subtitle_tracks: vec![],
            has_danmaku: false,
            direct: None,
            gallery_items: None,
            gallery_music_url: None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct FetchedTrack {
    pub path: PathBuf,
    pub track_type: String,
    pub offset_seconds: f64,
}

#[derive(Serialize, Deserialize)]
struct HlsCheckpoint {
    identity: String,
    count: usize,
    length: u64,
}

async fn fetch_segment_with_retry(
    reader: &dyn PageReader,
    part: &HlsSegment,
    limiter: &BandwidthLimiter,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let mut last_err = None;
    for attempt in 0..3u8 {
        if cancel.is_cancelled() {
            return Err(EngineError::msg("已暂停下载。"));
        }
        if !reader.available() {
            return Err(EngineError::msg("网页会话已结束。请重新识别原网页并选择视频。"));
        }
        let res = tokio::select! {
            _ = cancel.cancelled() => return Err(EngineError::msg("已暂停下载。")),
            r = reader.read(&part.url, part.length, part.offset) => r,
        };
        match res {
            Ok(bytes) => {
                limiter.acquire(bytes.len(), cancel).await?;
                return Ok(bytes);
            }
            Err(err) => {
                let msg = err.to_string();
                let fatal = msg.contains("会话已结束")
                    || msg.contains("已过期")
                    || msg.contains("过大")
                    || msg.contains("文本或图片")
                    || msg.contains("字节范围")
                    || msg.contains("不支持的地址");
                last_err = Some(err);
                if fatal || attempt == 2 {
                    break;
                }
                let wait_ms = if attempt == 0 { 600 } else { 1500 };
                tokio::select! {
                    _ = cancel.cancelled() => return Err(EngineError::msg("已暂停下载。")),
                    _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| EngineError::msg("网页无法读取该分段。")))
}

async fn flush_hls_checkpoint(
    output: &mut tokio::fs::File,
    marker: &Path,
    identity: &str,
    written_count: usize,
    offset: u64,
) {
    let _ = output.flush().await;
    let cp = HlsCheckpoint {
        identity: identity.to_string(),
        count: written_count,
        length: offset,
    };
    let tmp = marker.with_extension("json.tmp");
    if let Ok(json) = serde_json::to_string(&cp)
        && std::fs::write(&tmp, json).is_ok()
    {
        let _ = std::fs::rename(&tmp, marker);
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn fetch_hls_track(
    reader: &dyn PageReader,
    pieces: &[HlsSegment],
    first_start: f64,
    work: &Path,
    audio_track: bool,
    total_pieces: usize,
    expected_bytes: u64,
    completed_so_far: &mut usize,
    bytes_so_far: &mut u64,
    received_so_far: &mut u64,
    timer: Instant,
    key_cache: &mut HashMap<String, Vec<u8>>,
    limiter: &BandwidthLimiter,
    cancel: &CancellationToken,
    progress: &(dyn Fn(Transfer) + Send + Sync),
) -> Result<FetchedTrack> {
    let path = work.join(if audio_track {
        "clip.web-audio.bin"
    } else {
        "clip.web-video.bin"
    });
    let marker = work.join(if audio_track {
        "clip.web-audio.bin.json"
    } else {
        "clip.web-video.bin.json"
    });

    let mut hasher = Sha256::new();
    for (i, p) in pieces.iter().enumerate() {
        if i > 0 {
            hasher.update(b"\n");
        }
        hasher.update(p.identity().as_bytes());
    }
    let identity = hex::encode_upper(hasher.finalize());

    let mut start = 0usize;
    let mut offset = 0u64;
    if let (Ok(raw), Ok(meta)) = (std::fs::read_to_string(&marker), std::fs::metadata(&path))
        && let Ok(old) = serde_json::from_str::<HlsCheckpoint>(&raw)
        && old.identity == identity
        && old.count > 0
        && old.count <= pieces.len()
        && old.length > 0
        && old.length <= meta.len()
    {
        start = old.count;
        offset = old.length;
    }

    *completed_so_far += start;
    *bytes_so_far += offset;

    let mut output = tokio::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .await
        .map_err(|_| EngineError::msg("无法打开网页分段临时文件。"))?;
    output
        .set_len(offset)
        .await
        .map_err(|_| EngineError::msg("无法调整临时文件长度。"))?;
    let mut track_type = String::new();
    if start > 0 {
        output.seek(std::io::SeekFrom::Start(0)).await.ok();
        let mut prefix = vec![0u8; offset.min(512) as usize];
        output
            .read_exact(&mut prefix)
            .await
            .map_err(|_| EngineError::msg("读取已保存的分段头部失败。"))?;
        track_type = detect_track_type(&prefix, audio_track)?.to_string();
    }
    output
        .seek(std::io::SeekFrom::Start(offset))
        .await
        .map_err(|_| EngineError::msg("定位临时文件失败。"))?;

    // Ordered 4-way concurrent sliding window: downloads up to 4 segments simultaneously
    // while writing strictly in ascending sequence and batching disk checkpoints.
    let fetch_cancel = cancel.child_token();
    let mut written_count = start;
    let mut last_cp_written = start;
    let mut last_cp_time = Instant::now();

    let mut stream = Box::pin(
        stream::iter(start..pieces.len())
            .map(|index| {
                let fc = fetch_cancel.clone();
                let part = &pieces[index];
                async move {
                    let res = fetch_segment_with_retry(reader, part, limiter, &fc).await;
                    (index, res)
                }
            })
            .buffered(HLS_CONCURRENCY),
    );

    let loop_result: Result<()> = async {
        while let Some((index, res)) = stream.next().await {
            let part = &pieces[index];
            if cancel.is_cancelled() {
                return Err(EngineError::msg("已暂停下载。"));
            }
            let mut block = res?;
            if part.offset.is_some() && block.len() != part.length {
                return Err(EngineError::msg("网站返回的视频分段长度与清单不一致，已停止保存。"));
            }
            if block.len() < 4 || block.len() > SEGMENT_LIMIT {
                return Err(EngineError::msg("视频分段为空或过大，请重新选择播放源。"));
            }
            if let Some(ref key) = part.key {
                let key_bytes = if let Some(cached) = key_cache.get(key.uri.as_str()) {
                    cached.clone()
                } else {
                    let raw_key = reader.read(&key.uri, 64, None).await?;
                    if raw_key.len() != 16 {
                        return Err(EngineError::msg("播放清单的 AES-128 密钥长度无效（需为 16 字节），已停止保存。"));
                    }
                    key_cache.insert(key.uri.to_string(), raw_key.clone());
                    raw_key
                };
                block = decrypt_aes128(&block, &key_bytes, key.explicit_iv, part.sequence)?;
                if block.len() < 4 {
                    return Err(EngineError::msg("解密后的视频分段无效。"));
                }
            }
            if index == 0 {
                track_type = detect_track_type(&block, audio_track)?.to_string();
            }
            if track_type == "mpegts"
                && !block.starts_with(b"ID3")
                && (block.len() <= 188 || block[0] != 0x47 || block[188] != 0x47)
            {
                return Err(EngineError::msg("网页没有返回完整的视频分段。请重试。"));
            }
            if track_type == "mov" && index > 0 && block.len() >= 8 && (block[0] == b'<' || block[0] == b'{') {
                return Err(EngineError::msg("网页分段不可用，请重试。"));
            }
            output
                .write_all(&block)
                .await
                .map_err(|_| EngineError::msg("写入分段失败，请检查磁盘空间。"))?;
            offset += block.len() as u64;
            written_count = index + 1;

            if written_count - last_cp_written >= 8
                || last_cp_time.elapsed() >= Duration::from_millis(1500)
                || written_count == pieces.len()
            {
                flush_hls_checkpoint(&mut output, &marker, &identity, written_count, offset).await;
                last_cp_written = written_count;
                last_cp_time = Instant::now();
            }

            *bytes_so_far += block.len() as u64;
            *received_so_far += block.len() as u64;
            *completed_so_far += 1;
            let speed = *received_so_far as f64 / timer.elapsed().as_secs_f64().max(0.1);
            let total = if *completed_so_far == total_pieces {
                *bytes_so_far
            } else if expected_bytes > *bytes_so_far {
                expected_bytes
            } else {
                0
            };
            let rem = total_pieces.saturating_sub(*completed_so_far) as f64;
            let eta = if *completed_so_far > 0 && speed > 0.0 {
                ((rem * (*bytes_so_far as f64) / (*completed_so_far as f64)) / speed).clamp(0.0, 2_592_000.0) as u64
            } else {
                0
            };
            progress(Transfer {
                percent: 98.0 * (*completed_so_far as f64) / (total_pieces.max(1) as f64),
                bytes: *bytes_so_far,
                total,
                speed,
                eta,
                ..Default::default()
            });
        }
        Ok(())
    }
    .await;

    fetch_cancel.cancel();
    drop(stream);
    if written_count > last_cp_written {
        flush_hls_checkpoint(&mut output, &marker, &identity, written_count, offset).await;
    } else {
        let _ = output.flush().await;
    }
    loop_result?;

    Ok(FetchedTrack {
        path,
        track_type,
        offset_seconds: first_start,
    })
}

fn parse_attributes(line: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some((_, rest)) = line.split_once(':') else {
        return map;
    };
    let re = Regex::new(r#"(?:^|,)\s*([A-Za-z0-9-]+)=("[^"]*"|[^,]*)"#).unwrap();
    for cap in re.captures_iter(rest) {
        let key = cap[1].to_ascii_uppercase();
        let val = cap[2].trim().trim_matches('"').to_string();
        map.insert(key, val);
    }
    map
}

fn parse_iv(raw: Option<&str>) -> Result<Option<[u8; 16]>> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some(hex_part) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) else {
        return Err(EngineError::msg("播放清单的 AES-128 IV 格式无效。"));
    };
    if hex_part.is_empty() || hex_part.len() > 32 || !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(EngineError::msg("播放清单的 AES-128 IV 格式无效。"));
    }
    let padded = format!("{hex_part:0>32}");
    let bytes = hex::decode(padded).map_err(|_| EngineError::msg("播放清单的 AES-128 IV 格式无效。"))?;
    let mut out = [0u8; 16];
    out.copy_from_slice(&bytes);
    Ok(Some(out))
}

fn build_segment(url: Url, range: Option<&str>, previous: Option<&HlsSegment>) -> Result<HlsSegment> {
    let Some(range_str) = range else {
        return Ok(HlsSegment {
            url,
            offset: None,
            length: SEGMENT_LIMIT,
            is_map: false,
            start_time: 0.0,
            duration: 0.0,
            key: None,
            sequence: 0,
        });
    };
    let parts: Vec<&str> = range_str.split('@').collect();
    if parts.len() > 2 {
        return Err(EngineError::msg("播放清单的字节范围无效或分段过大。"));
    }
    let length: usize = parts[0]
        .parse()
        .ok()
        .filter(|&v| v > 0 && v <= SEGMENT_LIMIT)
        .ok_or_else(|| EngineError::msg("播放清单的字节范围无效或分段过大。"))?;
    let offset: u64 = if parts.len() == 2 {
        parts[1]
            .parse()
            .map_err(|_| EngineError::msg("播放清单的分段起始位置无效。"))?
    } else if let Some(prev) = previous
        && let Some(prev_off) = prev.offset
        && prev.url.as_str() == url.as_str()
    {
        prev_off + prev.length as u64
    } else {
        return Err(EngineError::msg("播放清单未指定连续分段的起始位置。"));
    };
    if offset > u64::MAX - length as u64 {
        return Err(EngineError::msg("播放清单的字节范围过大。"));
    }
    Ok(HlsSegment {
        url,
        offset: Some(offset),
        length,
        is_map: false,
        start_time: 0.0,
        duration: 0.0,
        key: None,
        sequence: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ConcurrentMockReader {
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl PageReader for ConcurrentMockReader {
        fn available(&self) -> bool {
            true
        }
        async fn read(&self, address: &Url, _limit: usize, _offset: Option<u64>) -> Result<Vec<u8>> {
            let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(45)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);

            let idx: u8 = address
                .path()
                .trim_start_matches("/seg-")
                .trim_end_matches(".ts")
                .parse()
                .unwrap_or(0);
            // Valid 2-packet MPEG-TS block (376 bytes: 0x47 sync byte at 0 and 188)
            let mut pkt = vec![idx; 376];
            pkt[0] = 0x47;
            pkt[188] = 0x47;
            Ok(pkt)
        }
        fn release(&self) {}
    }

    #[tokio::test]
    async fn fetch_hls_track_runs_4way_concurrently_preserves_order_and_resumes() {
        let dir = std::env::temp_dir().join(format!("sz-hls-conc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut pieces: Vec<HlsSegment> = (0..8u8)
            .map(|i| HlsSegment {
                url: Url::parse(&format!("https://cdn.example.com/seg-{i}.ts?token=old&exp=10")).unwrap(),
                offset: None,
                length: SEGMENT_LIMIT,
                is_map: false,
                start_time: (i as f64) * 2.0,
                duration: 2.0,
                key: None,
                sequence: i as u64,
            })
            .collect();

        let reader = ConcurrentMockReader {
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
        };
        let limiter = BandwidthLimiter::unlimited();
        let cancel = CancellationToken::new();
        let mut completed = 0;
        let mut bytes = 0;
        let mut received = 0;
        let mut keys = HashMap::new();

        let track = fetch_hls_track(
            &reader,
            &pieces,
            0.0,
            &dir,
            false,
            pieces.len(),
            0,
            &mut completed,
            &mut bytes,
            &mut received,
            Instant::now(),
            &mut keys,
            &limiter,
            &cancel,
            &|_| {},
        )
        .await
        .expect("hls concurrent fetch ok");

        assert!(
            reader.max_in_flight.load(Ordering::SeqCst) >= 3,
            "expected concurrent HLS reads, max_in_flight={}",
            reader.max_in_flight.load(Ordering::SeqCst)
        );
        assert_eq!(completed, 8);
        let data = std::fs::read(&track.path).unwrap();
        assert_eq!(data.len(), 8 * 376);
        for i in 0..8usize {
            assert_eq!(data[i * 376], 0x47);
            assert_eq!(data[i * 376 + 1], i as u8, "segment {i} out of order");
        }

        // A new session signs every segment again. No media should be requested twice.
        for part in &mut pieces {
            let original = part.identity();
            part.url.set_query(Some("token=new&exp=20"));
            assert_eq!(original, part.identity());
            let mut changed = part.clone();
            changed.sequence += 1;
            assert_ne!(original, changed.identity());
            changed = part.clone();
            changed.offset = Some(1);
            assert_ne!(original, changed.identity());
        }
        let calls_before = reader.calls.load(Ordering::SeqCst);
        let mut c2 = 0;
        let mut b2 = 0;
        let mut r2 = 0;
        let _ = fetch_hls_track(
            &reader,
            &pieces,
            0.0,
            &dir,
            false,
            pieces.len(),
            0,
            &mut c2,
            &mut b2,
            &mut r2,
            Instant::now(),
            &mut keys,
            &limiter,
            &cancel,
            &|_| {},
        )
        .await
        .expect("hls checkpoint resume ok");
        assert_eq!(reader.calls.load(Ordering::SeqCst), calls_before);
        assert_eq!(c2, 8);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
