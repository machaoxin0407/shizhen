use std::collections::HashSet;

use regex::Regex;
use serde_json::Value;
use shizhen_model::{EngineError, GalleryItem, MediaKind, Part, ProbeResult, Quality, Result, Target, display};
use url::Url;

use crate::urls::{Site, in_zone, media_url, secure, web_address};

#[derive(Debug, Clone)]
pub struct PublicStream {
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub codec: String,
    pub size: u64,
    pub seconds: f64,
    pub locations: Vec<String>,
}

impl PublicStream {
    pub fn pixels(&self) -> i32 {
        self.width.min(self.height)
    }

    pub fn choice(&self, key: &str) -> Quality {
        let px = self.pixels();
        Quality {
            selector: "public".to_string(),
            pixels: px,
            resolution: if px > 0 {
                format!("{} × {}", self.width, self.height)
            } else {
                String::new()
            },
            container: "MP4".to_string(),
            bytes: self.size,
            estimated: false,
            fps: self.fps,
            separate_audio: false,
            codec: self.codec.clone(),
            share_key: key.to_string(),
            convert_from: 0,
            kbps: 0,
            kind: MediaKind::Video,
            audio_format: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PublicClip {
    pub index: i32,
    pub cover: String,
    pub streams: Vec<PublicStream>,
}

impl PublicClip {
    pub fn best_per_resolution(&self) -> Vec<PublicStream> {
        let has_px = self.streams.iter().any(|s| s.pixels() > 0);
        let mut by_px: Vec<(i32, PublicStream)> = Vec::new();
        for s in &self.streams {
            if has_px && s.pixels() <= 0 {
                continue;
            }
            let px = s.pixels();
            if let Some(pos) = by_px.iter().position(|(p, _)| *p == px) {
                let cur = &by_px[pos].1;
                let better = (s.fps, s.codec == "H.264", s.size) > (cur.fps, cur.codec == "H.264", cur.size);
                if better {
                    by_px[pos].1 = s.clone();
                }
            } else {
                by_px.push((px, s.clone()));
            }
        }
        by_px.sort_by(|a, b| b.0.cmp(&a.0));
        by_px.into_iter().map(|(_, s)| s).collect()
    }
}

#[derive(Debug, Clone)]
pub struct PublicShare {
    pub site: Site,
    pub id: String,
    pub title: String,
    pub author: String,
    pub clips: Vec<PublicClip>,
    pub images: Option<Vec<GalleryItem>>,
    pub music_url: Option<String>,
    pub audio_url: Option<String>,
    pub audio_ext: Option<String>,
    pub audio_seconds: f64,
    pub audio_cover: Option<String>,
}

impl PublicShare {
    pub fn clip_key(&self, clip: &PublicClip) -> String {
        format!("{:?}-{}-{}", self.site, self.id, clip.index)
    }
    pub fn audio_key(&self) -> String {
        format!("{:?}-{}-audio", self.site, self.id)
    }
    pub fn gallery_key(&self) -> String {
        format!("{:?}-{}-gallery", self.site, self.id)
    }

    pub fn select_clip(&self, target: &Target) -> Result<&PublicClip> {
        if let Some(item) = target.item {
            self.clips
                .iter()
                .find(|c| c.index == item)
                .ok_or_else(|| EngineError::msg("此条目已不可用，请重新解析分享链接。"))
        } else if self.clips.len() == 1 {
            Ok(&self.clips[0])
        } else {
            Err(EngineError::msg("请先选择要下载的实况片段。"))
        }
    }

    fn clip_title(&self, clip: &PublicClip) -> String {
        if clip.index > 0 {
            format!("{} · 实况 {}", self.title, clip.index)
        } else {
            self.title.clone()
        }
    }

    pub fn inspect(&self, target: &Target, page: usize) -> Result<ProbeResult> {
        if let Some(ref imgs) = self.images
            && !imgs.is_empty()
            && self.clips.is_empty()
            && target.item.is_none()
        {
            let fmt = Quality {
                selector: "gallery".to_string(),
                pixels: 0,
                resolution: String::new(),
                container: format!("共 {} 张", imgs.len()),
                bytes: 0,
                estimated: false,
                fps: 0,
                separate_audio: false,
                codec: String::new(),
                share_key: self.gallery_key(),
                convert_from: 0,
                kbps: 0,
                kind: MediaKind::Gallery,
                audio_format: String::new(),
            };
            return Ok(ProbeResult {
                title: self.title.clone(),
                author: self.author.clone(),
                duration: String::new(),
                thumbnail: imgs[0].url.clone(),
                formats: vec![fmt],
                entries: vec![],
                has_more: false,
                duration_seconds: 0.0,
                has_subtitles: false,
                subtitle_tracks: vec![],
                has_danmaku: false,
                direct: None,
                gallery_items: Some(imgs.clone()),
                gallery_music_url: self.music_url.clone(),
            });
        }

        if self.audio_url.as_deref().is_some_and(|s| !s.is_empty()) && self.clips.is_empty() {
            let ext = self
                .audio_ext
                .as_deref()
                .unwrap_or("m4a")
                .to_ascii_uppercase();
            let key = self.audio_key();
            let mk = |container: &str, codec: &str, af: &str| Quality {
                selector: "public-audio".to_string(),
                pixels: 0,
                resolution: String::new(),
                container: container.to_string(),
                bytes: 0,
                estimated: true,
                fps: 0,
                separate_audio: false,
                codec: codec.to_string(),
                share_key: key.clone(),
                convert_from: 0,
                kbps: 0,
                kind: MediaKind::Audio,
                audio_format: af.to_string(),
            };
            return Ok(ProbeResult {
                title: self.title.clone(),
                author: self.author.clone(),
                duration: display::duration(self.audio_seconds),
                thumbnail: self.audio_cover.clone().unwrap_or_default(),
                formats: vec![
                    mk(&ext, "", "original"),
                    mk("MP3", "MP3", "mp3"),
                    mk("FLAC", "FLAC", "flac"),
                ],
                entries: vec![],
                has_more: false,
                duration_seconds: self.audio_seconds,
                has_subtitles: false,
                subtitle_tracks: vec![],
                has_danmaku: false,
                direct: None,
                gallery_items: None,
                gallery_music_url: None,
            });
        }

        if self.clips.len() > 1 && target.item.is_none() {
            const PAGE_SIZE: usize = 40;
            let start = page * PAGE_SIZE;
            let parts: Vec<Part> = self
                .clips
                .iter()
                .skip(start)
                .take(PAGE_SIZE)
                .map(|c| Part {
                    index: c.index,
                    title: self.clip_title(c),
                    duration: display::duration(c.streams[0].seconds),
                    source: Target {
                        url: target.url.clone(),
                        item: Some(c.index),
                        from_page: false,
                    },
                })
                .collect();
            let has_more = self.clips.len() > start + parts.len();
            return Ok(ProbeResult {
                title: self.title.clone(),
                author: self.author.clone(),
                duration: String::new(),
                thumbnail: self.clips[0].cover.clone(),
                formats: vec![],
                entries: parts,
                has_more,
                duration_seconds: 0.0,
                has_subtitles: false,
                subtitle_tracks: vec![],
                has_danmaku: false,
                direct: None,
                gallery_items: None,
                gallery_music_url: None,
            });
        }

        let clip = self.select_clip(target)?;
        let key = self.clip_key(clip);
        let mut formats: Vec<Quality> = clip
            .best_per_resolution()
            .into_iter()
            .map(|s| s.choice(&key))
            .collect();
        if formats.len() == 1 && clip.index == 0 {
            let orig = formats[0].clone();
            for edge in [1080, 720, 480, 360] {
                if edge < orig.pixels {
                    let mut down = orig.clone();
                    down.convert_from = orig.pixels;
                    down.pixels = edge;
                    down.resolution = String::new();
                    down.codec = "H.264".to_string();
                    formats.push(down);
                }
            }
        }
        if !formats.is_empty() {
            let sk = formats[0].share_key.clone();
            formats.push(Quality {
                selector: "public".to_string(),
                pixels: 0,
                resolution: String::new(),
                container: "M4A".to_string(),
                bytes: 0,
                estimated: true,
                fps: 0,
                separate_audio: false,
                codec: "AAC".to_string(),
                share_key: sk.clone(),
                convert_from: 0,
                kbps: 0,
                kind: MediaKind::Audio,
                audio_format: "m4a".to_string(),
            });
            formats.push(Quality {
                selector: "public".to_string(),
                pixels: 0,
                resolution: String::new(),
                container: "MP3".to_string(),
                bytes: 0,
                estimated: true,
                fps: 0,
                separate_audio: false,
                codec: "MP3".to_string(),
                share_key: sk,
                convert_from: 0,
                kbps: 0,
                kind: MediaKind::Audio,
                audio_format: "mp3".to_string(),
            });
        }
        let secs = clip.streams[0].seconds;
        Ok(ProbeResult {
            title: self.clip_title(clip),
            author: self.author.clone(),
            duration: display::duration(secs),
            thumbnail: clip.cover.clone(),
            formats,
            entries: vec![],
            has_more: false,
            duration_seconds: secs,
            has_subtitles: false,
            subtitle_tracks: vec![],
            has_danmaku: false,
            direct: None,
            gallery_items: None,
            gallery_music_url: None,
        })
    }
}

pub fn parse_share_page(site: Site, id: &str, html: &str) -> Result<PublicShare> {
    match site {
        Site::Douyin => parse_douyin(id, html),
        Site::RedNote => parse_rednote(id, html),
        Site::Kuaishou => parse_kuaishou(id, html),
        Site::WeChat => parse_wechat(id, html),
        Site::Weibo => parse_weibo(id, html),
        Site::Xiaoyuzhou => parse_xiaoyuzhou(id, html),
        Site::Ximalaya => parse_ximalaya(id, html),
        _ => Err(EngineError::msg("不支持的平台分享页。")),
    }
}

// --- JSON navigation helpers ---

fn at<'a>(mut v: &'a Value, path: &[&str]) -> &'a Value {
    static NULL: Value = Value::Null;
    for k in path {
        match v.as_object().and_then(|o| o.get(*k)) {
            Some(child) => v = child,
            None => return &NULL,
        }
    }
    v
}

fn elems(v: &Value) -> Vec<&Value> {
    if let Some(arr) = v.as_array() {
        arr.iter().collect()
    } else if let Some(obj) = v.as_object() {
        obj.values().collect()
    } else {
        vec![]
    }
}

fn text_any(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        let s = val_str(at(v, &[k]));
        if !s.trim().is_empty() {
            return s;
        }
    }
    String::new()
}

