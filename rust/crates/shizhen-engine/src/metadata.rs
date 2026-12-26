use std::collections::HashSet;

use regex::Regex;
use serde_json::Value;
use shizhen_model::{
    EngineError, MediaKind, Part, ProbeResult, Quality, Result, SubtitleTrack, Target, display,
};
use shizhen_platforms::{check_http_url, site_label};

pub const PAGE_SIZE: usize = 40;

const AUDIO_EXTS: &[&str] = &[
    "mp3", "aac", "oga", "ogg", "opus", "wav", "m4a", "flac", "mka", "aiff", "weba", "alac", "wma",
];
const NON_VIDEO_EXTS: &[&str] = &[
    "mp3", "aac", "oga", "ogg", "opus", "wav", "m4a", "flac", "mka", "aiff", "weba", "alac", "wma",
    "mhtml", "jpg", "jpeg", "gif", "webp", "png",
];

fn get_str(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn get_bool(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool) == Some(true)
}

fn get_num(v: &Value, key: &str) -> f64 {
    v.get(key)
        .and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0)
}

fn first_non_empty<'a>(items: &[&'a str]) -> &'a str {
    items.iter().copied().find(|s| !s.trim().is_empty()).unwrap_or("")
}

fn extract_subtitle_tracks(data: &Value) -> (Vec<SubtitleTrack>, bool) {
    let mut tracks = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut has_danmaku = false;

    for (field, is_auto) in [("subtitles", false), ("automatic_captions", true)] {
        let Some(obj) = data.get(field).and_then(Value::as_object) else {
            continue;
        };
        for (code, val) in obj {
            let Some(arr) = val.as_array() else {
                continue;
            };
            if arr.is_empty() {
                continue;
            }
            if code.eq_ignore_ascii_case("live_chat") {
                continue;
            }
            if code.eq_ignore_ascii_case("danmaku") {
                has_danmaku = true;
                continue;
            }
            let clean_code = code.trim();
            if clean_code.is_empty()
                || clean_code.len() > 32
                || !clean_code
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            {
                continue;
            }
            if !seen.insert(clean_code.to_ascii_lowercase()) {
                continue;
            }
            let raw_name = arr
                .iter()
                .find_map(|item| item.get("name").and_then(Value::as_str))
                .unwrap_or("");
            let label = subtitle_display_label(clean_code, raw_name);
            tracks.push(SubtitleTrack {
                code: clean_code.to_string(),
                label,
                auto: is_auto,
            });
        }
    }

    tracks.sort_by(|a, b| {
        a.auto
            .cmp(&b.auto)
            .then_with(|| subtitle_lang_rank(&b.code).cmp(&subtitle_lang_rank(&a.code)))
            .then_with(|| a.code.to_ascii_lowercase().cmp(&b.code.to_ascii_lowercase()))
    });
    tracks.truncate(200);
    (tracks, has_danmaku)
}

