use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use serde::Serialize;
use shizhen_hls::{HlsDocument, PageMedia, PageReader};
use shizhen_model::{EngineError, Result};
use shizhen_platforms::{check_http_url, extract_links};
use shizhen_sniffer::{
    BrowserFetchOutcome, InPrivateCookieProvider, InPrivateSessionReader, SessionCookie,
    SnifferCandidateDto, SnifferCatalog, SnifferEntry,
};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
use url::Url;

pub const SNIFFER_LABEL: &str = "sniffer";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnifferStatusDto {
    pub open: bool,
    pub muted: bool,
    pub page_url: String,
    pub page_title: String,
    pub candidates: Vec<SnifferCandidateDto>,
}

#[cfg(target_os = "windows")]
struct PendingBrowserFetch {
    limit: usize,
    tx: tokio::sync::oneshot::Sender<BrowserFetchOutcome>,
}

pub struct SnifferManager {
    pub catalog: Arc<SnifferCatalog>,
    pub muted: AtomicBool,
    pub browser_fetch_hits: AtomicUsize,
    include_secondary: AtomicBool,
    open_lock: Mutex<()>,
    active_proxy: Mutex<Option<String>>,
    active_readers: Mutex<Vec<Weak<InPrivateSessionReader>>>,
    last_inspected: Mutex<Option<(String, SnifferEntry, String)>>,
    #[cfg(target_os = "windows")]
    pending_fetches: Mutex<HashMap<String, PendingBrowserFetch>>,
}