fn val_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn int_any(v: &Value, keys: &[&str]) -> i32 {
    for k in keys {
        let c = at(v, &[k]);
        let num = c
            .as_f64()
            .or_else(|| c.as_str().and_then(|s| s.parse::<f64>().ok()));
        if let Some(d) = num
            && d.is_finite()
            && d > 0.0
            && d <= i32::MAX as f64
        {
            return d.round() as i32;
        }
    }
    0
}

fn is_true(v: &Value, key: &str) -> bool {
    at(v, &[key]).as_bool() == Some(true)
}

fn is_false(v: &Value, key: &str) -> bool {
    at(v, &[key]).as_bool() == Some(false)
}

fn first_non_empty<'a>(items: &[&'a str]) -> &'a str {
    items.iter().copied().find(|s| !s.trim().is_empty()).unwrap_or("")
}

pub fn extract_state_object(html: &str, marker: &str) -> Option<String> {
    let idx = html.find(marker)?;
    let bytes = html.as_bytes();
    let mut i = idx + marker.len();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'=' {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'[' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
    }
    if i >= bytes.len() || bytes[i] != b'{' {
        return None;
    }
    let mut depth = 0i32;
    let mut quoted = false;
    let mut escape = false;
    let mut out = String::new();
    let chars: Vec<(usize, char)> = html[i..].char_indices().collect();
    let mut k = 0;
    while k < chars.len() {
        let (rel, c) = chars[k];
        if quoted {
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                quoted = false;
            }
            out.push(c);
        } else if c == '"' {
            quoted = true;
            out.push(c);
        } else if c == '{' {
            depth += 1;
            out.push(c);
        } else if c == '}' {
            depth -= 1;
            out.push(c);
            if depth == 0 {
                return Some(out);
            }
        } else if c == 'u' && html[i + rel..].starts_with("undefined") {
            out.push_str("null");
            k += 9;
            continue;
        } else {
            out.push(c);
        }
        k += 1;
    }
    None
}