fn subtitle_display_label(code: &str, raw_name: &str) -> String {
    let low = code.to_ascii_lowercase().replace('_', "-");
    let (base, is_orig) = match low.strip_suffix("-orig") {
        Some(b) => (b, true),
        None => (low.as_str(), false),
    };
    let mapped = match base {
        "zh-hans" | "zh-cn" | "zh-sg" | "zh-chs" => Some("简体中文"),
        "zh-hant" | "zh-tw" | "zh-hk" | "zh-mo" | "zh-cht" => Some("繁体中文"),
        "zh" => Some("中文"),
        "en" => Some("英语"),
        "en-us" => Some("英语 (美)"),
        "en-gb" => Some("英语 (英)"),
        "ja" | "jp" => Some("日语"),
        "ko" | "kr" => Some("韩语"),
        "fr" | "fr-fr" | "fr-ca" => Some("法语"),
        "de" | "de-de" => Some("德语"),
        "es" | "es-es" | "es-419" | "es-mx" => Some("西班牙语"),
        "ru" => Some("俄语"),
        "pt" | "pt-br" | "pt-pt" => Some("葡萄牙语"),
        "it" => Some("意大利语"),
        "ar" => Some("阿拉伯语"),
        "th" => Some("泰语"),
        "vi" => Some("越南语"),
        "id" => Some("印尼语"),
        "ms" => Some("马来语"),
        "hi" => Some("印地语"),
        "nl" => Some("荷兰语"),
        "pl" => Some("波兰语"),
        "tr" => Some("土耳其语"),
        "uk" => Some("乌克兰语"),
        "sv" => Some("瑞典语"),
        "yue" => Some("粤语"),
        _ => {
            if base.starts_with("zh-hans-") {
                Some("简体中文")
            } else if base.starts_with("zh-hant-") {
                Some("繁体中文")
            } else if base.starts_with("en-") {
                Some("英语")
            } else if base.starts_with("ja-") {
                Some("日语")
            } else if base.starts_with("ko-") {
                Some("韩语")
            } else {
                None
            }
        }
    };
    if let Some(zh) = mapped {
        if is_orig {
            return format!("{zh} (原声)");
        }
        return zh.to_string();
    }
    let clean_raw = display::clean(raw_name, 36);
    if !clean_raw.is_empty() {
        clean_raw
    } else {
        code.to_string()
    }
}

fn subtitle_lang_rank(code: &str) -> u16 {
    let low = code.to_ascii_lowercase().replace('_', "-");
    let orig_bonus: u16 = if low.ends_with("-orig") { 300 } else { 0 };
    let base = low.strip_suffix("-orig").unwrap_or(&low);
    let base_score: u16 = match base {
        "zh-hans" | "zh-cn" => 200,
        "zh" => 195,
        "zh-hant" | "zh-tw" | "zh-hk" => 190,
        "en" => 180,
        "en-us" | "en-gb" => 175,
        "ja" => 170,
        "ko" => 165,
        "fr" => 150,
        "de" => 145,
        "es" => 140,
        "ru" => 135,
        "pt" | "pt-br" => 130,
        "it" => 125,
        "vi" => 120,
        "th" => 115,
        "id" => 110,
        "ar" => 105,
        _ if base.starts_with("zh-hans") => 185,
        _ if base.starts_with("zh-hant") => 182,
        _ if base.starts_with("en-") => 160,
        _ => 50,
    };
    orig_bonus + base_score
}

pub fn read_metadata(json: &str, target: &Target, page: usize) -> Result<ProbeResult> {
    let doc: Value = serde_json::from_str(json)
        .map_err(|_| EngineError::msg("未能读取视频信息。请重试或检查解析引擎。"))?;
    let mut data = &doc;

    if get_str(data, "extractor") == "generic"
        && matches!(get_str(data, "ext").as_str(), "" | "unknown_video")
        && !data.get("formats").is_some_and(Value::is_array)
        && !data.get("entries").is_some_and(Value::is_array)
    {
        return Err(EngineError::unsupported(
            "链接未返回可识别的媒体。请重新复制播放页或最新的分享链接。",
        ));
    }

    if let Some(entries) = data.get("entries").and_then(Value::as_array) {
        if target.item.is_none() {
            return read_playlist(data, entries, target, page);
        }
        data = entries
            .iter()
            .find(|item| item.is_object())
            .ok_or_else(|| EngineError::msg("此条目暂时不可用，可能已被移除或需要登录。"))?;
    }

    if get_bool(data, "is_live")
        || matches!(
            get_str(data, "live_status").as_str(),
            "is_live" | "is_upcoming" | "post_live"
        )
    {
        return Err(EngineError::msg("当前为直播、预告或正在生成回放。请在回放发布后再试。"));
    }
    if get_bool(data, "has_drm") || get_bool(data, "_has_drm") {
        return Err(EngineError::msg("媒体受 DRM 保护，无法下载。"));
    }

    let options = build_formats(data)?;
    if options.is_empty() {
        return Err(EngineError::unsupported(
            "没有找到可下载的音视频轨道。请确认链接指向可访问的媒体。",
        ));
    }

    let t1 = get_str(data, "title");
    let t2 = get_str(data, "fulltitle");
    let t3 = get_str(data, "id");
    let label = site_label(&target.url);
    let title = display::clean(first_non_empty(&[&t1, &t2, &t3, &label]), 260);
    let u1 = get_str(data, "uploader");
    let u2 = get_str(data, "channel");
    let u3 = get_str(data, "creator");
    let author = display::clean(first_non_empty(&[&u1, &u2, &u3]), 80);
    let raw_thumb = check_http_url(&get_str(data, "thumbnail")).unwrap_or_default();
    let thumb = upgrade_known_http_thumb(&raw_thumb);
    let seconds = get_num(data, "duration");
    let (subtitle_tracks, has_danmaku) = extract_subtitle_tracks(data);
    let has_subs = !subtitle_tracks.is_empty();

    Ok(ProbeResult {
        title,
        author,
        duration: display::duration(seconds),
        thumbnail: thumb,
        formats: options,
        entries: vec![],
        has_more: false,
        duration_seconds: seconds,
        has_subtitles: has_subs,
        subtitle_tracks,
        has_danmaku,
        direct: None,
        gallery_items: None,
        gallery_music_url: None,
    })
}

