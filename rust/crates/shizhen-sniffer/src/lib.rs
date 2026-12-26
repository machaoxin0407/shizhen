use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, COOKIE, ORIGIN, RANGE, REFERER, USER_AGENT};
use serde::{Deserialize, Serialize};
use shizhen_direct::accepts_url;
use shizhen_direct::throttle::build_http_client;
use shizhen_hls::{HlsDocument, PageKind, PageMedia, PageReader, identify_page_media, is_secondary_media};
use shizhen_model::{EngineError, Result, display};
use url::Url;

/// Result of attempting an in-browser WebView2 `fetch()` from the isolated InPrivate window.
#[derive(Debug)]
pub enum BrowserFetchOutcome {
    /// Browser fetch returned verified media bytes.
    Ok(Vec<u8>),
    /// Browser fetch hit CORS/network/401/403 or is unavailable — fall back to SessionHttp (`reqwest`).
    Fallback,
    /// Authoritative non-fallback error (404/410 expired, 429 rate-limit, invalid range/type/size, closed session).
    Err(EngineError),
}

/// Platform-agnostic provider of in-memory session cookies, User-Agent, and optional
/// in-browser fetch from the isolated InPrivate webview window ONLY
/// (never external browsers, never persisted to disk).
#[async_trait]
pub trait InPrivateCookieProvider: Send + Sync {
    async fn cookies_for(&self, url: &Url) -> Vec<SessionCookie>;
    async fn user_agent(&self) -> String;
    async fn browser_fetch(
        &self,
        _expected_page_url: &Url,
        _address: &Url,
        _limit: usize,
        _offset: Option<u64>,
    ) -> BrowserFetchOutcome {
        BrowserFetchOutcome::Fallback
    }
}

#[derive(Debug, Clone)]
pub struct SessionCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub is_secure: bool,
    pub expires_unix: i64,
}

/// Serializable media candidate sent to the frontend Sniffer UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnifferCandidateDto {
    pub url: String,
    pub kind: String,
    pub label: String,
    pub detail: String,
    pub host: String,
    pub secondary: bool,
    pub priority: i32,
    pub encrypted: bool,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub struct SnifferEntry {
    pub url: Url,
    pub kind: PageKind,
    pub manifest: Option<HlsDocument>,
    pub bytes: u64,
    pub headers: HashMap<String, String>,
}

impl SnifferEntry {
    pub fn host(&self) -> String {
        self.url.host_str().unwrap_or("").to_string()
    }

    pub fn is_encrypted(&self) -> bool {
        self.manifest.as_ref().is_some_and(|m| m.is_encrypted)
    }

    pub fn label(&self) -> String {
        if let Some(ref m) = self.manifest {
            if m.is_master() {
                return if m.variants.len() > 1 {
                    if m.is_encrypted {
                        "HLS  ·  多画质 · AES-128".into()
                    } else {
                        "HLS  ·  多画质".into()
                    }
                } else {
                    "HLS  ·  主播放清单".into()
                };
            }
            return if m.is_encrypted {
                "HLS  ·  AES-128 加密".into()
            } else {
                "HLS  ·  分段视频".into()
            };
        }
        match self.kind {
            PageKind::Hls => "HLS  ·  分段视频".into(),
            PageKind::Dash => "DASH  ·  自适应视频".into(),
            PageKind::File => "视频文件".into(),
        }
    }

    pub fn detail(&self) -> String {
        if let Some(ref m) = self.manifest {
            let choices: Vec<String> = m
                .choices()
                .into_iter()
                .take(4)
                .map(|q| q.label())
                .collect();
            let dur = if m.duration > 0.0 {
                display::duration(m.duration)
            } else {
                String::new()
            };
            return join_parts(&[&choices.join(" / "), &dur]);
        }
        let leaf = Path::new(self.url.path())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let sz = if self.bytes > 0 {
            display::size(self.bytes as f64)
        } else {
            String::new()
        };
        join_parts(&[leaf, &sz])
    }

    pub fn secondary(&self) -> bool {
        if is_secondary_media(&self.url) {
            return true;
        }
        if self.kind == PageKind::File && self.bytes > 0 && self.bytes < 240_000 {
            return true;
        }
        if let Some(ref m) = self.manifest {
            if m.duration > 0.0 && m.duration < 6.0 {
                return true;
            }
            if !m.variants.is_empty()
                && m.variants
                    .iter()
                    .all(|v| v.width == v.height && v.width > 0 && v.width <= 540)
            {
                return true;
            }
        }
        false
    }