fn clean_thumb(raw: &str) -> String {
    let val = if raw.starts_with("//") {
        format!("https:{raw}")
    } else {
        raw.to_string()
    };
    let Ok(uri) = Url::parse(&val) else {
        return String::new();
    };
    if !web_address(&uri) {
        return String::new();
    }
    let h = uri.host_str().unwrap_or("").to_ascii_lowercase();
    let allowed = ["douyinpic.com", "douyinstatic.com", "byteimg.com", "xhscdn.com", "xiaohongshu.com"];
    if allowed.iter().any(|z| in_zone(&h, z)) {
        secure(&uri).to_string()
    } else {
        String::new()
    }
}

// --- 1. Douyin ---

fn parse_douyin(id: &str, html: &str) -> Result<PublicShare> {
    let json_str = extract_state_object(html, "_ROUTER_DATA")
        .ok_or_else(|| EngineError::msg("抖音分享页没有返回可读取的视频信息。请检查链接和访问权限。"))?;
    let root: Value = serde_json::from_str(&json_str)
        .map_err(|_| EngineError::msg("抖音分享页没有返回可读取的视频信息。请检查链接和访问权限。"))?;
    let item = elems(at(&root, &["loaderData"]))
        .into_iter()
        .flat_map(|v| elems(at(v, &["videoInfoRes", "item_list"])))
        .find(|v| text_any(v, &["aweme_id"]) == id)
        .ok_or_else(|| EngineError::msg("抖音分享页未提供该作品。请检查视频是否仍公开，或重新复制分享链接。"))?;

    if is_true(item, "prevent_download")
        || is_false(at(item, &["video_control"]), "allow_download")
        || is_true(at(item, &["status"]), "is_private")
    {
        return Err(EngineError::msg("此抖音作品已限制保存或访问。"));
    }

    let desc = text_any(item, &["desc", "share_title"]);
    let fallback_title = format!("抖音作品 {id}");
    let title = display::clean(first_non_empty(&[&desc, &fallback_title]), 260);
    let author = display::clean(&text_any(at(item, &["author"]), &["nickname"]), 80);

    let raw_images = elems(at(item, &["images"]));
    if !raw_images.is_empty() {
        let mut gallery = Vec::new();
        for (idx, img) in raw_images.into_iter().enumerate() {
            let mut urls = Vec::new();
            for u in elems(at(img, &["url_list"])) {
                if let Some(m) = media_url(&val_str(u), Site::Douyin)
                    && !urls.contains(&m)
                    && urls.len() < 4
                {
                    urls.push(m);
                }
            }
            if !urls.is_empty() {
                let first = urls.remove(0);
                gallery.push(GalleryItem {
                    index: (idx + 1) as i32,
                    url: first,
                    fallbacks: urls,
                    width: int_any(img, &["width"]),
                    height: int_any(img, &["height"]),
                    live_video_url: None,
                    label: format!("图 {}", idx + 1),
                });
            }
        }
        if !gallery.is_empty() {
            let music_url = elems(at(item, &["music", "play_url", "url_list"]))
                .into_iter()
                .find_map(|e| media_url(&val_str(e), Site::Douyin));
            return Ok(PublicShare {
                site: Site::Douyin,
                id: id.to_string(),
                title,
                author,
                clips: vec![],
                images: Some(gallery),
                music_url,
                audio_url: None,
                audio_ext: None,
                audio_seconds: 0.0,
                audio_cover: None,
            });
        }
        return Err(EngineError::msg("抖音图文作品未提供可读取的原图地址。"));
    }

    let video = at(item, &["video"]);
    if is_true(video, "has_drm") || int_any(video, &["drm_type"]) != 0 {
        return Err(EngineError::msg("视频受 DRM 保护，无法下载。"));
    }
    let dur = int_any(video, &["duration"]) as f64 / 1000.0;
    let mut formats = Vec::new();
    let mut push_play = |play: &Value, meta: &Value| {
        let mut urls = Vec::new();
        for u in elems(at(play, &["url_list"])) {
            if let Some(m) = media_url(&val_str(u), Site::Douyin)
                && !urls.contains(&m)
                && urls.len() < 5
            {
                urls.push(m);
            }
        }
        if urls.is_empty() {
            return;
        }
        formats.push(PublicStream {
            width: int_any(play, &["width"]),
            height: int_any(play, &["height"]),
            fps: int_any(meta, &["fps"]),
            codec: if is_true(meta, "is_h265") { "H.265".to_string() } else { String::new() },
            size: int_any(play, &["data_size"]).max(0) as u64,
            seconds: dur,
            locations: urls,
        });
    };
    for flow in elems(at(video, &["bit_rate"])) {
        if !is_true(flow, "is_drm") && int_any(flow, &["drm_type"]) == 0 {
            push_play(at(flow, &["play_addr"]), flow);
        }
    }
    push_play(at(video, &["play_addr"]), video);
    if formats.is_empty() {
        return Err(EngineError::msg("抖音分享页没有提供可播放的视频，请确认该作品允许公开访问。"));
    }
    let mut dedup = Vec::new();
    let mut seen = HashSet::new();
    for f in formats {
        if seen.insert(f.locations[0].clone()) && dedup.len() < 12 {
            dedup.push(f);
        }
    }
    let cover = elems(at(video, &["cover", "url_list"]))
        .first()
        .map(|v| clean_thumb(&val_str(v)))
        .unwrap_or_default();
    Ok(PublicShare {
        site: Site::Douyin,
        id: id.to_string(),
        title,
        author,
        clips: vec![PublicClip { index: 0, cover, streams: dedup }],
        images: None,
        music_url: None,
        audio_url: None,
        audio_ext: None,
        audio_seconds: 0.0,
        audio_cover: None,
    })
}

// --- 2. RedNote ---