fn read_playlist(data: &Value, entries: &[Value], target: &Target, page: usize) -> Result<ProbeResult> {
    let parent = check_http_url(&get_str(data, "webpage_url")).unwrap_or_else(|| target.url.clone());
    let start = page * PAGE_SIZE;
    let mut items = Vec::new();
    for (pos, entry) in entries.iter().take(PAGE_SIZE).enumerate() {
        if !entry.is_object() {
            continue;
        }
        let mut index = get_num(entry, "playlist_index") as i32;
        if index <= 0 {
            index = (start + pos + 1) as i32;
        }
        let t1 = get_str(entry, "title");
        let t2 = get_str(entry, "id");
        let fallback = format!("第 {index} 项");
        let title = display::clean(first_non_empty(&[&t1, &t2, &fallback]), 260);
        let mut source = Target {
            url: target.url.clone(),
            item: Some(index),
            from_page: false,
        };
        let wp = get_str(entry, "webpage_url");
        let u = if matches!(get_str(entry, "_type").as_str(), "url" | "url_transparent") {
            get_str(entry, "url")
        } else {
            String::new()
        };
        let link = first_non_empty(&[&wp, &u]);
        if let Some(page_url) = check_http_url(link)
            && page_url != target.url
            && page_url != parent
        {
            source = Target::new(page_url);
        }
        items.push(Part {
            index,
            title,
            duration: display::duration(get_num(entry, "duration")),
            source,
        });
    }
    if items.is_empty() {
        return Err(EngineError::msg(if page == 0 {
            "列表为空，或其中的内容暂时不可访问。"
        } else {
            "没有更多可访问的条目。"
        }));
    }
    let t = get_str(data, "title");
    Ok(ProbeResult {
        title: display::clean(first_non_empty(&[&t, "播放列表"]), 260),
        author: display::clean(&get_str(data, "uploader"), 80),
        duration: String::new(),
        thumbnail: String::new(),
        formats: vec![],
        entries: items,
        has_more: entries.len() > PAGE_SIZE,
        duration_seconds: 0.0,
        has_subtitles: false,
        subtitle_tracks: vec![],
        has_danmaku: false,
        direct: None,
        gallery_items: None,
        gallery_music_url: None,
    })
}

#[derive(Clone)]
struct Track {
    id: String,
    ext: String,
    height: i32,
    width: i32,
    fps: i32,
    video: String,
    audio: String,
    bitrate: f64,
    bytes: u64,
    estimate: bool,
    order: usize,
    language_preference: Option<i64>,
    audio_track_type: String,
    format_note: String,
}