    pub fn priority(&self) -> i32 {
        let mut p = if self.secondary() { -100 } else { 0 };
        p += if self.manifest.as_ref().is_some_and(|m| m.is_master()) {
            50
        } else {
            match self.kind {
                PageKind::Dash => 38,
                PageKind::Hls => 26,
                PageKind::File => 8,
            }
        };
        p
    }

    pub fn to_dto(&self) -> SnifferCandidateDto {
        SnifferCandidateDto {
            url: self.url.to_string(),
            kind: match self.kind {
                PageKind::Hls => "hls".into(),
                PageKind::Dash => "dash".into(),
                PageKind::File => "file".into(),
            },
            label: self.label(),
            detail: self.detail(),
            host: self.host(),
            secondary: self.secondary(),
            priority: self.priority(),
            encrypted: self.is_encrypted(),
            bytes: self.bytes,
        }
    }
}

/// Manages observed media responses for a single active InPrivate sniffer session.
pub struct SnifferCatalog {
    page_url: Mutex<String>,
    page_title: Mutex<String>,
    generation: Mutex<u64>,
    observed: Mutex<HashSet<String>>,
    children: Mutex<HashSet<String>>,
    items: Mutex<HashMap<String, SnifferEntry>>,
}

impl Default for SnifferCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl SnifferCatalog {
    pub fn new() -> Self {
        Self {
            page_url: Mutex::new(String::new()),
            page_title: Mutex::new(String::new()),
            generation: Mutex::new(0),
            observed: Mutex::new(HashSet::new()),
            children: Mutex::new(HashSet::new()),
            items: Mutex::new(HashMap::new()),
        }
    }

    pub fn begin_navigation(&self, url: &str) -> u64 {
        *self.page_url.lock().unwrap() = url.to_string();
        let mut generation = self.generation.lock().unwrap();
        *generation += 1;
        self.observed.lock().unwrap().clear();
        self.children.lock().unwrap().clear();
        self.items.lock().unwrap().clear();
        *generation
    }

    /// Update page URL on in-window navigation, preserving captured media on same-document `#fragment` changes.
    pub fn on_navigation_starting(&self, url: &str) -> bool {
        let prev = self.page_url.lock().unwrap().clone();
        if !prev.is_empty() && prev != url && strip_fragment(&prev) == strip_fragment(url) {
            *self.page_url.lock().unwrap() = url.to_string();
            return false;
        }
        self.begin_navigation(url);
        true
    }

    pub fn update_manifest(&self, url: &str, manifest: HlsDocument) {
        let mut items = self.items.lock().unwrap();
        if let Some(entry) = items.get_mut(url) {
            entry.manifest = Some(manifest);
        }
    }

    pub fn set_title(&self, title: &str) {
        let clean = display::clean(title, 180);
        if !clean.is_empty() {
            *self.page_title.lock().unwrap() = clean;
        }
    }

    pub fn page_url(&self) -> String {
        self.page_url.lock().unwrap().clone()
    }

    pub fn page_title(&self) -> String {
        self.page_title.lock().unwrap().clone()
    }

    pub fn generation(&self) -> u64 {
        *self.generation.lock().unwrap()
    }

    /// Check if `address` is a new eligible media resource for the active page.
    pub fn try_claim_resource(&self, address: &Url, content_type: &str) -> Option<(u64, PageKind)> {
        let page_str = self.page_url.lock().unwrap().clone();
        let page_uri = Url::parse(&page_str).ok()?;
        if !accepts_url(&page_uri, address) {
            return None;
        }
        if content_type.to_ascii_lowercase().starts_with("text/html") {
            return None;
        }
        let kind = identify_page_media(address, content_type)?;
        let mut obs = self.observed.lock().unwrap();
        if obs.len() >= 80 || !obs.insert(address.to_string()) {
            return None;
        }
        Some((*self.generation.lock().unwrap(), kind))
    }

    /// Record an observed media entry if the page generation still matches.
    pub fn record_entry(&self, generation: u64, entry: SnifferEntry) -> bool {
        if *self.generation.lock().unwrap() != generation {
            return false;
        }
        if let Some(ref doc) = entry.manifest {
            let mut children = self.children.lock().unwrap();
            if doc.is_master() {
                for v in &doc.variants {
                    children.insert(v.url.to_string());
                    if let Some(ref a) = v.audio {
                        children.insert(a.to_string());
                    }
                }
            } else {
                for seg in &doc.pieces {
                    children.insert(seg.url.to_string());
                }
            }
        }
        let key = entry.url.to_string();
        self.items.lock().unwrap().insert(key, entry);
        true
    }