fn red_streams(stream: &Value) -> Vec<PublicStream> {
    let mut out = Vec::new();
    for group in elems(stream) {
        for f in elems(group) {
            if is_true(f, "hasDrm") || int_any(f, &["drmType", "drm_type"]) > 0 {
                continue;
            }
            let fmt = text_any(f, &["format"]).to_ascii_lowercase();
            if !fmt.is_empty() && fmt != "mp4" {
                continue;
            }
            let mut urls = Vec::new();
            let mut add = |raw: &str| {
                if let Some(u) = media_url(raw, Site::RedNote)
                    && !urls.contains(&u)
                    && urls.len() < 5
                {
                    urls.push(u);
                }
            };
            add(&text_any(f, &["masterUrl", "master_url"]));
            for b in elems(at(f, &["backupUrls"])).into_iter().chain(elems(at(f, &["backup_urls"]))) {
                add(&val_str(b));
            }
            if urls.is_empty() {
                continue;
            }
            let codec = match text_any(f, &["videoCodec", "video_codec"]).to_ascii_lowercase().as_str() {
                "h264" | "avc" | "avc1" => "H.264",
                "h265" | "hevc" | "hvc1" => "H.265",
                "av1" => "AV1",
                _ => "",
            }
            .to_string();
            out.push(PublicStream {
                width: int_any(f, &["width"]),
                height: int_any(f, &["height"]),
                fps: int_any(f, &["fps"]),
                codec,
                size: int_any(f, &["size"]).max(0) as u64,
                seconds: int_any(f, &["duration", "videoDuration", "video_duration"]) as f64 / 1000.0,
                locations: urls,
            });
            if out.len() >= 24 {
                return out;
            }
        }
    }
    out
}

fn parse_rednote(id: &str, html: &str) -> Result<PublicShare> {
    let json_str = extract_state_object(html, "__INITIAL_STATE__")
        .ok_or_else(|| EngineError::msg("小红书分享页没有返回可读取的内容。请检查链接和访问权限。"))?;
    let root: Value = serde_json::from_str(&json_str)
        .map_err(|_| EngineError::msg("小红书分享页没有返回可读取的内容。"))?;
    let mut note = at(&root, &["noteData", "data", "noteData"]);
    if !note.is_object() {
        note = at(&root, &["note", "noteDetailMap", id, "note"]);
    }
    let actual_id = text_any(note, &["noteId", "note_id", "id"]);
    if !note.is_object() || (!actual_id.is_empty() && actual_id != id) {
        return Err(EngineError::msg("小红书未返回这条笔记。请在 App 里重新复制完整分享链接，并确认笔记可公开查看。"));
    }
    if is_true(at(note, &["shareInfo"]), "unShare") || is_true(note, "private") || is_false(note, "allowDownload") {
        return Err(EngineError::msg("笔记已限制分享或下载。"));
    }
    let media = at(note, &["video", "media"]);
    if int_any(at(media, &["video"]), &["drmType", "drm_type"]) != 0 {
        return Err(EngineError::msg("视频受 DRM 保护，无法下载。"));
    }
    let mut streams = red_streams(at(media, &["stream"]));
    if streams.is_empty() {
        let alt = text_any(at(note, &["video"]), &["mediaV2"]);
        if !alt.is_empty()
            && let Ok(alt_doc) = serde_json::from_str::<Value>(&alt)
        {
            if int_any(at(&alt_doc, &["video"]), &["drm_type", "drmType"]) != 0 {
                return Err(EngineError::msg("视频受 DRM 保护，无法下载。"));
            }
            streams = red_streams(at(&alt_doc, &["stream"]));
        }
    }
    let raw_title = text_any(note, &["title", "desc"]);
    let fallback = format!("小红书笔记 {id}");
    let title = display::clean(first_non_empty(&[&raw_title, &fallback]), 260);
    let author = display::clean(&text_any(at(note, &["user"]), &["nickName", "nickname"]), 80);
    let cover = clean_thumb(&text_any(at(note, &["cover"]), &["url", "urlDefault", "urlPre"]));

    if !streams.is_empty() {
        return Ok(PublicShare {
            site: Site::RedNote,
            id: id.to_string(),
            title,
            author,
            clips: vec![PublicClip { index: 0, cover, streams }],
            images: None,
            music_url: None,
            audio_url: None,
            audio_ext: None,
            audio_seconds: 0.0,
            audio_cover: None,
        });
    }

    if text_any(note, &["type"]) == "normal" {
        let mut clips = Vec::new();
        let mut images = Vec::new();
        for (idx, image) in elems(at(note, &["imageList"])).into_iter().enumerate() {
            let i = (idx + 1) as i32;
            let choices = if is_true(image, "livePhoto") || at(image, &["stream"]).is_object() {
                red_streams(at(image, &["stream"]))
            } else {
                vec![]
            };
            if !choices.is_empty() {
                clips.push(PublicClip {
                    index: i,
                    cover: clean_thumb(&text_any(image, &["url", "urlDefault"])),
                    streams: choices.clone(),
                });
            }
            let mut img_urls = Vec::new();
            let mut add_img = |raw: &str| {
                if let Some(u) = media_url(raw, Site::RedNote)
                    && !img_urls.contains(&u)
                    && img_urls.len() < 4
                {
                    img_urls.push(u);
                }
            };
            for info in elems(at(image, &["infoList"])) {
                if text_any(info, &["imageScene"]) == "WB_DFT" {
                    add_img(&text_any(info, &["url"]));
                }
            }
            add_img(&text_any(image, &["urlDefault", "url", "urlPre"]));
            for info in elems(at(image, &["infoList"])) {
                add_img(&text_any(info, &["url"]));
            }
            if !img_urls.is_empty() {
                let first = img_urls.remove(0);
                let live_url = choices.first().and_then(|s| s.locations.first()).cloned();
                images.push(GalleryItem {
                    index: i,
                    url: first,
                    fallbacks: img_urls,
                    width: int_any(image, &["width"]),
                    height: int_any(image, &["height"]),
                    label: if live_url.is_some() { format!("实况 {i}") } else { format!("图 {i}") },
                    live_video_url: live_url,
                });
            }
        }
        if !images.is_empty() {
            return Ok(PublicShare {
                site: Site::RedNote,
                id: id.to_string(),
                title,
                author,
                clips: vec![],
                images: Some(images),
                music_url: None,
                audio_url: None,
                audio_ext: None,
                audio_seconds: 0.0,
                audio_cover: None,
            });
        }
        if !clips.is_empty() {
            return Ok(PublicShare {
                site: Site::RedNote,
                id: id.to_string(),
                title,
                author,
                clips,
                images: None,
                music_url: None,
                audio_url: None,
                audio_ext: None,
                audio_seconds: 0.0,
                audio_cover: None,
            });
        }
        return Err(EngineError::msg("小红书笔记未提供可读取的原图或实况视频。"));
    }
    Err(EngineError::msg("笔记未提供可用媒体。请从小红书 App 重新复制分享链接。"))
}