fn upgrade_known_http_thumb(raw: &str) -> String {
    if !raw.starts_with("http://") {
        return raw.to_string();
    }
    if let Ok(mut u) = url::Url::parse(raw)
        && let Some(h) = u.host_str().map(str::to_ascii_lowercase)
        && (h.ends_with(".hdslb.com")
            || h.ends_with(".sinaimg.cn")
            || h.ends_with(".qpic.cn")
            || h.ends_with(".ytimg.com")
            || h.ends_with(".xhscdn.com"))
    {
        let _ = u.set_scheme("https");
        return u.to_string();
    }
    raw.to_string()
}

fn codec_priority(codec: &str) -> u8 {
    match codec {
        "H.264" => 4,
        "VP9" => 3,
        "H.265" => 2,
        "AV1" => 1,
        _ => 0,
    }
}

fn audio_rank(t: &Track, prefer_m4a: bool) -> (i32, i32, i32, i32, usize) {
    let note = t.format_note.to_ascii_lowercase();
    let ttype = t.audio_track_type.to_ascii_lowercase();
    let is_dub = note.contains("dubbed")
        || note.contains("auto-dub")
        || ttype.contains("dub")
        || note.contains("descriptive")
        || ttype.contains("descriptive");
    let is_orig = t.language_preference.is_some_and(|p| p > 0)
        || note.contains("original")
        || ttype.contains("original")
        || note.contains("default");
    let is_drc = note.contains("drc") || t.id.to_ascii_lowercase().ends_with("-drc");

    let orig_tier = if is_orig && !is_dub {
        3
    } else if !is_dub && t.language_preference.unwrap_or(0) >= 0 {
        2
    } else if !is_dub {
        1
    } else {
        0
    };
    let drc_tier = if is_drc { 0 } else { 1 };
    let m4a_tier = if prefer_m4a && t.ext == "m4a" { 1 } else { 0 };
    let br = t.bitrate.round() as i32;
    (orig_tier, drc_tier, m4a_tier, br, t.order)
}

fn pick_best_audio<'a>(tracks: &'a [Track], prefer_m4a: bool) -> Option<&'a Track> {
    tracks
        .iter()
        .filter(|t| t.audio_only())
        .max_by_key(|t| audio_rank(t, prefer_m4a))
}

impl Track {
    fn pixels(&self) -> i32 {
        if self.height > 0 && self.width > 0 {
            self.height.min(self.width)
        } else {
            self.height
        }
    }
    fn audio_only(&self) -> bool {
        (self.video == "none" && self.audio != "none")
            || (self.video.is_empty() && AUDIO_EXTS.contains(&self.ext.as_str()))
    }
    fn video_only(&self) -> bool {
        self.video != "none" && self.audio == "none"
    }
    fn is_video(&self) -> bool {
        self.video != "none" && !NON_VIDEO_EXTS.contains(&self.ext.as_str())
    }
    fn codec(&self) -> &'static str {
        let n = self.video.to_ascii_lowercase();
        if n.starts_with("avc") || n.contains("264") {
            "H.264"
        } else if n.starts_with("hev") || n.starts_with("hvc") || n.contains("265") {
            "H.265"
        } else if n.starts_with("av0") || n.starts_with("av1") {
            "AV1"
        } else if n.starts_with("vp9") || n.starts_with("vp09") {
            "VP9"
        } else {
            ""
        }
    }
    fn audio_codec(&self) -> &'static str {
        let n = self.audio.to_ascii_lowercase();
        if n.starts_with("mp4a") || n.contains("aac") {
            "AAC"
        } else if n.contains("opus") {
            "Opus"
        } else if n.contains("flac") {
            "FLAC"
        } else if n.contains("mp3") {
            "MP3"
        } else if n.contains("vorbis") {
            "Vorbis"
        } else {
            ""
        }
    }
}

