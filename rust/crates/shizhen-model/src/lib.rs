use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("{0}")]
    Message(String),
    #[error("{0}")]
    UnsupportedPage(String),
    #[error("播放清单包含受 DRM 或不支持的加密保护内容，无法下载。")]
    ProtectedMedia,
    #[error("操作已取消。")]
    Cancelled,
}

impl EngineError {
    pub fn msg(s: impl Into<String>) -> Self {
        Self::Message(s.into())
    }
    pub fn unsupported(s: impl Into<String>) -> Self {
        Self::UnsupportedPage(s.into())
    }
}

pub type Result<T> = std::result::Result<T, EngineError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MediaKind {
    #[default]
    Video,
    Audio,
    Magnet,
    File,
    Gallery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SubtitleMode {
    #[default]
    None,
    External,
    Embed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CompanionOptions {
    #[serde(default)]
    pub subtitles: SubtitleMode,
    #[serde(default = "CompanionOptions::default_langs")]
    pub subtitle_langs: String,
    #[serde(default)]
    pub include_auto_subs: bool,
    #[serde(default)]
    pub save_cover: bool,
    #[serde(default)]
    pub save_danmaku: bool,
}

impl Default for CompanionOptions {
    fn default() -> Self {
        Self {
            subtitles: SubtitleMode::None,
            subtitle_langs: Self::default_langs(),
            include_auto_subs: false,
            save_cover: false,
            save_danmaku: false,
        }
    }
}

impl CompanionOptions {
    pub const DEFAULT_LANGS: &'static str = "zh-Hans,zh-Hant,zh,en";

    pub fn default_langs() -> String {
        Self::DEFAULT_LANGS.to_string()
    }

    pub fn has_any(&self) -> bool {
        self.subtitles != SubtitleMode::None || self.save_cover || self.save_danmaku
    }

    pub fn sanitize_langs(raw: &str) -> String {
        let mut seen = Vec::new();
        for part in raw.split(',').map(str::trim) {
            if part.is_empty() || part.len() > 32 {
                continue;
            }
            if !part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '*'))
            {
                continue;
            }
            if !seen.iter().any(|x: &String| x.eq_ignore_ascii_case(part)) {
                seen.push(part.to_string());
                if seen.len() >= 24 {
                    break;
                }
            }
        }
        if seen.is_empty() {
            Self::default_langs()
        } else {
            seen.join(",")
        }
    }

    pub fn normalize(mut self) -> Self {
        self.subtitle_langs = Self::sanitize_langs(&self.subtitle_langs);
        self
    }

    pub fn summary(&self) -> String {
        let mut items = Vec::new();
        match self.subtitles {
            SubtitleMode::External => items.push("外挂字幕"),
            SubtitleMode::Embed => items.push("内嵌字幕"),
            SubtitleMode::None => {}
        }
        if self.save_cover {
            items.push("封面");
        }
        if self.save_danmaku {
            items.push("弹幕");
        }
        items.join(" + ")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ClipRange {
    pub start_seconds: f64,
    #[serde(default)]
    pub end_seconds: Option<f64>,
}

impl ClipRange {
    pub fn is_valid(&self) -> bool {
        self.start_seconds.is_finite()
            && self.start_seconds >= 0.0
            && match self.end_seconds {
                None => true,
                Some(e) => e.is_finite() && e > self.start_seconds && e < 300_000_000.0,
            }
    }

    pub fn label(&self) -> String {
        let end = match self.end_seconds {
            Some(e) => display::timestamp(e),
            None => "结尾".to_string(),
        };
        format!("{}–{}", display::timestamp(self.start_seconds), end)
    }

    pub fn parse_time(text: &str) -> Option<f64> {
        let s = text.trim().replace('：', ":");
        if s.is_empty() {
            return None;
        }
        let parts: Vec<&str> = s.split(':').collect();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        let mut total = 0.0;
        for (i, part) in parts.iter().enumerate() {
            let v: f64 = part.parse().ok()?;
            if !v.is_finite() || v < 0.0 || (i > 0 && v >= 60.0) {
                return None;
            }
            total = total * 60.0 + v;
        }
        if total >= 300_000_000.0 {
            return None;
        }
        Some((total * 1000.0).round() / 1000.0)
    }

    pub fn try_parse(
        start_text: &str,
        end_text: &str,
        max_duration: Option<f64>,
    ) -> std::result::Result<Option<Self>, String> {
        let has_start = !start_text.trim().is_empty();
        let has_end = !end_text.trim().is_empty();
        if !has_start && !has_end {
            return Ok(None);
        }
        let start = if has_start {
            Self::parse_time(start_text)
                .ok_or_else(|| "开始时间格式无效，请使用如 00:30 或 01:02:03。".to_string())?
        } else {
            0.0
        };
        let end = if has_end {
            Some(
                Self::parse_time(end_text)
                    .ok_or_else(|| "结束时间格式无效，请使用如 02:15 或 01:05:00。".to_string())?,
            )
        } else {
            None
        };
        if let Some(e) = end
            && e <= start
        {
            return Err("结束时间必须大于开始时间。".to_string());
        }
        if let Some(max) = max_duration
            && max > 0.0
        {
            if start >= max {
                return Err(format!("开始时间超出总时长（{}）。", display::timestamp(max)));
            }
            if let Some(e) = end
                && e > max + 1.0
            {
                return Err(format!("结束时间超出总时长（{}）。", display::timestamp(max)));
            }
        }
        Ok(Some(Self {
            start_seconds: start,
            end_seconds: end,
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Target {
    pub url: String,
    #[serde(default)]
    pub item: Option<i32>,
    #[serde(default)]
    pub from_page: bool,
}

impl Target {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            item: None,
            from_page: false,
        }
    }

    pub fn is_magnet(&self) -> bool {
        self.url.len() >= 7 && self.url[..7].eq_ignore_ascii_case("magnet:")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Quality {
    pub selector: String,
    #[serde(default)]
    pub pixels: i32,
    #[serde(default)]
    pub resolution: String,
    #[serde(default)]
    pub container: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub estimated: bool,
    #[serde(default)]
    pub fps: i32,
    #[serde(default)]
    pub separate_audio: bool,
    #[serde(default)]
    pub codec: String,
    #[serde(default)]
    pub share_key: String,
    #[serde(default)]
    pub convert_from: i32,
    #[serde(default)]
    pub kbps: i32,
    #[serde(default)]
    pub kind: MediaKind,
    #[serde(default)]
    pub audio_format: String,
}

impl Quality {
    pub fn effective_kind(&self) -> MediaKind {
        if self.kind != MediaKind::Video {
            return self.kind;
        }
        match self.selector.as_str() {
            "magnet" => MediaKind::Magnet,
            "direct" => MediaKind::File,
            "gallery" => MediaKind::Gallery,
            _ => MediaKind::Video,
        }
    }

    pub fn label(&self) -> String {
        match self.effective_kind() {
            MediaKind::Magnet => "原文件".to_string(),
            MediaKind::File => {
                if self.container.trim().is_empty() {
                    "原始文件".to_string()
                } else {
                    self.container.clone()
                }
            }
            MediaKind::Gallery => "原图合集".to_string(),
            MediaKind::Audio => match self.audio_format.as_str() {
                "mp3" => "仅音频 · MP3",
                "flac" => "仅音频 · FLAC",
                "m4a" => "仅音频 · M4A",
                _ => "仅音频 · 原音轨",
            }
            .to_string(),
            MediaKind::Video => {
                if self.convert_from > 0 {
                    format!("{}p · 转码", self.pixels)
                } else if self.pixels > 0 {
                    format!("{}p", self.pixels)
                } else if self.kbps > 0 {
                    format!("{} kbps", self.kbps)
                } else {
                    "原始画质".to_string()
                }
            }
        }
    }

    pub fn pick(options: &[Quality], preferred: i32, allow_conversion: bool) -> Quality {
        if preferred < 0 {
            let wanted = match preferred {
                -2 => "mp3",
                -3 => "flac",
                _ => "original",
            };
            return options
                .iter()
                .find(|q| q.effective_kind() == MediaKind::Audio && q.audio_format == wanted)
                .or_else(|| options.iter().find(|q| q.effective_kind() == MediaKind::Audio))
                .unwrap_or(&options[0])
                .clone();
        }
        if preferred == 0 {
            return options
                .iter()
                .find(|q| q.effective_kind() == MediaKind::Video)
                .unwrap_or(&options[0])
                .clone();
        }
        let allowed = |q: &&Quality| {
            q.effective_kind() == MediaKind::Video
                && q.pixels > 0
                && (allow_conversion || q.convert_from == 0)
        };
        options
            .iter()
            .find(|q| allowed(q) && q.pixels <= preferred)
            .or_else(|| options.iter().rev().find(allowed))
            .or_else(|| options.iter().find(|q| q.effective_kind() == MediaKind::Video))
            .unwrap_or(&options[0])
            .clone()
    }

    pub fn magnet() -> Self {
        Self {
            selector: "magnet".into(),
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
            kind: MediaKind::Magnet,
            audio_format: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DirectMeta {
    pub file_name: String,
    pub extension: String,
    pub mime_type: String,
    pub supports_range: bool,
    pub content_length: u64,
    #[serde(default)]
    pub referer: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GalleryItem {
    pub index: i32,
    pub url: String,
    #[serde(default)]
    pub fallbacks: Vec<String>,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    #[serde(default)]
    pub live_video_url: Option<String>,
    #[serde(default)]
    pub label: String,
}

impl GalleryItem {
    pub fn has_live_video(&self) -> bool {
        self.live_video_url
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GallerySelection {
    pub indices: Vec<i32>,
    #[serde(default = "bool_true")]
    pub include_live_photos: bool,
    #[serde(default)]
    pub include_music: bool,
    #[serde(default)]
    pub convert_webp_to_jpg: bool,
}

fn bool_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MagnetSelection {
    pub indices: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Part {
    pub index: i32,
    pub title: String,
    pub duration: String,
    pub source: Target,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SubtitleTrack {
    pub code: String,
    pub label: String,
    #[serde(default)]
    pub auto: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ProbeResult {
    pub title: String,
    pub author: String,
    pub duration: String,
    pub thumbnail: String,
    pub formats: Vec<Quality>,
    pub entries: Vec<Part>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub duration_seconds: f64,
    #[serde(default)]
    pub has_subtitles: bool,
    #[serde(default)]
    pub subtitle_tracks: Vec<SubtitleTrack>,
    #[serde(default)]
    pub has_danmaku: bool,
    #[serde(default)]
    pub direct: Option<DirectMeta>,
    #[serde(default)]
    pub gallery_items: Option<Vec<GalleryItem>>,
    #[serde(default)]
    pub gallery_music_url: Option<String>,
}

impl ProbeResult {
    pub fn is_collection(&self) -> bool {
        !self.entries.is_empty()
    }
    pub fn is_gallery(&self) -> bool {
        self.gallery_items.as_ref().is_some_and(|v| !v.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Phase {
    #[default]
    Queued,
    Downloading,
    Processing,
    Pausing,
    Paused,
    Failed,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Job {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub source: Target,
    pub title: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub site: String,
    #[serde(default)]
    pub filename_template: String,
    pub quality: Quality,
    #[serde(default)]
    pub magnet: Option<MagnetSelection>,
    #[serde(default)]
    pub direct: Option<DirectMeta>,
    #[serde(default)]
    pub gallery: Option<GallerySelection>,
    #[serde(default)]
    pub companions: Option<CompanionOptions>,
    #[serde(default)]
    pub clip: Option<ClipRange>,
    #[serde(default)]
    pub thumbnail: String,
    pub directory: String,
    #[serde(default)]
    pub duration: String,
    #[serde(default)]
    pub phase: Phase,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub percent: f64,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub file_size: u64,
    #[serde(default)]
    pub saved_pixels: i32,
    #[serde(default)]
    pub saved_duration: String,
    #[serde(default)]
    pub companion_files: Vec<String>,
    #[serde(default)]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mcp: bool,
    /// Visible during the current session only. Never written into state.json.
    #[serde(skip)]
    pub transient: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Transfer {
    pub percent: f64,
    pub bytes: u64,
    pub total: u64,
    #[serde(default)]
    pub total_estimated: bool,
    pub speed: f64,
    pub eta: u64,
    pub step: String,
    pub peers: Option<usize>,
    pub upload_speed: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SavedFile {
    pub path: String,
    pub bytes: u64,
    pub pixels: i32,
    pub duration: String,
    pub companions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct CookieProfile {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub path: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Preferences {
    #[serde(default)]
    pub directory: String,
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default)]
    pub preferred_pixels: i32,
    #[serde(default = "default_threads")]
    pub direct_threads: usize,
    #[serde(default)]
    pub convert_webp_to_jpg: bool,
    #[serde(default)]
    pub cookie_file: String,
    #[serde(default)]
    pub cookie_profiles: Vec<CookieProfile>,
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default)]
    pub speed_limit_kbps: u64,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default)]
    pub filename_template: String,
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default = "default_true")]
    pub notify_on_complete: bool,
    #[serde(default = "default_post_action")]
    pub post_action: String,
    #[serde(default)]
    pub clipboard_watch: bool,
    #[serde(default = "default_nav_layout")]
    pub nav_layout: String,
    #[serde(default = "default_true")]
    pub use_system_accent: bool,
    #[serde(default)]
    pub companions: CompanionOptions,
}

fn default_theme() -> String {
    "system".to_string()
}
fn default_nav_layout() -> String {
    "top".to_string()
}
fn default_true() -> bool {
    true
}
fn default_post_action() -> String {
    "none".to_string()
}

impl Preferences {
    pub fn validate_proxy_url(raw: &str) -> Result<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        if trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
            return Err(EngineError::msg("代理地址格式无效或包含非法字符。"));
        }
        let lower = trimmed.to_ascii_lowercase();
        if !(lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("socks5://")
            || lower.starts_with("socks5h://"))
        {
            return Err(EngineError::msg(
                "代理地址请以 http://、https:// 或 socks5:// 开头（例如 http://127.0.0.1:7890）。",
            ));
        }
        let without_scheme = trimmed.split_once("://").map(|x| x.1).unwrap_or("");
        let host_port = without_scheme.rsplit('@').next().unwrap_or("");
        let host_port = host_port.split('/').next().unwrap_or("");
        if host_port.is_empty() || host_port.starts_with(':') {
            return Err(EngineError::msg("代理地址缺少主机名或端口。"));
        }
        Ok(trimmed.to_string())
    }

    /// Migrate legacy single `cookie_file` into `cookie_profiles` and keep the legacy field synced.
    pub fn normalize_cookies(&mut self) {
        self.cookie_profiles.retain(|p| !p.path.trim().is_empty());
        for p in &mut self.cookie_profiles {
            if p.id.trim().is_empty() {
                p.id = Uuid::new_v4().to_string();
            }
            p.path = p.path.trim().to_string();
            p.name = display::clean(&p.name, 60);
        }
        if self.cookie_profiles.is_empty() && !self.cookie_file.trim().is_empty() {
            let legacy = self.cookie_file.trim().to_string();
            self.cookie_profiles.push(CookieProfile {
                id: Uuid::new_v4().to_string(),
                name: String::new(),
                path: legacy,
                enabled: true,
            });
        }
        self.sync_legacy_cookie_file();
    }

    pub fn sync_legacy_cookie_file(&mut self) {
        self.cookie_file = self
            .cookie_profiles
            .iter()
            .find(|p| p.enabled && !p.path.trim().is_empty())
            .map(|p| p.path.clone())
            .unwrap_or_default();
    }

    pub fn active_cookie_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in &self.cookie_profiles {
            if p.enabled && !p.path.trim().is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&p.path)) {
                out.push(p.path.clone());
            }
        }
        if out.is_empty() && self.cookie_profiles.is_empty() && !self.cookie_file.trim().is_empty() {
            out.push(self.cookie_file.trim().to_string());
        }
        out
    }
}

fn default_concurrency() -> usize {
    2
}
fn default_threads() -> usize {
    4
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            directory: String::new(),
            concurrency: 2,
            preferred_pixels: 0,
            direct_threads: 4,
            convert_webp_to_jpg: false,
            cookie_file: String::new(),
            cookie_profiles: Vec::new(),
            proxy_url: String::new(),
            speed_limit_kbps: 0,
            theme: default_theme(),
            filename_template: String::new(),
            close_to_tray: true,
            notify_on_complete: true,
            post_action: default_post_action(),
            clipboard_watch: false,
            nav_layout: default_nav_layout(),
            use_system_accent: true,
            companions: CompanionOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LocalState {
    #[serde(default)]
    pub settings: Preferences,
    #[serde(default)]
    pub jobs: Vec<Job>,
}

pub mod display {
    pub fn duration(seconds: f64) -> String {
        if !(seconds.is_finite() && seconds > 0.0 && seconds < 300_000_000.0) {
            return String::new();
        }
        let secs = seconds.round().max(1.0) as u64;
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let s = secs % 60;
        if h >= 1 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m:02}:{s:02}")
        }
    }

    pub fn timestamp(seconds: f64) -> String {
        if !(seconds.is_finite() && seconds >= 0.0 && seconds < 300_000_000.0) {
            return "00:00".to_string();
        }
        let millis = (seconds * 1000.0).round() as u64;
        let secs = millis / 1000;
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let s = secs % 60;
        let mut clock = if h >= 1 {
            format!("{h:02}:{m:02}:{s:02}")
        } else {
            format!("{m:02}:{s:02}")
        };
        if millis % 1000 != 0 {
            clock.push_str(format!(".{:03}", millis % 1000).trim_end_matches('0'));
        }
        clock
    }

    pub fn size(mut bytes: f64) -> String {
        if !(bytes.is_finite() && bytes > 0.0) {
            return String::new();
        }
        const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
        let mut n = 0;
        while bytes >= 1024.0 && n < UNITS.len() - 1 {
            bytes /= 1024.0;
            n += 1;
        }
        if (bytes - bytes.round()).abs() < 0.05 {
            format!("{:.0} {}", bytes, UNITS[n])
        } else {
            format!("{:.1} {}", bytes, UNITS[n])
        }
    }

    pub fn clean(value: &str, limit: usize) -> String {
        value
            .chars()
            .filter(|&c| {
                !c.is_control()
                    && !('\u{202A}'..='\u{202E}').contains(&c)
                    && !('\u{2066}'..='\u{2069}').contains(&c)
            })
            .take(limit)
            .collect::<String>()
            .trim()
            .to_string()
    }
}