impl Default for SnifferManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SnifferManager {
    pub fn new() -> Self {
        Self {
            catalog: Arc::new(SnifferCatalog::new()),
            muted: AtomicBool::new(true),
            browser_fetch_hits: AtomicUsize::new(0),
            include_secondary: AtomicBool::new(false),
            open_lock: Mutex::new(()),
            active_proxy: Mutex::new(None),
            active_readers: Mutex::new(Vec::new()),
            last_inspected: Mutex::new(None),
            #[cfg(target_os = "windows")]
            pending_fetches: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_include_secondary(&self, include: bool) {
        self.include_secondary.store(include, Ordering::Relaxed);
    }

    pub fn snapshot(&self, app: &AppHandle, include_secondary: bool) -> SnifferStatusDto {
        self.snapshot_with_open(app.get_webview_window(SNIFFER_LABEL).is_some(), include_secondary)
    }

    pub fn snapshot_current(&self, app: &AppHandle) -> SnifferStatusDto {
        self.snapshot(app, self.include_secondary.load(Ordering::Relaxed))
    }

    fn snapshot_with_open(&self, open: bool, include_secondary: bool) -> SnifferStatusDto {
        SnifferStatusDto {
            open,
            muted: self.muted.load(Ordering::Relaxed),
            page_url: self.catalog.page_url(),
            page_title: self.catalog.page_title(),
            candidates: self.catalog.candidates(include_secondary),
        }
    }

    pub fn emit_update(&self, app: &AppHandle) {
        let include_sec = self.include_secondary.load(Ordering::Relaxed);
        let dto = self.snapshot(app, include_sec);
        let _ = app.emit("sniffer:update", dto);
    }

    fn emit_closed(&self, app: &AppHandle) {
        let include_sec = self.include_secondary.load(Ordering::Relaxed);
        let dto = self.snapshot_with_open(false, include_sec);
        let _ = app.emit("sniffer:update", dto);
    }

    fn release_all_readers(&self) {
        let readers = std::mem::take(&mut *self.active_readers.lock().unwrap());
        for w in readers {
            if let Some(r) = w.upgrade() {
                r.release();
            }
        }
        #[cfg(target_os = "windows")]
        {
            let pending = std::mem::take(&mut *self.pending_fetches.lock().unwrap());
            for (_, req) in pending {
                let _ = req.tx.send(BrowserFetchOutcome::Err(EngineError::msg(
                    "网页会话已结束。请重新识别原网页并选择视频。",
                )));
            }
        }
    }

    pub fn remember_inspected_manifest(&self, candidate_url: &str, manifest: Option<&HlsDocument>) {
        if let Some(doc) = manifest {
            self.catalog.update_manifest(candidate_url, doc.clone());
            if let Some((ref u, ref mut entry, _)) = *self.last_inspected.lock().unwrap()
                && u == candidate_url
            {
                entry.manifest = Some(doc.clone());
            }
        }
    }

    fn normalize_input_url(raw_url: &str) -> Result<String> {
        let trimmed = raw_url.trim();
        if let Some(clean) = check_http_url(trimmed) {
            return Ok(clean);
        }
        let (links, _) = extract_links(trimmed);
        if let Some(first_http) = links.into_iter().find_map(|u| check_http_url(&u)) {
            return Ok(first_http);
        }
        if !trimmed.is_empty()
            && !trimmed.contains(char::is_whitespace)
            && !trimmed.contains("://")
            && trimmed.contains('.')
            && let Some(clean) = check_http_url(&format!("https://{trimmed}"))
        {
            return Ok(clean);
        }
        Err(EngineError::msg("请输入有效的 HTTP 或 HTTPS 网页地址。"))
    }

    fn abort_pending_fetches_to_fallback(&self) {
        #[cfg(target_os = "windows")]
        {
            let pending = std::mem::take(&mut *self.pending_fetches.lock().unwrap());
            for (_, req) in pending {
                let _ = req.tx.send(BrowserFetchOutcome::Fallback);
            }
        }
    }

    fn has_active_readers(&self) -> bool {
        let mut list = self.active_readers.lock().unwrap();
        list.retain(|w| w.strong_count() > 0);
        !list.is_empty()
    }

    fn normalize_webview_proxy(proxy_url: Option<&str>) -> Option<String> {
        let raw = proxy_url.map(str::trim).filter(|s| !s.is_empty())?;
        // WebView2 / Chromium accepts `http://`, `https://`, and `socks5://` (normalize `socks5h://`)
        let normalized = if raw.len() >= 10 && raw[..10].eq_ignore_ascii_case("socks5h://") {
            format!("socks5://{}", &raw[10..])
        } else {
            raw.to_string()
        };
        Url::parse(&normalized).ok().map(|u| u.to_string())
    }

    /// NOTE: Must NEVER be called synchronously on the Win32 main UI thread, because
    /// `WebviewWindowBuilder::build()` pumps WebView2 creation via the main thread and would deadlock!
    pub fn open_or_navigate(
        self: &Arc<Self>,
        app: &AppHandle,
        data_dir: &std::path::Path,
        raw_url: &str,
        proxy_url: Option<&str>,
        hidden_for_test: bool,
    ) -> Result<()> {
        let _guard = self.open_lock.lock().unwrap();
        let clean = Self::normalize_input_url(raw_url)?;
        let parsed = Url::parse(&clean)
            .map_err(|_| EngineError::msg("网页地址格式无效。"))?;
        let desired_proxy = Self::normalize_webview_proxy(proxy_url);

        let hide_window = hidden_for_test || std::env::var("SHIZHEN_TEST_HOME").is_ok();
        if let Some(win) = app.get_webview_window(SNIFFER_LABEL) {
            let proxy_changed = *self.active_proxy.lock().unwrap() != desired_proxy;
            if proxy_changed && !self.has_active_readers() {
                // Recreate idle privacy window so the updated proxy setting takes effect immediately
                let _ = win.close();
                for _ in 0..25 {
                    std::thread::sleep(std::time::Duration::from_millis(60));
                    if app.get_webview_window(SNIFFER_LABEL).is_none() {
                        break;
                    }
                }
            } else {
                self.abort_pending_fetches_to_fallback();
                self.catalog.begin_navigation(&clean);
                let _ = win.navigate(parsed);
                if !hide_window {
                    let _ = win.unminimize();
                    let _ = win.show();
                    let _ = win.set_focus();
                }
                self.emit_update(app);
                return Ok(());
            }
        }

        self.catalog.begin_navigation(&clean);
        self.muted.store(true, Ordering::Relaxed);
        *self.active_proxy.lock().unwrap() = desired_proxy.clone();

        // On Windows, create the WebView2 window on `about:blank` first, attach all native
        // response/navigation/mute hooks, and ONLY THEN navigate to `clean` so early media
        // manifests, short-link redirects, and audio mute are never missed by a startup race.
        #[cfg(target_os = "windows")]
        let initial_url = Url::parse("about:blank").unwrap();
        #[cfg(not(target_os = "windows"))]
        let initial_url = parsed;

        #[allow(unused_mut)]
        let mut builder = WebviewWindowBuilder::new(app, SNIFFER_LABEL, WebviewUrl::External(initial_url))
            .title("拾帧 · 网页识别（隐私隔离）")
            .inner_size(1040.0, 700.0)
            .incognito(true)
            .data_directory(data_dir.join("WebView"))
            .visible(!hide_window);

        if let Some(ref px_str) = desired_proxy
            && let Ok(px_url) = Url::parse(px_str)
        {
            builder = builder.proxy_url(px_url);
        }

        #[cfg(not(target_os = "windows"))]
        {
            // Cross-platform JS fallback hook for macOS / Linux ephemeral webviews
            builder = builder.initialization_script(NON_WINDOWS_HOOK_JS);
        }

        let win = builder
            .build()
            .map_err(|e| EngineError::msg(format!("无法打开隐私识别窗口：{e}")))?;

        // Attach platform-specific native hooks and kick off navigation after hooks are live
        #[cfg(target_os = "windows")]
        if let Err(e) = windows_impl::attach_webview2_hooks(app.clone(), win.clone(), self.clone(), clean) {
            let _ = win.close();
            return Err(e);
        }

        // Release all session readers cleanly when window closes
        let mgr_close = self.clone();
        let app_close = app.clone();
        win.on_window_event(move |ev| {
            if let tauri::WindowEvent::Destroyed = ev {
                mgr_close.release_all_readers();
                *mgr_close.last_inspected.lock().unwrap() = None;
                mgr_close.emit_closed(&app_close);
            }
        });

        self.emit_update(app);
        Ok(())
    }

    pub fn close(&self, app: &AppHandle) {
        self.release_all_readers();
        *self.last_inspected.lock().unwrap() = None;
        if let Some(win) = app.get_webview_window(SNIFFER_LABEL) {
            let _ = win.close();
        }
        self.emit_closed(app);
    }

    pub fn toggle_mute(&self, app: &AppHandle) -> bool {
        let next = !self.muted.load(Ordering::Relaxed);
        self.muted.store(next, Ordering::Relaxed);
        #[cfg(target_os = "windows")]
        if let Some(win) = app.get_webview_window(SNIFFER_LABEL) {
            let _ = windows_impl::set_muted(&win, next);
        }
        self.emit_update(app);
        next
    }

    pub fn focus_window(&self, app: &AppHandle) -> bool {
        if let Some(win) = app.get_webview_window(SNIFFER_LABEL) {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            true
        } else {
            false
        }
    }

    pub fn go_back(&self, app: &AppHandle) {
        if let Some(win) = app.get_webview_window(SNIFFER_LABEL) {
            #[cfg(target_os = "windows")]
            {
                let _ = windows_impl::go_back(&win);
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = win.eval("history.back()");
            }
        }
    }

    pub fn reload(&self, app: &AppHandle) {
        if let Some(win) = app.get_webview_window(SNIFFER_LABEL) {
            #[cfg(target_os = "windows")]
            {
                let _ = windows_impl::reload(&win);
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = win.eval("location.reload()");
            }
        }
    }

    pub fn build_page_media(
        self: &Arc<Self>,
        app: &AppHandle,
        candidate_url: &str,
        proxy_url: Option<&str>,
    ) -> Result<PageMedia> {
        let (entry, page_str) = if let Some(entry) = self.catalog.get_entry(candidate_url) {
            let page_str = self.catalog.page_url();
            *self.last_inspected.lock().unwrap() =
                Some((candidate_url.to_string(), entry.clone(), page_str.clone()));
            (entry, page_str)
        } else if let Some((u, entry, page_str)) = self.last_inspected.lock().unwrap().clone()
            && u == candidate_url
        {
            (entry, page_str)
        } else {
            return Err(EngineError::msg("未找到选中的网页媒体源，请重新播放网页视频。"));
        };
        let page_url = Url::parse(&page_str)
            .map_err(|_| EngineError::msg("网页会话已结束，请重新打开网页识别。"))?;
        if app.get_webview_window(SNIFFER_LABEL).is_none() {
            return Err(EngineError::msg("网页识别窗口已关闭，请重新打开原网页并选择视频。"));
        }

        let provider: Arc<dyn InPrivateCookieProvider> = {
            #[cfg(target_os = "windows")]
            {
                Arc::new(windows_impl::WebView2CookieProvider::new(
                    app.clone(),
                    self.clone(),
                ))
            }
            #[cfg(not(target_os = "windows"))]
            {
                Arc::new(FallbackCookieProvider)
            }
        };

        let reader = Arc::new(InPrivateSessionReader::new_with_config(
            page_url,
            provider,
            proxy_url,
            entry.headers.clone(),
        ));
        {
            let mut list = self.active_readers.lock().unwrap();
            list.retain(|w| w.strong_count() > 0);
            list.push(Arc::downgrade(&reader));
        }
        let title = {
            let t = self.catalog.page_title();
            if t.is_empty() {
                "网页视频".to_string()
            } else {
                t
            }
        };
        Ok(reader.build_page_media(&entry, title))
    }
}

#[cfg(not(target_os = "windows"))]
const NON_WINDOWS_HOOK_JS: &str = r#"
(() => {
  const origFetch = window.fetch;
  window.fetch = async function(...args) {
    return origFetch.apply(this, args);
  };
})();
"#;

#[cfg(not(target_os = "windows"))]
struct FallbackCookieProvider;

#[cfg(not(target_os = "windows"))]
#[async_trait]
impl InPrivateCookieProvider for FallbackCookieProvider {
    async fn cookies_for(&self, _url: &Url) -> Vec<SessionCookie> {
        vec![]
    }
    async fn user_agent(&self) -> String {
        "Mozilla/5.0".to_string()
    }
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::*;
    use base64::Engine as _;
    use shizhen_hls::{HlsDocument, PageKind};
    use shizhen_sniffer::SnifferEntry;
    use tauri::WebviewWindow;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_STATE_DENY, ICoreWebView2_2, ICoreWebView2_8,
        ICoreWebView2HttpHeadersCollectionIterator, ICoreWebView2HttpRequestHeaders,
        ICoreWebView2HttpResponseHeaders, ICoreWebView2Settings4,
    };
    use webview2_com::{
        BasicAuthenticationRequestedEventHandler, DocumentTitleChangedEventHandler,
        DownloadStartingEventHandler, ExecuteScriptCompletedHandler, GetCookiesCompletedHandler,
        NavigationStartingEventHandler, NewWindowRequestedEventHandler,
        PermissionRequestedEventHandler, WebMessageReceivedEventHandler,
        WebResourceResponseReceivedEventHandler, WebResourceResponseViewGetContentCompletedHandler,
        take_pwstr,
    };
    use windows::Win32::System::Com::IStream;
    use windows_core::{HSTRING, Interface, PWSTR};

    pub struct WebView2CookieProvider {
        app: AppHandle,
        mgr: Arc<SnifferManager>,
    }

    impl WebView2CookieProvider {
        pub fn new(app: AppHandle, mgr: Arc<SnifferManager>) -> Self {
            Self { app, mgr }
        }
    }

    #[async_trait]
    impl InPrivateCookieProvider for WebView2CookieProvider {
        async fn cookies_for(&self, url: &Url) -> Vec<SessionCookie> {
            let Some(win) = self.app.get_webview_window(SNIFFER_LABEL) else {
                return vec![];
            };
            let target_url = url.to_string();
            let (tx, rx) = tokio::sync::oneshot::channel::<Vec<SessionCookie>>();
            let tx_slot = Arc::new(Mutex::new(Some(tx)));
            let tx_err = tx_slot.clone();
            let scheduled = win.with_webview(move |wv| {
                unsafe {
                    let Ok(core) = wv.controller().CoreWebView2() else {
                        if let Some(tx) = tx_slot.lock().unwrap().take() {
                            let _ = tx.send(vec![]);
                        }
                        return;
                    };
                    let Ok(core2) = core.cast::<ICoreWebView2_2>() else {
                        if let Some(tx) = tx_slot.lock().unwrap().take() {
                            let _ = tx.send(vec![]);
                        }
                        return;
                    };
                    let Ok(mgr) = core2.CookieManager() else {
                        if let Some(tx) = tx_slot.lock().unwrap().take() {
                            let _ = tx.send(vec![]);
                        }
                        return;
                    };
                    let uri_h = HSTRING::from(target_url);
                    let tx_cb = tx_slot.clone();
                    let handler = GetCookiesCompletedHandler::create(Box::new(move |hr, list| {
                        let mut out = Vec::new();
                        if hr.is_ok()
                            && let Some(list) = list
                        {
                            let mut count = 0u32;
                            if list.Count(&mut count).is_ok() {
                                for i in 0..count {
                                    if let Ok(c) = list.GetValueAtIndex(i) {
                                        let mut name = PWSTR::null();
                                        let mut val = PWSTR::null();
                                        let mut domain = PWSTR::null();
                                        let mut path = PWSTR::null();
                                        let mut secure = windows_core::BOOL(0);
                                        let mut expires = 0.0f64;
                                        let _ = c.Name(&mut name);
                                        let _ = c.Value(&mut val);
                                        let _ = c.Domain(&mut domain);
                                        let _ = c.Path(&mut path);
                                        let _ = c.IsSecure(&mut secure);
                                        let _ = c.Expires(&mut expires);
                                        out.push(SessionCookie {
                                            name: take_pwstr(name),
                                            value: take_pwstr(val),
                                            domain: take_pwstr(domain),
                                            path: take_pwstr(path),
                                            is_secure: secure.as_bool(),
                                            expires_unix: if expires.is_finite() && expires > 0.0 {
                                                expires as i64
                                            } else {
                                                0
                                            },
                                        });
                                    }
                                }
                            }
                        }
                        if let Some(tx) = tx_cb.lock().unwrap().take() {
                            let _ = tx.send(out);
                        }
                        Ok(())
                    }));
                    if mgr.GetCookies(&uri_h, &handler).is_err()
                        && let Some(tx) = tx_slot.lock().unwrap().take()
                    {
                        let _ = tx.send(vec![]);
                    }
                }
            });
            if scheduled.is_err() {
                if let Some(tx) = tx_err.lock().unwrap().take() {
                    let _ = tx.send(vec![]);
                }
                return vec![];
            }
            tokio::time::timeout(std::time::Duration::from_secs(5), rx)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default()
        }

        async fn user_agent(&self) -> String {
            let Some(win) = self.app.get_webview_window(SNIFFER_LABEL) else {
                return String::new();
            };
            let (tx, rx) = tokio::sync::oneshot::channel::<String>();
            let tx_slot = Arc::new(Mutex::new(Some(tx)));
            let _ = win.with_webview(move |wv| unsafe {
                let mut ua = String::new();
                if let Ok(core) = wv.controller().CoreWebView2()
                    && let Ok(settings) = core.Settings()
                    && let Ok(s2) = settings.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings2>()
                {
                    let mut raw = PWSTR::null();
                    if s2.UserAgent(&mut raw).is_ok() {
                        ua = take_pwstr(raw);
                    }
                }
                if let Some(tx) = tx_slot.lock().unwrap().take() {
                    let _ = tx.send(ua);
                }
            });
            tokio::time::timeout(std::time::Duration::from_secs(3), rx)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default()
        }

        async fn browser_fetch(
            &self,
            expected_page_url: &Url,
            address: &Url,
            limit: usize,
            offset: Option<u64>,
        ) -> BrowserFetchOutcome {
            let Some(win) = self.app.get_webview_window(SNIFFER_LABEL) else {
                return BrowserFetchOutcome::Err(EngineError::msg(
                    "网页会话已结束。请重新识别原网页并选择视频。",
                ));
            };
            // Only execute in-page `fetch()` when the privacy window is still on the same origin
            // as the task's captured page; if the user navigated elsewhere, fall back immediately
            // to SessionHttp instead of triggering cross-page CORS errors or 48s timeouts!
            let cur_page = self.mgr.catalog.page_url();
            let same_page_origin = Url::parse(&cur_page)
                .ok()
                .is_some_and(|cur| cur.origin() == expected_page_url.origin());
            if !same_page_origin {
                return BrowserFetchOutcome::Fallback;
            }
            let range = match offset {
                Some(start) => match start.checked_add(limit as u64 - 1) {
                    Some(end) => format!("{start}-{end}"),
                    None => return BrowserFetchOutcome::Err(EngineError::msg("播放清单的分段范围无效。")),
                },
                None => String::new(),
            };
            let id = uuid::Uuid::new_v4().simple().to_string();
            let (tx, rx) = tokio::sync::oneshot::channel::<BrowserFetchOutcome>();
            self.mgr
                .pending_fetches
                .lock()
                .unwrap()
                .insert(id.clone(), PendingBrowserFetch { limit, tx });

            let url_json = serde_json::to_string(address.as_str()).unwrap_or_else(|_| "\"\"".into());
            let range_json = serde_json::to_string(&range).unwrap_or_else(|_| "\"\"".into());
            let js = format!(
                r#"(() => {{
  const reply = value => window.chrome.webview.postMessage("{id}:" + value);
  const load = async () => {{
    const limit = {limit}, range = {range_json};
    const url = {url_json};
    const sameOrigin = new URL(url).origin === location.origin;
    const req = creds => fetch(url, {{
      mode: "cors", credentials: creds, redirect: "error", signal: AbortSignal.timeout(43500),
      headers: range ? {{ Range: "bytes=" + range }} : {{}}
    }});
    let response = await req(sameOrigin ? "include" : "omit");
    if (!sameOrigin && (response.status === 401 || response.status === 403)) {{
      response = await req("include");
    }}
    if (!response.ok) return reply("!" + response.status);
    if (range && (response.status !== 206 ||
        !(response.headers.get("content-range") || "").toLowerCase().startsWith("bytes " + range + "/"))) {{
      if (response.body) response.body.cancel();
      return reply("!range");
    }}
    if (+(response.headers.get("content-length") || 0) > limit) return reply("!size");
    if (/^(text\/html|application\/json|image\/)/i.test(response.headers.get("content-type") || "")) return reply("!type");
    const stream = response.body.getReader(), parts = [];
    let size = 0;
    for (;;) {{
      const part = await stream.read();
      if (part.done) break;
      size += part.value.length;
      if (size > limit) {{ stream.cancel(); return reply("!size"); }}
      parts.push(part.value);
    }}
    if (range && size !== limit) return reply("!range");
    const reader = new FileReader();
    reader.onload = () => reply(reader.result.slice(reader.result.indexOf(",") + 1));
    reader.onerror = () => reply("!network");
    reader.readAsDataURL(new Blob(parts));
  }};
  load().catch(() => reply("!network"));
  return true;
}})()"#
            );