    /// Return prioritized candidates, hiding child variant/segment URLs already covered by a master playlist.
    pub fn candidates(&self, include_secondary: bool) -> Vec<SnifferCandidateDto> {
        let children = self.children.lock().unwrap();
        let items = self.items.lock().unwrap();
        let mut list: Vec<&SnifferEntry> = items
            .values()
            .filter(|e| !children.contains(e.url.as_str()))
            .filter(|e| include_secondary || !e.secondary())
            .collect();
        if list.is_empty() && !include_secondary {
            // If only secondary items exist, surface them so the user isn't stuck with an empty list.
            list = items
                .values()
                .filter(|e| !children.contains(e.url.as_str()))
                .collect();
        }
        list.sort_by(|a, b| b.priority().cmp(&a.priority()).then_with(|| a.url.as_str().cmp(b.url.as_str())));
        list.into_iter().map(SnifferEntry::to_dto).collect()
    }

    pub fn get_entry(&self, url: &str) -> Option<SnifferEntry> {
        self.items.lock().unwrap().get(url).cloned()
    }
}

fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

fn join_parts(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("  ·  ")
}

/// Strictly bounded HTTP session reader backed ONLY by an isolated InPrivate webview's
/// in-memory cookies and headers (never external browsers, never saved to disk).
pub struct InPrivateSessionReader {
    page_url: Url,
    available: AtomicBool,
    cookies: Arc<dyn InPrivateCookieProvider>,
    http: reqwest::Client,
    captured_headers: HashMap<String, String>,
    cached_ua: tokio::sync::OnceCell<String>,
}

impl InPrivateSessionReader {
    pub fn new(page_url: Url, cookies: Arc<dyn InPrivateCookieProvider>) -> Self {
        Self::new_with_config(page_url, cookies, None, HashMap::new())
    }

    pub fn new_with_proxy(
        page_url: Url,
        cookies: Arc<dyn InPrivateCookieProvider>,
        proxy_url: Option<&str>,
    ) -> Self {
        Self::new_with_config(page_url, cookies, proxy_url, HashMap::new())
    }

    pub fn new_with_config(
        page_url: Url,
        cookies: Arc<dyn InPrivateCookieProvider>,
        proxy_url: Option<&str>,
        captured_headers: HashMap<String, String>,
    ) -> Self {
        let http = build_http_client(
            proxy_url,
            Duration::from_secs(15),
            Some(Duration::from_secs(45)),
            reqwest::redirect::Policy::none(),
            None,
        );
        Self {
            page_url,
            available: AtomicBool::new(true),
            cookies,
            http,
            captured_headers,
            cached_ua: tokio::sync::OnceCell::new(),
        }
    }

    pub fn build_page_media(
        self: &Arc<Self>,
        entry: &SnifferEntry,
        title: String,
    ) -> PageMedia {
        PageMedia {
            address: entry.url.clone(),
            kind: entry.kind,
            title,
            reader: self.clone(),
            manifest: entry.manifest.clone(),
            headers: if entry.headers.is_empty() {
                None
            } else {
                Some(entry.headers.clone())
            },
        }
    }
}