fn build_formats(data: &Value) -> Result<Vec<Quality>> {
    let raw_list: Vec<&Value> = if let Some(arr) = data.get("formats").and_then(Value::as_array) {
        arr.iter().filter(|v| v.is_object()).collect()
    } else if !get_str(data, "url").is_empty() {
        vec![data]
    } else {
        vec![]
    };

    let mut tracks = Vec::new();
    let mut drm = false;
    for f in raw_list {
        if get_bool(f, "has_drm") {
            drm = true;
            continue;
        }
        if matches!(get_str(f, "protocol").as_str(), "mhtml" | "images")
            || get_str(f, "format_note") == "storyboard"
        {
            continue;
        }
        let bytes = get_num(f, "filesize") as u64;
        let est = get_num(f, "filesize_approx") as u64;
        let ext = display::clean(&get_str(f, "ext"), 8).to_ascii_lowercase();
        let vcodec = get_str(f, "vcodec");
        let br = if vcodec == "none" && get_num(f, "abr") > 0.0 {
            get_num(f, "abr")
        } else {
            get_num(f, "tbr")
        };
        tracks.push(Track {
            id: get_str(f, "format_id"),
            ext,
            height: get_num(f, "height") as i32,
            width: get_num(f, "width") as i32,
            fps: get_num(f, "fps").round() as i32,
            video: vcodec,
            audio: get_str(f, "acodec"),
            bitrate: br,
            bytes: if bytes > 0 { bytes } else { est },
            estimate: bytes == 0,
            order: tracks.len(),
            language_preference: f.get("language_preference").and_then(Value::as_i64),
            audio_track_type: get_str(f, "audio_track_type"),
            format_note: get_str(f, "format_note"),
        });
    }

    let safe_id = Regex::new(r"^[A-Za-z0-9_:.~-]{1,140}$").unwrap();
    let audio = pick_best_audio(&tracks, false).cloned();
    let mut groups: Vec<(i32, Vec<&Track>)> = Vec::new();
    for t in tracks.iter().filter(|t| t.is_video()) {
        let px = t.pixels();
        if let Some(g) = groups.iter_mut().find(|(k, _)| *k == px) {
            g.1.push(t);
        } else {
            groups.push((px, vec![t]));
        }
    }
    groups.sort_by(|a, b| b.0.cmp(&a.0));

    let mut result = Vec::new();
    for (px, mut list) in groups {
        if px <= 0 && !result.is_empty() {
            continue;
        }
        list.sort_by(|a, b| {
            let a_ok = !a.video_only() || audio.is_some();
            let b_ok = !b.video_only() || audio.is_some();
            b_ok.cmp(&a_ok)
                .then_with(|| b.fps.cmp(&a.fps))
                .then_with(|| codec_priority(b.codec()).cmp(&codec_priority(a.codec())))
                .then_with(|| (b.ext == "mp4").cmp(&(a.ext == "mp4")))
                .then_with(|| b.bitrate.total_cmp(&a.bitrate))
                .then_with(|| b.order.cmp(&a.order))
        });

        // Pick primary codec first; for 1080p+ with multiple distinct codecs (e.g. VP9 + AV1
        // or H.264 + VP9), also surface up to 1 distinct alternate codec so users can choose!
        let mut chosen: Vec<&Track> = Vec::new();
        let mut seen_codecs: HashSet<&'static str> = HashSet::new();
        let max_variants = if px >= 1080 { 2 } else { 1 };
        for cand in list {
            let c = cand.codec();
            if chosen.is_empty() {
                chosen.push(cand);
                if !c.is_empty() {
                    seen_codecs.insert(c);
                }
            } else if chosen.len() < max_variants && !c.is_empty() && seen_codecs.insert(c) {
                chosen.push(cand);
            }
            if chosen.len() >= max_variants {
                break;
            }
        }

        for video in chosen {
            let merge = video.video_only() && audio.is_some();
            let audio_track = if !merge {
                None
            } else if video.ext == "mp4" {
                pick_best_audio(&tracks, true).or(audio.as_ref())
            } else {
                audio.as_ref()
            };
            let mut container = video.ext.to_ascii_uppercase();
            if merge {
                container = if video.ext == "mp4"
                    && audio_track.is_some_and(|a| matches!(a.ext.as_str(), "m4a" | "mp4"))
                {
                    "MP4".to_string()
                } else {
                    "MKV".to_string()
                };
            }
            let selector = format_selector(video, audio_track, &safe_id);
            let res = if video.width > 0 && video.height > 0 {
                format!("{} × {}", video.width, video.height)
            } else {
                String::new()
            };
            let size = if video.bytes > 0 && (!merge || audio_track.is_some_and(|a| a.bytes > 0)) {
                video.bytes + audio_track.map(|a| a.bytes).unwrap_or(0)
            } else {
                0
            };
            result.push(Quality {
                selector,
                pixels: px.max(0),
                resolution: res,
                container,
                bytes: size,
                estimated: video.estimate || audio_track.is_some_and(|a| a.estimate),
                fps: video.fps,
                separate_audio: merge,
                codec: video.codec().to_string(),
                share_key: String::new(),
                convert_from: 0,
                kbps: 0,
                kind: MediaKind::Video,
                audio_format: String::new(),
            });
        }
    }

    let has_audio = audio.is_some() || tracks.iter().any(|t| t.is_video() && t.audio != "none");
    if has_audio {
        let audio_selector = match &audio {
            Some(a) if safe_id.is_match(&a.id) => format!("{}/ba/b", a.id),
            _ => "ba/b".to_string(),
        };
        let orig_container = audio
            .as_ref()
            .filter(|a| AUDIO_EXTS.contains(&a.ext.as_str()))
            .map(|a| a.ext.to_ascii_uppercase())
            .unwrap_or_else(|| "M4A".to_string());
        let kbps = audio.as_ref().map(|a| a.bitrate.round() as i32).unwrap_or(0);
        let codec = audio.as_ref().map(|a| a.audio_codec()).unwrap_or("");
        let bytes = audio.as_ref().map(|a| a.bytes).unwrap_or(0);
        let est = audio.as_ref().is_none_or(|a| a.estimate);

        result.push(Quality {
            selector: audio_selector.clone(),
            pixels: 0,
            resolution: String::new(),
            container: orig_container,
            bytes,
            estimated: est,
            fps: 0,
            separate_audio: false,
            codec: codec.to_string(),
            share_key: String::new(),
            convert_from: 0,
            kbps,
            kind: MediaKind::Audio,
            audio_format: "original".to_string(),
        });
        result.push(Quality {
            selector: audio_selector.clone(),
            pixels: 0,
            resolution: String::new(),
            container: "MP3".to_string(),
            bytes,
            estimated: true,
            fps: 0,
            separate_audio: false,
            codec: "MP3".to_string(),
            share_key: String::new(),
            convert_from: 0,
            kbps,
            kind: MediaKind::Audio,
            audio_format: "mp3".to_string(),
        });
        result.push(Quality {
            selector: audio_selector,
            pixels: 0,
            resolution: String::new(),
            container: "FLAC".to_string(),
            bytes: 0,
            estimated: true,
            fps: 0,
            separate_audio: false,
            codec: "FLAC".to_string(),
            share_key: String::new(),
            convert_from: 0,
            kbps: 0,
            kind: MediaKind::Audio,
            audio_format: "flac".to_string(),
        });
    }

    if result.is_empty() && drm {
        return Err(EngineError::msg("媒体受 DRM 保护，无法下载。"));
    }
    Ok(result)
}