            let mgr_exec = self.mgr.clone();
            let id_exec = id.clone();
            let scheduled = win.with_webview(move |wv| unsafe {
                let Ok(core) = wv.controller().CoreWebView2() else {
                    if let Some(req) = mgr_exec.pending_fetches.lock().unwrap().remove(&id_exec) {
                        let _ = req.tx.send(BrowserFetchOutcome::Fallback);
                    }
                    return;
                };
                let script_h = HSTRING::from(js);
                let mgr_cb = mgr_exec.clone();
                let id_cb = id_exec.clone();
                let handler = ExecuteScriptCompletedHandler::create(Box::new(move |hr, result| {
                    if hr.is_err() || result != "true" {
                        if let Some(req) = mgr_cb.pending_fetches.lock().unwrap().remove(&id_cb) {
                            let _ = req.tx.send(BrowserFetchOutcome::Fallback);
                        }
                    }
                    Ok(())
                }));
                if core.ExecuteScript(&script_h, &handler).is_err() {
                    if let Some(req) = mgr_exec.pending_fetches.lock().unwrap().remove(&id_exec) {
                        let _ = req.tx.send(BrowserFetchOutcome::Fallback);
                    }
                }
            });

            if scheduled.is_err() {
                self.mgr.pending_fetches.lock().unwrap().remove(&id);
                return BrowserFetchOutcome::Fallback;
            }