#[async_trait]
impl PageReader for InPrivateSessionReader {
    fn available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    async fn read(&self, address: &Url, limit: usize, offset: Option<u64>) -> Result<Vec<u8>> {
        if !self.available() || !accepts_url(&self.page_url, address) || limit == 0 || limit > 33_554_432 {
            return Err(EngineError::msg("网页会话已结束。请重新识别原网页并选择视频。"));
        }
        if let Some(start) = offset
            && start.checked_add(limit as u64 - 1).is_none()
        {
            return Err(EngineError::msg("播放清单的分段范围无效。"));
        }

        // 1. Browser-context fetch FIRST: uses Chromium's real TLS/HTTP2 fingerprint, Origin,
        //    Referer, Sec-Fetch-* headers, and InPrivate session cookies (matching what played
        //    the video on anti-bot / Cloudflare CDNs).
        match self.cookies.browser_fetch(&self.page_url, address, limit, offset).await {
            BrowserFetchOutcome::Ok(bytes) => return Ok(bytes),
            BrowserFetchOutcome::Err(err) => return Err(err),
            BrowserFetchOutcome::Fallback => {}
        }

        if !self.available() {
            return Err(EngineError::msg("网页会话已结束。请重新识别原网页并选择视频。"));
        }

        // 2. Fallback: isolated InPrivate SessionHttp (`reqwest`) with WebView2 CookieManager cookies
        //    and captured Referer / Origin / User-Agent headers (UA cached once per session reader).
        let ua = self
            .cached_ua
            .get_or_init(|| async { self.cookies.user_agent().await })
            .await
            .as_str();
        let mut current = address.clone();

        for _hop in 0..=5 {
            if !self.available() {
                return Err(EngineError::msg("网页会话已结束。请重新识别原网页并选择视频。"));
            }
            if !accepts_url(&self.page_url, &current) {
                return Err(EngineError::msg("网页分段跳转到了不支持的地址。"));
            }
            let cookie_hdr = self.cookie_header(&current).await;
            let referer_val = self
                .captured_headers
                .get("Referer")
                .or_else(|| self.captured_headers.get("referer"))
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(self.page_url.as_str());
            let mut req = self
                .http
                .get(current.clone())
                .header(REFERER, referer_val)
                .header(ACCEPT, "*/*");
            if let Some(origin_val) = self
                .captured_headers
                .get("Origin")
                .or_else(|| self.captured_headers.get("origin"))
                .filter(|s| !s.trim().is_empty())
            {
                req = req.header(ORIGIN, origin_val.as_str());
            }
            let effective_ua = if !ua.trim().is_empty() {
                ua
            } else {
                self.captured_headers
                    .get("User-Agent")
                    .or_else(|| self.captured_headers.get("user-agent"))
                    .map(String::as_str)
                    .unwrap_or("")
            };
            if !effective_ua.trim().is_empty() {
                req = req.header(USER_AGENT, effective_ua);
            }
            if let Some(ref c) = cookie_hdr
                && !c.is_empty()
            {
                req = req.header(COOKIE, c.as_str());
            }
            if let Some(start) = offset {
                let end = start
                    .checked_add(limit as u64 - 1)
                    .ok_or_else(|| EngineError::msg("播放清单的分段范围无效。"))?;
                req = req.header(RANGE, format!("bytes={start}-{end}"));
            }
            let resp = req
                .send()
                .await
                .map_err(|_| EngineError::msg("网页无法读取该分段，可能受到网络或访问权限限制。"))?;
            let status = resp.status();
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = resp.headers().get(reqwest::header::LOCATION)
                && let Ok(loc_str) = loc.to_str()
            {
                let next = current
                    .join(loc_str)
                    .map_err(|_| EngineError::msg("网页分段跳转到了不支持的地址。"))?;
                if !accepts_url(&self.page_url, &next) {
                    return Err(EngineError::msg("网页分段跳转到了不支持的地址。"));
                }
                current = next;
                continue;
            }
            if matches!(status.as_u16(), 401 | 403) {
                return Err(EngineError::msg(
                    "网站不允许读取此视频分段。请检查访问权限或使用网站提供的保存方式。",
                ));
            }
            if matches!(status.as_u16(), 404 | 410) {
                return Err(EngineError::msg("播放地址已过期。请重新打开网页并选择视频。"));
            }
            if status.as_u16() == 429 {
                return Err(EngineError::msg("站点请求过于频繁，请稍后重试。"));
            }
            if !status.is_success() {
                return Err(EngineError::msg(
                    "网页无法读取该分段，可能受到网络或访问权限限制。",
                ));
            }
            if let Some(expected_start) = offset {
                let expected_prefix = format!(
                    "bytes {expected_start}-{}/",
                    expected_start + limit as u64 - 1
                );
                let cr = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if status.as_u16() != 206 || !cr.to_ascii_lowercase().starts_with(&expected_prefix) {
                    return Err(EngineError::msg(
                        "网页未返回所需字节范围，无法确认分段位置。请选择其他来源。",
                    ));
                }
            }
            let mime = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if mime.starts_with("text/html")
                || mime.starts_with("application/json")
                || mime.starts_with("image/")
            {
                return Err(EngineError::msg("网页返回了文本或图片，无法保存为视频。"));
            }
            if resp.content_length().is_some_and(|cl| cl > limit as u64) {
                return Err(EngineError::msg("网页视频分段过大。请尝试较低画质。"));
            }
            let mut out = Vec::new();
            let mut stream = resp;
            while let Some(chunk) = stream
                .chunk()
                .await
                .map_err(|_| EngineError::msg("读取网页视频分段时连接中断。"))?
            {
                if out.len() + chunk.len() > limit {
                    return Err(EngineError::msg("网页视频分段过大。请尝试较低画质。"));
                }
                out.extend_from_slice(&chunk);
            }
            if offset.is_some() && out.len() != limit {
                return Err(EngineError::msg(
                    "网页未返回所需字节范围，无法确认分段位置。请选择其他来源。",
                ));
            }
            if out.is_empty() {
                return Err(EngineError::msg("网页没有返回有效的视频分段。"));
            }
            return Ok(out);
        }
        Err(EngineError::msg("网页分段跳转次数过多，请重新选择视频来源。"))
    }