fn format_selector(video: &Track, audio: Option<&Track>, safe_id: &Regex) -> String {
    let mut dim = String::new();
    if video.height > 0 {
        dim.push_str(&format!("[height={}]", video.height));
    }
    if video.width > 0 {
        dim.push_str(&format!("[width={}]", video.width));
    }
    let fallback = format!("bv*{dim}+ba/b{dim}/bv{dim}");
    if !safe_id.is_match(&video.id) {
        return fallback;
    }
    let mut expr = video.id.clone();
    if let Some(a) = audio {
        if safe_id.is_match(&a.id) {
            expr.push_str(&format!("+{}/{}+ba", a.id, video.id));
        } else {
            expr.push_str("+ba");
        }
    }
    format!("{expr}/{fallback}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_manual_and_auto_subtitle_tracks_without_duplicates() {
        let json = r#"{
            "title": "Demo",
            "duration": 120,
            "formats": [{"format_id": "22", "ext": "mp4", "width": 1280, "height": 720, "vcodec": "avc1", "acodec": "mp4a"}],
            "subtitles": {
                "en": [{"ext": "vtt", "name": "English"}],
                "zh-Hans": [{"ext": "vtt", "name": "Chinese (Simplified)"}],
                "danmaku": [{"ext": "xml"}],
                "live_chat": [{"ext": "json"}]
            },
            "automatic_captions": {
                "en": [{"ext": "vtt"}],
                "en-orig": [{"ext": "vtt", "name": "English (Original)"}],
                "ja": [{"ext": "vtt", "name": "Japanese"}],
                "fr": [{"ext": "vtt", "name": "French"}]
            }
        }"#;
        let res = read_metadata(json, &Target::new("https://www.youtube.com/watch?v=abc"), 0).unwrap();
        assert!(res.has_subtitles);
        assert!(res.has_danmaku);
        // Manual tracks come first (zh-Hans before en), then auto tracks (en-orig before ja before fr)
        assert_eq!(res.subtitle_tracks.len(), 5);
        assert_eq!(res.subtitle_tracks[0].code, "zh-Hans");
        assert!(!res.subtitle_tracks[0].auto);
        assert_eq!(res.subtitle_tracks[0].label, "简体中文");
        assert_eq!(res.subtitle_tracks[1].code, "en");
        assert!(!res.subtitle_tracks[1].auto);
        assert_eq!(res.subtitle_tracks[2].code, "en-orig");
        assert!(res.subtitle_tracks[2].auto);
        assert_eq!(res.subtitle_tracks[2].label, "英语 (原声)");
        assert_eq!(res.subtitle_tracks[3].code, "ja");
        assert!(res.subtitle_tracks[3].auto);
        assert_eq!(res.subtitle_tracks[4].code, "fr");
        assert_eq!(res.subtitle_tracks[4].label, "法语");
    }

    #[test]
    fn prefers_original_audio_over_ai_dubs_and_exposes_4k_codec_choices() {
        let json = r#"{
            "title": "4K Multi-Audio",
            "thumbnail": "http://i0.hdslb.com/bfs/archive/test.jpg",
            "formats": [
                {"format_id": "251-en", "ext": "webm", "vcodec": "none", "acodec": "opus", "abr": 128, "language": "en", "language_preference": 10, "format_note": "English (original)"},
                {"format_id": "251-es", "ext": "webm", "vcodec": "none", "acodec": "opus", "abr": 132, "language": "es", "language_preference": -10, "format_note": "Spanish (dubbed)"},
                {"format_id": "251-drc", "ext": "webm", "vcodec": "none", "acodec": "opus", "abr": 128, "language": "en", "language_preference": 10, "format_note": "English (original), DRC"},
                {"format_id": "401", "ext": "mp4", "width": 3840, "height": 2160, "fps": 60, "vcodec": "av01.0.12M.08", "acodec": "none", "tbr": 12000},
                {"format_id": "315", "ext": "webm", "width": 3840, "height": 2160, "fps": 60, "vcodec": "vp9", "acodec": "none", "tbr": 14000}
            ]
        }"#;
        let res = read_metadata(json, &Target::new("https://www.youtube.com/watch?v=xyz"), 0).unwrap();
        assert_eq!(res.thumbnail, "https://i0.hdslb.com/bfs/archive/test.jpg");
        let vids: Vec<_> = res.formats.iter().filter(|q| q.effective_kind() == MediaKind::Video).collect();
        assert_eq!(vids.len(), 2, "4K should expose both VP9 and AV1 choices");
        assert_eq!(vids[0].codec, "VP9");
        assert_eq!(vids[1].codec, "AV1");
        assert!(vids[0].selector.contains("+251-en/"), "must choose original audio over dubbed/DRC: {}", vids[0].selector);
        let orig_audio = res.formats.iter().find(|q| q.audio_format == "original").unwrap();
        assert!(orig_audio.selector.starts_with("251-en/"), "audio format must pick original track");
    }
}