            let outcome = match tokio::time::timeout(std::time::Duration::from_secs(48), rx).await {
                Ok(Ok(res)) => res,
                Ok(Err(_)) => BrowserFetchOutcome::Fallback,
                Err(_) => BrowserFetchOutcome::Fallback,
            };
            self.mgr.pending_fetches.lock().unwrap().remove(&id);
            outcome
        }
    }

    pub fn set_muted(win: &WebviewWindow, muted: bool) -> Result<()> {
        let _ = win.with_webview(move |wv| unsafe {
            if let Ok(core) = wv.controller().CoreWebView2()
                && let Ok(core8) = core.cast::<ICoreWebView2_8>()
            {
                let _ = core8.SetIsMuted(muted);
            }
        });
        Ok(())
    }

    pub fn go_back(win: &WebviewWindow) -> Result<()> {
        let _ = win.with_webview(move |wv| unsafe {
            if let Ok(core) = wv.controller().CoreWebView2() {
                let mut can = windows_core::BOOL(0);
                if core.CanGoBack(&mut can).is_ok() && can.as_bool() {
                    let _ = core.GoBack();
                }
            }
        });
        Ok(())
    }

    pub fn reload(win: &WebviewWindow) -> Result<()> {
        let _ = win.with_webview(move |wv| unsafe {
            if let Ok(core) = wv.controller().CoreWebView2() {
                let _ = core.Reload();
            }
        });
        Ok(())
    }

    pub fn attach_webview2_hooks(
        app: AppHandle,
        win: WebviewWindow,
        mgr: Arc<SnifferManager>,
        initial_url: String,
    ) -> Result<()> {
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<Result<()>>(1);
        win.with_webview(move |wv| unsafe {
            let Ok(core) = wv.controller().CoreWebView2() else {
                let _ = done_tx.send(Err(EngineError::msg("WebView2 核心未能初始化。")));
                return;
            };

            // 1. Default muted & hardened InPrivate settings
            if let Ok(core8) = core.cast::<ICoreWebView2_8>() {
                let _ = core8.SetIsMuted(true);
            }
            if let Ok(settings) = core.Settings() {
                let _ = settings.SetAreHostObjectsAllowed(false);
                let _ = settings.SetIsWebMessageEnabled(true);
                let _ = settings.SetAreDevToolsEnabled(false);
                let _ = settings.SetAreDefaultScriptDialogsEnabled(false);
                let _ = settings.SetAreDefaultContextMenusEnabled(false);
                let _ = settings.SetIsStatusBarEnabled(true);
                if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
                    let _ = s4.SetIsPasswordAutosaveEnabled(false);
                    let _ = s4.SetIsGeneralAutofillEnabled(false);
                }
            }

            // 2. Intercept popups: open user-initiated target="_blank" links in the same privacy window,
            //    while silently blocking unsolicited popup ads.
            let mut token = 0i64;
            let _ = core.add_NewWindowRequested(
                &NewWindowRequestedEventHandler::create(Box::new(|sender, args| {
                    if let Some(a) = args {
                        let _ = a.SetHandled(true);
                        let mut user_init = windows_core::BOOL(0);
                        let _ = a.IsUserInitiated(&mut user_init);
                        if user_init.as_bool() {
                            let mut uri_raw = PWSTR::null();
                            if a.Uri(&mut uri_raw).is_ok() {
                                let uri = take_pwstr(uri_raw);
                                if let Some(clean) = check_http_url(&uri)
                                    && let Some(core_sender) = sender
                                {
                                    let target_h = HSTRING::from(clean);
                                    let _ = core_sender.Navigate(&target_h);
                                }
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );
            let _ = core.add_PermissionRequested(
                &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                    if let Some(a) = args {
                        let _ = a.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
                    }
                    Ok(())
                })),
                &mut token,
            );
            if let Ok(core4) = core.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_4>() {
                let _ = core4.add_DownloadStarting(
                    &DownloadStartingEventHandler::create(Box::new(|_, args| {
                        if let Some(a) = args {
                            let _ = a.SetCancel(true);
                            let _ = a.SetHandled(true);
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }
            if let Ok(core10) = core.cast::<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_10>() {
                let _ = core10.add_BasicAuthenticationRequested(
                    &BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
                        if let Some(a) = args {
                            let _ = a.SetCancel(true);
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // 3. Navigation starting: enforce HTTP/HTTPS & reset per-page candidate catalog
            let mgr_nav = mgr.clone();
            let app_nav = app.clone();
            let _ = core.add_NavigationStarting(
                &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                    if let Some(a) = args {
                        let mut uri_raw = PWSTR::null();
                        if a.Uri(&mut uri_raw).is_ok() {
                            let uri = take_pwstr(uri_raw);
                            if uri.eq_ignore_ascii_case("about:blank") {
                                return Ok(());
                            }
                            if let Some(clean) = check_http_url(&uri) {
                                if mgr_nav.catalog.on_navigation_starting(&clean) {
                                    mgr_nav.abort_pending_fetches_to_fallback();
                                }
                                mgr_nav.emit_update(&app_nav);
                            } else {
                                let _ = a.SetCancel(true);
                            }
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );

            // 4. DocumentTitleChanged: keep page title synced
            let mgr_title = mgr.clone();
            let app_title = app.clone();
            let _ = core.add_DocumentTitleChanged(
                &DocumentTitleChangedEventHandler::create(Box::new(move |sender, _| {
                    if let Some(s) = sender {
                        let mut raw = PWSTR::null();
                        if s.DocumentTitle(&mut raw).is_ok() {
                            mgr_title.catalog.set_title(&take_pwstr(raw));
                            mgr_title.emit_update(&app_title);
                        }
                    }
                    Ok(())
                })),
                &mut token,
            );

            // 4b. WebMessageReceived: bounded byte channel ONLY for pending in-browser media fetches.
            //     Accepts no URLs, file names, actions, or commands from web content.
            let mgr_msg = mgr.clone();
            let _ = core.add_WebMessageReceived(
                &WebMessageReceivedEventHandler::create(Box::new(move |sender, args| {
                    let Some(a) = args else { return Ok(()); };
                    if mgr_msg.pending_fetches.lock().unwrap().is_empty() {
                        return Ok(());
                    }
                    // Verify message comes from the top-level document origin (reject untrusted subframes)
                    let mut src_raw = PWSTR::null();
                    if a.Source(&mut src_raw).is_err() {
                        return Ok(());
                    }
                    let src_str = take_pwstr(src_raw);
                    let Ok(from_uri) = Url::parse(&src_str) else {
                        return Ok(());
                    };
                    let top_url_str = sender
                        .and_then(|s| {
                            let mut cur = PWSTR::null();
                            s.Source(&mut cur).ok().map(|_| take_pwstr(cur))
                        })
                        .unwrap_or_else(|| mgr_msg.catalog.page_url());
                    let Ok(cur_uri) = Url::parse(&top_url_str) else {
                        return Ok(());
                    };
                    if from_uri.origin() != cur_uri.origin() {
                        return Ok(());
                    }

                    let mut msg_raw = PWSTR::null();
                    if a.TryGetWebMessageAsString(&mut msg_raw).is_err() {
                        return Ok(());
                    }
                    let raw = take_pwstr(msg_raw);
                    if raw.len() < 34 || raw.as_bytes()[32] != b':' {
                        return Ok(());
                    }
                    let id = &raw[..32];
                    let Some(req) = mgr_msg.pending_fetches.lock().unwrap().remove(id) else {
                        return Ok(());
                    };
                    let payload = &raw[33..];
                    let outcome = if payload == "!size" || payload.len() > 4 * ((req.limit + 2) / 3) {
                        BrowserFetchOutcome::Err(EngineError::msg("网页视频分段过大。请尝试较低画质。"))
                    } else if let Some(code) = payload.strip_prefix('!') {
                        match code {
                            "network" | "401" | "403" => BrowserFetchOutcome::Fallback,
                            "404" | "410" => BrowserFetchOutcome::Err(EngineError::msg(
                                "播放地址已过期。请重新打开网页并选择视频。",
                            )),
                            "429" => BrowserFetchOutcome::Err(EngineError::msg(
                                "站点请求过于频繁，请稍后重试。",
                            )),
                            "range" | "416" => BrowserFetchOutcome::Err(EngineError::msg(
                                "网页未返回所需字节范围，无法确认分段位置。请选择其他来源。",
                            )),
                            "type" => BrowserFetchOutcome::Err(EngineError::msg(
                                "网页返回了文本或图片，无法保存为视频。",
                            )),
                            _ => BrowserFetchOutcome::Fallback,
                        }
                    } else {
                        match base64::engine::general_purpose::STANDARD.decode(payload.as_bytes()) {
                            Ok(bytes) if !bytes.is_empty() && bytes.len() <= req.limit => {
                                mgr_msg.browser_fetch_hits.fetch_add(1, Ordering::Relaxed);
                                BrowserFetchOutcome::Ok(bytes)
                            }
                            _ => BrowserFetchOutcome::Err(EngineError::msg(
                                "网页没有返回有效的视频分段。",
                            )),
                        }
                    };
                    let _ = req.tx.send(outcome);
                    Ok(())
                })),
                &mut token,
            );

            // 5. WebResourceResponseReceived: capture HLS / DASH / MP4 media candidates & manifests
            if let Ok(core2) = core.cast::<ICoreWebView2_2>() {
                let mgr_res = mgr.clone();
                let app_res = app.clone();
                let _ = core2.add_WebResourceResponseReceived(
                    &WebResourceResponseReceivedEventHandler::create(Box::new(move |_, args| {
                        let Some(a) = args else { return Ok(()); };
                        let Ok(req) = a.Request() else { return Ok(()); };
                        let Ok(resp) = a.Response() else { return Ok(()); };

                        let mut status = 0i32;
                        if resp.StatusCode(&mut status).is_err() || (status != 200 && status != 206) {
                            return Ok(());
                        }
                        let mut method_raw = PWSTR::null();
                        if req.Method(&mut method_raw).is_err() || take_pwstr(method_raw) != "GET" {
                            return Ok(());
                        }
                        let mut uri_raw = PWSTR::null();
                        if req.Uri(&mut uri_raw).is_err() {
                            return Ok(());
                        }
                        let uri_str = take_pwstr(uri_raw);
                        let Ok(address) = Url::parse(&uri_str) else {
                            return Ok(());
                        };

                        let resp_headers = resp.Headers().ok();
                        let content_type = resp_headers
                            .as_ref()
                            .map(|h| get_resp_header(h, "Content-Type"))
                            .unwrap_or_default();
                        let Some((generation, kind)) = mgr_res.catalog.try_claim_resource(&address, &content_type) else {
                            return Ok(());
                        };

                        let mut size = resp_headers
                            .as_ref()
                            .and_then(|h| get_resp_header(h, "Content-Length").parse::<u64>().ok())
                            .unwrap_or(0);
                        if let Some(ref h) = resp_headers {
                            let range = get_resp_header(h, "Content-Range");
                            if let Some(total) = range.rsplit('/').next().and_then(|s| s.parse::<u64>().ok()) {
                                size = total;
                            }
                        }

                        let mut captured_headers = HashMap::new();
                        if let Ok(rh) = req.Headers() {
                            for name in ["Referer", "Origin", "User-Agent"] {
                                let v = get_req_header(&rh, name);
                                if !v.trim().is_empty() && !v.chars().any(char::is_control) {
                                    captured_headers.insert(name.to_string(), v);
                                }
                            }
                        }
                        if !captured_headers.contains_key("Referer")
                            && let Some(ref_url) = check_http_url(&mgr_res.catalog.page_url())
                        {
                            captured_headers.insert("Referer".to_string(), ref_url);
                        }

                        if kind == PageKind::Hls && size <= 2 * 1024 * 1024 {
                            let mgr_c = mgr_res.clone();
                            let app_c = app_res.clone();
                            let addr_c = address.clone();
                            let hdrs_c = captured_headers.clone();
                            let handler = WebResourceResponseViewGetContentCompletedHandler::create(
                                Box::new(move |hr, stream| {
                                    let manifest = if hr.is_ok()
                                        && let Some(st) = stream
                                    {
                                        read_istream_bounded(&st, 2 * 1024 * 1024)
                                            .and_then(|bytes| String::from_utf8(bytes).ok())
                                            .and_then(|txt| HlsDocument::parse(&addr_c, &txt).ok())
                                    } else {
                                        None
                                    };
                                    let entry = SnifferEntry {
                                        url: addr_c.clone(),
                                        kind: PageKind::Hls,
                                        manifest,
                                        bytes: size,
                                        headers: hdrs_c.clone(),
                                    };
                                    if mgr_c.catalog.record_entry(generation, entry) {
                                        mgr_c.emit_update(&app_c);
                                    }
                                    Ok(())
                                }),
                            );
                            if resp.GetContent(&handler).is_ok() {
                                return Ok(());
                            }
                        }

                        let entry = SnifferEntry {
                            url: address,
                            kind,
                            manifest: None,
                            bytes: size,
                            headers: captured_headers,
                        };
                        if mgr_res.catalog.record_entry(generation, entry) {
                            mgr_res.emit_update(&app_res);
                        }
                        Ok(())
                    })),
                    &mut token,
                );
            }

            // 6. Navigate only AFTER all hooks & mute are active
            let nav_h = HSTRING::from(initial_url);
            let nav_res = core
                .Navigate(&nav_h)
                .map_err(|e| EngineError::msg(format!("无法打开网页地址：{e}")));
            let _ = done_tx.send(nav_res);
        })
        .map_err(|e| EngineError::msg(format!("WebView2 嗅探初始化失败：{e}")))?;

        match done_rx.recv_timeout(std::time::Duration::from_secs(8)) {
            Ok(res) => res,
            Err(_) => Err(EngineError::msg("网页识别组件响应超时，请关闭窗口后重试。")),
        }
    }

    unsafe fn get_resp_header(headers: &ICoreWebView2HttpResponseHeaders, name: &str) -> String {
        unsafe {
            let h_name = HSTRING::from(name);
            let mut contains = windows_core::BOOL(0);
            if headers.Contains(&h_name, &mut contains).is_ok() && contains.as_bool() {
                let mut val = PWSTR::null();
                if headers.GetHeader(&h_name, &mut val).is_ok() {
                    return take_pwstr(val);
                }
            }
            String::new()
        }
    }

    unsafe fn get_req_header(headers: &ICoreWebView2HttpRequestHeaders, name: &str) -> String {
        unsafe {
            let h_name = HSTRING::from(name);
            let mut contains = windows_core::BOOL(0);
            if headers.Contains(&h_name, &mut contains).is_ok() && contains.as_bool() {
                let mut val = PWSTR::null();
                if headers.GetHeader(&h_name, &mut val).is_ok() {
                    return take_pwstr(val);
                }
            }
            let _unused: Option<ICoreWebView2HttpHeadersCollectionIterator> = None;
            String::new()
        }
    }

    unsafe fn read_istream_bounded(stream: &IStream, limit: usize) -> Option<Vec<u8>> {
        unsafe {
            let mut out = Vec::new();
            let mut buf = [0u8; 16384];
            loop {
                let mut read = 0u32;
                let hr = stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read));
                if hr.is_err() {
                    return None;
                }
                if read == 0 {
                    break;
                }
                if out.len() + (read as usize) > limit {
                    return None;
                }
                out.extend_from_slice(&buf[..read as usize]);
            }
            Some(out)
        }
    }
}