    async fn cookie_header(&self, address: &Url) -> Option<String> {
        if !self.available() {
            return None;
        }
        let cookies = self.cookies.cookies_for(address).await;
        if cookies.is_empty() {
            return None;
        }
        let pairs: Vec<String> = cookies
            .into_iter()
            .filter(|c| !c.name.chars().any(char::is_control) && !c.value.chars().any(char::is_control))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }

    async fn netscape_cookies(&self, address: &Url) -> Option<String> {
        if !self.available() {
            return None;
        }
        let cookies = self.cookies.cookies_for(address).await;
        if cookies.is_empty() {
            return None;
        }
        let mut out = String::from("# Netscape HTTP Cookie File\n");
        let mut count = 0usize;
        for c in cookies {
            if c.name.chars().any(char::is_control) || c.value.chars().any(char::is_control) {
                continue;
            }
            let include_sub = if c.domain.starts_with('.') { "TRUE" } else { "FALSE" };
            let secure = if c.is_secure { "TRUE" } else { "FALSE" };
            let exp = c.expires_unix.max(0);
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                c.domain, include_sub, c.path, secure, exp, c.name, c.value
            ));
            count += 1;
        }
        (count > 0).then_some(out)
    }

    fn release(&self) {
        self.available.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_preserves_candidates_on_fragment_only_change() {
        let cat = SnifferCatalog::new();
        let gen1 = cat.begin_navigation("https://example.com/watch?v=1");
        let media_url = Url::parse("https://cdn.example.com/video.mp4").unwrap();
        let claimed = cat.try_claim_resource(&media_url, "video/mp4");
        assert_eq!(claimed, Some((gen1, PageKind::File)));
        assert!(cat.record_entry(
            gen1,
            SnifferEntry {
                url: media_url.clone(),
                kind: PageKind::File,
                manifest: None,
                bytes: 1_000_000,
                headers: HashMap::new(),
            }
        ));
        assert_eq!(cat.candidates(false).len(), 1);

        // Fragment-only change must NOT clear captured media
        assert!(!cat.on_navigation_starting("https://example.com/watch?v=1#comments"));
        assert_eq!(cat.candidates(false).len(), 1);
        assert_eq!(cat.page_url(), "https://example.com/watch?v=1#comments");

        // Navigating to a different page MUST clear captured media
        assert!(cat.on_navigation_starting("https://example.com/watch?v=2"));
        assert_eq!(cat.candidates(false).len(), 0);
    }

    struct MockBrowserProvider {
        payload: Vec<u8>,
    }

    #[async_trait]
    impl InPrivateCookieProvider for MockBrowserProvider {
        async fn cookies_for(&self, _url: &Url) -> Vec<SessionCookie> {
            vec![]
        }
        async fn user_agent(&self) -> String {
            "MockBrowser/1.0".into()
        }
        async fn browser_fetch(
            &self,
            _expected_page_url: &Url,
            _address: &Url,
            _limit: usize,
            _offset: Option<u64>,
        ) -> BrowserFetchOutcome {
            BrowserFetchOutcome::Ok(self.payload.clone())
        }
    }

    #[tokio::test]
    async fn session_reader_prefers_browser_fetch() {
        let page = Url::parse("https://example.com/watch").unwrap();
        let seg = Url::parse("https://cdn.example.com/seg0.ts").unwrap();
        let provider = Arc::new(MockBrowserProvider {
            payload: vec![0x47, 0x40, 0x00, 0x10],
        });
        let reader = InPrivateSessionReader::new(page, provider);
        let got = reader.read(&seg, 1024, None).await.expect("browser fetch ok");
        assert_eq!(got, vec![0x47, 0x40, 0x00, 0x10]);
    }
}