// --- 3. Kuaishou ---

fn parse_kuaishou(id: &str, html: &str) -> Result<PublicShare> {
    let json_str = extract_state_object(html, "window.INIT_STATE")
        .or_else(|| extract_state_object(html, "INIT_STATE"))
        .or_else(|| extract_state_object(html, "window.pageData"))
        .ok_or_else(|| EngineError::msg("快手分享页未返回可读取的作品信息。请重新复制完整分享链接或点击「网页识别」。"))?;
    let root: Value = serde_json::from_str(&json_str)
        .map_err(|_| EngineError::msg("快手分享页数据格式异常。"))?;
    let photo = if at(&root, &["photo"]).is_object() {
        at(&root, &["photo"])
    } else if at(&root, &["video"]).is_object() {
        at(&root, &["video"])
    } else {
        elems(&root)
            .into_iter()
            .find_map(|v| {
                let p = at(v, &["photo"]);
                p.is_object().then_some(p)
            })
            .ok_or_else(|| EngineError::msg("快手分享页中未找到作品数据，请确认作品公开可访问。"))?
    };

    let cap = text_any(photo, &["caption", "title"]);
    let fallback = format!("快手作品 {id}");
    let title = display::clean(first_non_empty(&[&cap, &fallback]), 260);
    let u1 = text_any(photo, &["userName"]);
    let u2 = text_any(at(photo, &["author"]), &["name"]);
    let author = display::clean(first_non_empty(&[&u1, &u2]), 80);
    let cover = elems(at(photo, &["coverUrls"]))
        .first()
        .and_then(|v| media_url(&text_any(v, &["url"]), Site::Kuaishou))
        .or_else(|| media_url(&text_any(photo, &["coverUrl"]), Site::Kuaishou))
        .unwrap_or_default();

    let seconds = int_any(photo, &["duration"]) as f64 / 1000.0;
    let mut streams = Vec::new();
    for set in elems(at(photo, &["manifest", "adaptationSet"])) {
        for rep in elems(at(set, &["representation"])) {
            let mut urls = Vec::new();
            if let Some(u) = media_url(&text_any(rep, &["url"]), Site::Kuaishou) {
                urls.push(u);
            }
            for b in elems(at(rep, &["backupUrl"])) {
                if let Some(u) = media_url(&val_str(b), Site::Kuaishou)
                    && !urls.contains(&u)
                    && urls.len() < 5
                {
                    urls.push(u);
                }
            }
            if urls.is_empty() {
                continue;
            }
            let codec = if text_any(rep, &["qualityType", "videoCodec"]).to_ascii_lowercase().contains("265") {
                "H.265"
            } else {
                "H.264"
            }
            .to_string();
            streams.push(PublicStream {
                width: int_any(rep, &["width"]),
                height: int_any(rep, &["height"]),
                fps: int_any(rep, &["frameRate"]),
                codec,
                size: int_any(rep, &["fileSize"]).max(0) as u64,
                seconds,
                locations: urls,
            });
        }
    }
    if streams.is_empty() {
        let mut urls = Vec::new();
        for mv in elems(at(photo, &["mainMvUrls"])) {
            if let Some(u) = media_url(&text_any(mv, &["url"]), Site::Kuaishou) && !urls.contains(&u) {
                urls.push(u);
            }
        }
        if let Some(u) = media_url(&text_any(photo, &["videoUrl"]), Site::Kuaishou) && !urls.contains(&u) {
            urls.push(u);
        }
        if !urls.is_empty() {
            streams.push(PublicStream {
                width: int_any(photo, &["width"]),
                height: int_any(photo, &["height"]),
                fps: 0,
                codec: "H.264".to_string(),
                size: 0,
                seconds,
                locations: urls,
            });
        }
    }
    if !streams.is_empty() {
        return Ok(PublicShare {
            site: Site::Kuaishou,
            id: id.to_string(),
            title,
            author,
            clips: vec![PublicClip { index: 0, cover, streams: streams.into_iter().take(12).collect() }],
            images: None,
            music_url: None,
            audio_url: None,
            audio_ext: None,
            audio_seconds: 0.0,
            audio_cover: None,
        });
    }

    // Atlas gallery
    let atlas = if at(photo, &["ext_params", "atlas"]).is_object() {
        at(photo, &["ext_params", "atlas"])
    } else {
        at(photo, &["atlas"])
    };
    if atlas.is_object() {
        let cdns: Vec<String> = elems(at(atlas, &["cdnList"]))
            .into_iter()
            .map(|e| text_any(e, &["cdn"]))
            .filter(|s| !s.is_empty())
            .collect();
        let sizes = elems(at(atlas, &["size"]));
        let mut gallery = Vec::new();
        for (idx, entry) in elems(at(atlas, &["list"])).into_iter().enumerate() {
            let raw = val_str(entry);
            let mut urls = Vec::new();
            if raw.starts_with("http") || raw.starts_with("//") {
                if let Some(u) = media_url(&raw, Site::Kuaishou) {
                    urls.push(u);
                }
            } else if !raw.is_empty() {
                for cdn in cdns.iter().take(3) {
                    let slash = if raw.starts_with('/') { "" } else { "/" };
                    if let Some(u) = media_url(&format!("https://{cdn}{slash}{raw}"), Site::Kuaishou) {
                        urls.push(u);
                    }
                }
            }
            if !urls.is_empty() {
                let first = urls.remove(0);
                let (w, h) = sizes.get(idx).map(|s| (int_any(s, &["w"]), int_any(s, &["h"]))).unwrap_or((0, 0));
                gallery.push(GalleryItem {
                    index: (idx + 1) as i32,
                    url: first,
                    fallbacks: urls,
                    width: w,
                    height: h,
                    live_video_url: None,
                    label: format!("图 {}", idx + 1),
                });
            }
        }
        if !gallery.is_empty() {
            let music_url = at(atlas, &["music"]).as_str().and_then(|mp| {
                let cdn = elems(at(atlas, &["musicCdnList"])).first().map(|e| text_any(e, &["cdn"]))?;
                if cdn.is_empty() || mp.is_empty() {
                    return None;
                }
                let slash = if mp.starts_with('/') { "" } else { "/" };
                media_url(&format!("https://{cdn}{slash}{mp}"), Site::Kuaishou)
            });
            return Ok(PublicShare {
                site: Site::Kuaishou,
                id: id.to_string(),
                title,
                author,
                clips: vec![],
                images: Some(gallery),
                music_url,
                audio_url: None,
                audio_ext: None,
                audio_seconds: 0.0,
                audio_cover: None,
            });
        }
    }
    Err(EngineError::msg("快手分享页未提供可用的视频或图文资源。"))
}

// --- 4. WeChat Official Account ---

fn parse_wechat(id: &str, html: &str) -> Result<PublicShare> {
    if html.contains("环境异常") || html.to_ascii_lowercase().contains("secitptpage") {
        return Err(EngineError::msg("微信公众号触发访问验证。请点击「网页识别」在独立窗口打开文章并播放视频。"));
    }
    let msg_title = Regex::new(r#"var\s+msg_title\s*=\s*['"]([^'"]+)['"]"#).unwrap();
    let og_title = Regex::new(r#"(?i)<meta\s+property=["']og:title["']\s+content=["']([^"']+)["']"#).unwrap();
    let nick_re = Regex::new(r#"var\s+nickname\s*=\s*(?:htmlDecode\()?\s*['"]([^'"]+)['"]"#).unwrap();
    let cover_re = Regex::new(r#"var\s+msg_cdn_url\s*=\s*['"]([^'"]+)['"]"#).unwrap();
    let vid_re = Regex::new(r#"(?i)url\s*:\s*\(?\s*['"](https?:\\?/?\\?/?(?:mpvideo\.qpic\.cn|finder\.video\.qq\.com)[^'"]+)['"]"#).unwrap();
    let w_re = Regex::new(r#"width\s*:\s*['"]?(\d{2,5})['"]?\s*\*\s*1"#).unwrap();
    let h_re = Regex::new(r#"height\s*:\s*['"]?(\d{2,5})['"]?\s*\*\s*1"#).unwrap();
    let voice_re = Regex::new(r#"(?i)voice_encode_fileid\s*=\s*["']([A-Za-z0-9_=-]{8,128})["']"#).unwrap();
    let img_re = Regex::new(r#"(?i)data-src\s*=\s*["'](https?://mmbiz\.qpic\.cn/[^"']+)["']"#).unwrap();

    let t1 = msg_title.captures(html).map(|c| c[1].to_string()).unwrap_or_default();
    let t2 = og_title.captures(html).map(|c| c[1].to_string()).unwrap_or_default();
    let fallback = format!("公众号内容 {id}");
    let title = display::clean(&html_escape::decode_html_entities(first_non_empty(&[&t1, &t2, &fallback])), 260);
    let author = nick_re
        .captures(html)
        .map(|c| display::clean(&html_escape::decode_html_entities(&c[1]), 80))
        .unwrap_or_default();
    let cover = cover_re
        .captures(html)
        .and_then(|c| media_url(&decode_js(&c[1]), Site::WeChat))
        .unwrap_or_default();

    let mut streams = Vec::new();
    let mut seen = HashSet::new();
    for cap in vid_re.captures_iter(html) {
        let Some(clean) = media_url(&decode_js(&cap[1]), Site::WeChat) else {
            continue;
        };
        if !seen.insert(clean.clone()) {
            continue;
        }
        let m = cap.get(0).unwrap();
        let start = m.start().saturating_sub(220);
        let end = (start + 600).min(html.len());
        let win = &html[html.floor_char_boundary(start)..html.ceil_char_boundary(end)];
        let w = w_re.captures(win).and_then(|c| c[1].parse().ok()).unwrap_or(0);
        let h = h_re.captures(win).and_then(|c| c[1].parse().ok()).unwrap_or(0);
        streams.push(PublicStream {
            width: w,
            height: h,
            fps: 0,
            codec: "H.264".to_string(),
            size: 0,
            seconds: 0.0,
            locations: vec![clean],
        });
        if streams.len() >= 12 {
            break;
        }
    }
    if !streams.is_empty() {
        return Ok(PublicShare {
            site: Site::WeChat,
            id: id.to_string(),
            title,
            author,
            clips: vec![PublicClip { index: 0, cover, streams }],
            images: None,
            music_url: None,
            audio_url: None,
            audio_ext: None,
            audio_seconds: 0.0,
            audio_cover: None,
        });
    }

    if let Some(cap) = voice_re.captures(html) {
        let encoded = percent_encoding::utf8_percent_encode(&cap[1], percent_encoding::NON_ALPHANUMERIC).to_string();
        return Ok(PublicShare {
            site: Site::WeChat,
            id: id.to_string(),
            title,
            author,
            clips: vec![],
            images: None,
            music_url: None,
            audio_url: Some(format!("https://res.wx.qq.com/voice/getvoice?mediaid={encoded}")),
            audio_ext: Some("mp3".to_string()),
            audio_seconds: 0.0,
            audio_cover: Some(cover),
        });
    }

    let mut images = Vec::new();
    let mut seen_img = HashSet::new();
    for cap in img_re.captures_iter(html) {
        let decoded = html_escape::decode_html_entities(&cap[1]);
        if let Some(u) = media_url(&decoded, Site::WeChat)
            && seen_img.insert(u.clone())
        {
            let i = (images.len() + 1) as i32;
            images.push(GalleryItem {
                index: i,
                url: u,
                fallbacks: vec![],
                width: 0,
                height: 0,
                live_video_url: None,
                label: format!("配图 {i}"),
            });
            if images.len() >= 100 {
                break;
            }
        }
    }
    if !images.is_empty() {
        return Ok(PublicShare {
            site: Site::WeChat,
            id: id.to_string(),
            title,
            author,
            clips: vec![],
            images: Some(images),
            music_url: None,
            audio_url: None,
            audio_ext: None,
            audio_seconds: 0.0,
            audio_cover: None,
        });
    }
    Err(EngineError::msg("未在公众号文章中找到直连视频或音频。若文章含内嵌播放器，请点击「网页识别」打开并播放视频。"))
}

fn decode_js(input: &str) -> String {
    let s = input
        .replace("\\x26", "&")
        .replace("\\X26", "&")
        .replace("\\u0026", "&")
        .replace("\\/", "/");
    html_escape::decode_html_entities(&s).into_owned()
}

// --- 5. Weibo ---

fn parse_weibo(id: &str, html_or_json: &str) -> Result<PublicShare> {
    let trimmed = html_or_json.trim_start();
    let root: Value = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed).map_err(|_| EngineError::msg("微博接口数据无效。"))?
    } else {
        let state = extract_state_object(html_or_json, "$render_data")
            .or_else(|| extract_state_object(html_or_json, "render_data"))
            .ok_or_else(|| EngineError::msg("微博页面未返回公开内容。如该微博需要登录，可在设置中选择登录文件，或点击「网页识别」。"))?;
        serde_json::from_str(&state).map_err(|_| EngineError::msg("微博页面数据解析失败。"))?
    };
    let status = if at(&root, &["status"]).is_object() {
        at(&root, &["status"])
    } else if at(&root, &["data"]).is_object() {
        at(&root, &["data"])
    } else {
        &root
    };
    if !status.is_object() {
        return Err(EngineError::msg("未能读取微博正文内容，请检查链接是否公开有效。"));
    }
    let page_info = at(status, &["page_info"]);
    let media_info = at(page_info, &["media_info"]);
    let tag_re = Regex::new(r"<[^>]+>").unwrap();
    let t1 = text_any(page_info, &["title", "page_title"]);
    let t2 = html_escape::decode_html_entities(&tag_re.replace_all(&text_any(status, &["text", "raw_text"]), " ")).trim().to_string();
    let fallback = format!("微博内容 {id}");
    let title = display::clean(first_non_empty(&[&t1, &t2, &fallback]), 120);
    let author = display::clean(&text_any(at(status, &["user"]), &["screen_name"]), 80);
    let cover = media_url(&text_any(at(page_info, &["page_pic"]), &["url"]), Site::Weibo).unwrap_or_default();

    let mut streams = Vec::new();
    let secs = int_any(media_info, &["duration"]) as f64;
    for item in elems(at(media_info, &["playback_list"])) {
        let info = at(item, &["play_info"]);
        let Some(u) = media_url(&text_any(info, &["url"]), Site::Weibo) else {
            continue;
        };
        let codec = if text_any(info, &["video_codec", "mime"]).to_ascii_lowercase().contains("265") {
            "H.265"
        } else {
            "H.264"
        }
        .to_string();
        streams.push(PublicStream {
            width: int_any(info, &["width"]),
            height: int_any(info, &["height"]),
            fps: int_any(info, &["fps"]),
            codec,
            size: int_any(info, &["size"]).max(0) as u64,
            seconds: if secs > 0.0 { secs } else { int_any(info, &["duration"]) as f64 },
            locations: vec![u],
        });
    }
    if streams.is_empty() {
        for key in ["mp4_720p_mp4", "stream_url_hd", "mp4_hd_url", "stream_url", "mp4_sd_url"] {
            let u = media_url(&text_any(media_info, &[key]), Site::Weibo)
                .or_else(|| media_url(&text_any(at(page_info, &["urls"]), &[key]), Site::Weibo));
            if let Some(url) = u {
                let px = if key.contains("720") || key.contains("hd") { 720 } else { 480 };
                streams.push(PublicStream {
                    width: px * 16 / 9,
                    height: px,
                    fps: 0,
                    codec: "H.264".to_string(),
                    size: 0,
                    seconds: secs,
                    locations: vec![url],
                });
            }
        }
    }
    if !streams.is_empty() {
        let mut dedup = Vec::new();
        let mut seen = HashSet::new();
        for s in streams {
            if seen.insert(s.locations[0].clone()) && dedup.len() < 12 {
                dedup.push(s);
            }
        }
        return Ok(PublicShare {
            site: Site::Weibo,
            id: id.to_string(),
            title,
            author,
            clips: vec![PublicClip { index: 0, cover, streams: dedup }],
            images: None,
            music_url: None,
            audio_url: None,
            audio_ext: None,
            audio_seconds: 0.0,
            audio_cover: None,
        });
    }

    let mut images = Vec::new();
    for (idx, pic) in elems(at(status, &["pics"])).into_iter().enumerate() {
        let large = media_url(&text_any(at(pic, &["large"]), &["url"]), Site::Weibo);
        let normal = media_url(&text_any(pic, &["url"]), Site::Weibo);
        let Some(primary) = large.clone().or(normal.clone()) else {
            continue;
        };
        let fallbacks = if large.is_some() && normal.is_some() && large != normal {
            vec![normal.unwrap()]
        } else {
            vec![]
        };
        let live = media_url(&text_any(pic, &["videoSrc", "video_src"]), Site::Weibo);
        let i = (idx + 1) as i32;
        images.push(GalleryItem {
            index: i,
            url: primary,
            fallbacks,
            width: int_any(at(pic, &["large", "geo"]), &["width"]),
            height: int_any(at(pic, &["large", "geo"]), &["height"]),
            label: if live.is_some() { format!("实况 {i}") } else { format!("图 {i}") },
            live_video_url: live,
        });
    }
    if !images.is_empty() {
        return Ok(PublicShare {
            site: Site::Weibo,
            id: id.to_string(),
            title,
            author,
            clips: vec![],
            images: Some(images),
            music_url: None,
            audio_url: None,
            audio_ext: None,
            audio_seconds: 0.0,
            audio_cover: None,
        });
    }
    Err(EngineError::msg("这条微博中未检测到公开视频或图片。"))
}

// --- 6 & 7. Xiaoyuzhou & Ximalaya ---

fn parse_xiaoyuzhou(id: &str, html: &str) -> Result<PublicShare> {
    let next_re = Regex::new(r#"(?is)<script[^>]+id=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#).unwrap();
    let og_audio = Regex::new(r#"(?i)<meta\s+(?:property|name)=["']og:audio["']\s+content=["']([^"']+)["']"#).unwrap();
    let og_title = Regex::new(r#"(?i)<meta\s+(?:property|name)=["']og:title["']\s+content=["']([^"']+)["']"#).unwrap();
    let og_img = Regex::new(r#"(?i)<meta\s+(?:property|name)=["']og:image["']\s+content=["']([^"']+)["']"#).unwrap();

    let (mut title, mut author, mut cover, mut audio_url, mut seconds) =
        (String::new(), String::new(), String::new(), String::new(), 0.0);

    if let Some(cap) = next_re.captures(html)
        && let Ok(doc) = serde_json::from_str::<Value>(&cap[1])
    {
        let ep = at(&doc, &["props", "pageProps", "episode"]);
        if ep.is_object() {
            title = text_any(ep, &["title"]);
            author = text_any(at(ep, &["podcast"]), &["title", "author"]);
            let c1 = text_any(at(ep, &["image"]), &["picUrl", "largePicUrl"]);
            let c2 = text_any(at(ep, &["podcast", "image"]), &["picUrl"]);
            cover = first_non_empty(&[&c1, &c2]).to_string();
            let a1 = text_any(at(ep, &["enclosure"]), &["url"]);
            let a2 = text_any(at(ep, &["media", "source"]), &["url"]);
            audio_url = first_non_empty(&[&a1, &a2]).to_string();
            seconds = int_any(ep, &["duration"]) as f64;
        }
    }
    if audio_url.is_empty()
        && let Some(c) = og_audio.captures(html)
    {
        audio_url = html_escape::decode_html_entities(&c[1]).into_owned();
    }
    if title.is_empty()
        && let Some(c) = og_title.captures(html)
    {
        title = html_escape::decode_html_entities(&c[1]).into_owned();
    }
    if cover.is_empty()
        && let Some(c) = og_img.captures(html)
    {
        cover = html_escape::decode_html_entities(&c[1]).into_owned();
    }
    let valid_audio = media_url(&audio_url, Site::Xiaoyuzhou)
        .ok_or_else(|| EngineError::msg("未在小宇宙单集页面中找到可下载的音频地址。"))?;
    let valid_cover = media_url(&cover, Site::Xiaoyuzhou).unwrap_or_default();
    let fallback = format!("小宇宙单集 {id}");
    Ok(PublicShare {
        site: Site::Xiaoyuzhou,
        id: id.to_string(),
        title: display::clean(first_non_empty(&[&title, &fallback]), 260),
        author: display::clean(&author, 80),
        clips: vec![],
        images: None,
        music_url: None,
        audio_ext: Some(guess_audio_ext(&valid_audio)),
        audio_url: Some(valid_audio),
        audio_seconds: seconds,
        audio_cover: Some(valid_cover),
    })
}

fn parse_ximalaya(id: &str, html: &str) -> Result<PublicShare> {
    let json_str = extract_state_object(html, "__INITIAL_STATE__")
        .or_else(|| extract_state_object(html, "window.__INITIAL_STATE__"))
        .ok_or_else(|| EngineError::msg("喜马拉雅页面未返回公开音频信息。如需登录或会员权限，请在设置中选择登录文件。"))?;
    let root: Value = serde_json::from_str(&json_str)
        .map_err(|_| EngineError::msg("喜马拉雅音频数据解析失败。"))?;
    let track = [
        at(&root, &["store", "TrackDetailPage", "trackInfo"]),
        at(&root, &["trackInfo"]),
        at(&root, &["data", "trackInfo"]),
    ]
    .into_iter()
    .find(|v| v.is_object())
    .ok_or_else(|| EngineError::msg("未找到该喜马拉雅音频信息，请检查链接是否有效。"))?;

    if is_true(track, "isPaid") && !is_true(track, "isAuthorized") && !is_true(track, "isFree") {
        return Err(EngineError::msg("这是付费或会员音频，请确认账号有权访问，或在设置中选择登录文件后重试。"));
    }
    let raw_audio = text_any(
        track,
        &["src", "playUrl64", "playPathAacv164", "play_path_64", "play_path_aacv164", "playUrl32"],
    );
    let valid_audio = media_url(&raw_audio, Site::Ximalaya)
        .ok_or_else(|| EngineError::msg("该喜马拉雅音频需要授权播放。请在设置中选择你自己的登录文件后重试。"))?;
    let raw_title = text_any(track, &["title", "trackTitle"]);
    let fallback = format!("喜马拉雅音频 {id}");
    let a1 = text_any(track, &["anchorName", "nickname"]);
    let a2 = text_any(at(track, &["anchorInfo"]), &["nickname"]);
    let cover = media_url(&text_any(track, &["coverPath", "coverUrl", "coverLarge"]), Site::Ximalaya).unwrap_or_default();
    Ok(PublicShare {
        site: Site::Ximalaya,
        id: id.to_string(),
        title: display::clean(first_non_empty(&[&raw_title, &fallback]), 260),
        author: display::clean(first_non_empty(&[&a1, &a2]), 80),
        clips: vec![],
        images: None,
        music_url: None,
        audio_ext: Some(guess_audio_ext(&valid_audio)),
        audio_url: Some(valid_audio),
        audio_seconds: int_any(track, &["duration"]) as f64,
        audio_cover: Some(cover),
    })
}

fn guess_audio_ext(url: &str) -> String {
    if let Ok(u) = Url::parse(url)
        && let Some(ext) = std::path::Path::new(u.path()).extension().and_then(|e| e.to_str())
    {
        let lower = ext.to_ascii_lowercase();
        if matches!(lower.as_str(), "m4a" | "mp3" | "aac" | "flac" | "ogg" | "opus" | "wav") {
            return lower;
        }
    }
    "m4a".to_string()
}
