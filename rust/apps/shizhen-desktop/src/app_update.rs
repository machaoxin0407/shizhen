//! Signed portable downloads and a queue-aware handoff to the local update helper.
#[path = "upgrade.rs"]
mod upgrade;
use crate::state::AppState;
use reqwest::Client;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_opener::OpenerExt;
use tokio_util::sync::CancellationToken;

const REPO: &str = "https://github.com/machaoxin0407/shizhen";
const LATEST: &str =
    "https://github.com/machaoxin0407/shizhen/releases/latest/download/update.json";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const NETWORK: &str = "无法连接 GitHub，请检查网络或代理，也可以打开发布页手动下载。";
const INVALID: &str = "GitHub 发布信息不完整，请稍后重试或查看发布页。";
const CANCELLED: &str = "已取消下载，当前版本未更改。";

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProjectPage {
    Star,
    Releases,
    Issues,
}

#[tauri::command]
pub fn open_project(app: AppHandle, page: ProjectPage) -> Result<(), String> {
    let suffix = match page {
        ProjectPage::Star => "",
        ProjectPage::Releases => "/releases",
        ProjectPage::Issues => "/issues",
    };
    app.opener()
        .open_url(format!("{REPO}{suffix}"), None::<&str>)
        .map_err(|_| format!("无法打开浏览器，请访问 {REPO}{suffix}"))
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    signature: Option<String>,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    signature: Option<String>,
    version: String,
    available: bool,
    notes: String,
    size: u64,
    digest: Option<String>,
}

fn describe(release: Release, current: &str) -> Result<Update, String> {
    let tag = &release.tag_name;
    let version = Version::parse(tag.strip_prefix('v').ok_or(INVALID)?).map_err(|_| INVALID)?;
    if release.draft || release.prerelease || !version.pre.is_empty() || !version.build.is_empty() {
        return Err(INVALID.into());
    }
    let available = version > Version::parse(current).map_err(|_| INVALID)?;
    let name = format!("shizhen-{tag}-windows-x64.zip");
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == name && (1..=64 * 1024 * 1024).contains(&a.size));
    let digest = asset
        .and_then(|a| a.digest.as_deref())
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    Ok(Update {
        signature: release.signature,
        version: version.to_string(),
        available,
        notes: release
            .body
            .unwrap_or_default()
            .trim()
            .chars()
            .take(4000)
            .collect(),
        size: asset.map_or(0, |a| a.size),
        digest,
    })
}

fn client(proxy: &str) -> Result<Client, String> {
    let mut builder = Client::builder()
        .https_only(true)
        .user_agent(concat!("Shizhen/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let allowed = matches!(
                attempt.url().host_str(),
                Some(
                    "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                        | "github.com"
                )
            );
            if allowed && attempt.url().scheme() == "https" && attempt.previous().len() < 5 {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }));
    if !proxy.trim().is_empty() {
        builder = builder.proxy(reqwest::Proxy::all(proxy).map_err(|_| "代理设置无效。")?);
    }
    builder.build().map_err(|_| NETWORK.into())
}

async fn latest(client: &Client) -> Result<Update, String> {
    let mut response = client
        .get(LATEST)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|_| NETWORK)?;
    match response.status().as_u16() {
        200 => (),
        403 | 429 => return Err("GitHub 暂时限制了请求，请稍后重试或查看发布页。".into()),
        _ => return Err(NETWORK.into()),
    }
    let mut json = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| NETWORK)? {
        if json.len() + chunk.len() > 1024 * 1024 {
            return Err(INVALID.into());
        }
        json.extend_from_slice(&chunk);
    }
    describe(serde_json::from_slice(&json).map_err(|_| INVALID)?, CURRENT)
}

#[tauri::command]
pub async fn check_app_update(state: State<'_, Arc<AppState>>) -> Result<Update, String> {
    let http = client(&state.prefs.lock().unwrap().proxy_url)?;
    let info = latest(&http).await?;
    if info.available {
        upgrade::authenticate(&info)?;
    }
    Ok(info)
}

// Only expose a complete, verified directory. No links, absolute paths, ADS,
// parent references or overwrites, even if the release ZIP is malformed.
fn unpack(
    data: Vec<u8>,
    base: &Path,
    slug: &str,
    cancel: &CancellationToken,
) -> io::Result<PathBuf> {
    let invalid = || io::Error::other("invalid portable ZIP");
    let dest = base.join(slug);
    if dest.try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let tmp = tempfile::Builder::new()
        .prefix(".shizhen-update-")
        .tempdir_in(base)?;
    let mut zip = zip::ZipArchive::new(io::Cursor::new(data))?;
    if zip.len() > 2048 {
        return Err(invalid());
    }
    let mut budget = 256 * 1024 * 1024u64;
    let prefix = format!("{slug}/");
    for index in 0..zip.len() {
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut f = zip.by_index(index)?;
        let rel = f.name().strip_prefix(&prefix).ok_or_else(invalid)?;
        if !f.is_file()
            || f.is_symlink()
            || rel.contains([':', '\\'])
            || rel
                .split('/')
                .any(|p| p.is_empty() || p.ends_with(['.', ' ']))
        {
            return Err(invalid());
        }
        let path = tmp.path().join(rel);
        fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
        let mut out = fs::File::create_new(path)?;
        let size = f.size();
        budget = budget.checked_sub(size).ok_or_else(invalid)?;
        if io::copy(&mut io::Read::take(&mut f, size + 1), &mut out)? != size {
            return Err(invalid());
        }
    }
    for file in [
        "拾帧.exe",
        "shizhen-cli.exe",
        "WebView2Loader.dll",
        "ENGINE-SETUP.txt",
        "SHA256SUMS.txt",
    ] {
        if !tmp.path().join(file).is_file() {
            return Err(invalid());
        }
    }
    if cancel.is_cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    fs::rename(tmp.path(), &dest)?;
    let _ = tmp.keep();
    Ok(dest)
}

fn verify(data: &[u8], update: &Update) -> Result<(), String> {
    if data.len() as u64 != update.size
        || update.digest.as_ref() != Some(&hex::encode(Sha256::digest(data)))
    {
        return Err("便携包大小或 SHA-256 不匹配，已丢弃下载。".into());
    }
    Ok(())
}

async fn download(
    http: &Client,
    version: &str,
    digest: &str,
    progress: impl Fn(u8),
) -> Result<(Vec<u8>, Update), String> {
    // Re-read the release. IPC cannot choose a URL or supply the trusted hash.
    let update = latest(http).await?;
    if !update.available || update.version != version || update.digest.as_deref() != Some(digest) {
        return Err("发布版本或文件已变化，请重新检查更新。".into());
    }
    upgrade::authenticate(&update)?;
    let (bytes, _) = fetch_package(http, &update, progress).await?;
    Ok((bytes, update))
}

async fn fetch_package(
    http: &Client,
    update: &Update,
    progress: impl Fn(u8),
) -> Result<(Vec<u8>, String), String> {
    let version = &update.version;
    let slug = format!("shizhen-v{version}-windows-x64");
    let mut resp = http
        .get(format!("{REPO}/releases/download/v{version}/{slug}.zip"))
        .send()
        .await
        .map_err(|_| NETWORK)?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(NETWORK.into());
    }
    let mut bytes = Vec::with_capacity(update.size as usize);
    let mut last = 0;
    while let Some(chunk) = resp.chunk().await.map_err(|_| NETWORK)? {
        if (bytes.len() + chunk.len()) as u64 > update.size {
            return Err(INVALID.into());
        }
        bytes.extend_from_slice(&chunk);
        let pct = (bytes.len() as u64 * 100 / update.size) as u8;
        if pct > last {
            progress(pct);
            last = pct;
        }
    }
    verify(&bytes, update)?;
    Ok((bytes, slug))
}

static ACTIVE: Mutex<Option<CancellationToken>> = Mutex::new(None);
#[tauri::command]
pub fn cancel_app_update() {
    if let Some(token) = ACTIVE.lock().unwrap().as_ref() {
        token.cancel()
    }
}

pub(crate) fn pending() -> bool {
    ACTIVE.lock().unwrap().is_some()
}

pub fn run_helper() -> i32 {
    upgrade::run()
}

#[tauri::command]
pub fn app_ready() -> Option<String> {
    upgrade::acknowledge()
}

fn busy(phase: shizhen_model::Phase) -> bool {
    use shizhen_model::Phase::*;
    matches!(phase, Queued | Downloading | Processing | Pausing)
}

fn idle(state: &AppState) -> bool {
    let running = state.running_count.lock().unwrap();
    *running == 0 && !state.jobs.lock().unwrap().iter().any(|j| busy(j.phase))
}

#[tauri::command]
pub async fn prepare_app_update(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    version: String,
    digest: String,
) -> Result<(), String> {
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return Err("仅支持 Windows x64 便携版。".into());
    }
    let http = client(&state.prefs.lock().unwrap().proxy_url)?;
    let cancel = CancellationToken::new();
    {
        let mut active = ACTIVE.lock().unwrap();
        if active.is_some() {
            return Err("已有升级正在进行。".into());
        }
        *active = Some(cancel.clone());
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            *ACTIVE.lock().unwrap() = None;
        }
    }
    let _reset = Reset;
    let (data, update) = tokio::select! {
        _ = cancel.cancelled() => return Err(CANCELLED.into()),
        result = download(&http, &version, &digest, |pct| {
            let _ = app.emit("app:update-progress", pct);
        }) => result?,
    };
    let token = cancel.clone();
    let ready = tokio::task::spawn_blocking(move || upgrade::stage(update, data, token))
        .await
        .map_err(|_| "无法准备升级。")??;
    let mut waiting = false;
    loop {
        if cancel.is_cancelled() || state.quitting.load(std::sync::atomic::Ordering::SeqCst) {
            ready.abort();
            return Err(CANCELLED.into());
        }
        // Do not hold the write lock during a download. Recheck while we have
        // exclusive access, closing races with enqueue/resume and engine setup.
        if idle(&state)
            && let Ok(mut gate) = state.upgrade.try_write()
            && idle(&state)
        {
            if state.save_checked().is_err() {
                ready.abort();
                return Err("未能保存设置与下载记录，已停止升级。".into());
            }
            if cancel.is_cancelled() {
                ready.abort();
                return Err(CANCELLED.into());
            }
            ready.commit().map_err(|_| "升级助手未就绪，请重试。")?;
            *gate = true;
            break;
        }
        if !waiting {
            let _ = app.emit("app:update-waiting", ());
            waiting = true;
        }
        tokio::select! {
            _=cancel.cancelled()=>(),
            _=tokio::time::sleep(Duration::from_millis(400))=>(),
        }
    }
    state
        .quitting
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = app.emit("app:update-restarting", ());
    state.sniffer.close(&app);
    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.into(),
            signature: None,
            draft: false,
            prerelease: false,
            body: None,
            assets: vec![Asset {
                name: format!("shizhen-{tag}-windows-x64.zip"),
                size: 3,
                digest: Some(format!("sha256:{}", hex::encode(Sha256::digest(b"zip")))),
            }],
        }
    }
    #[test]
    fn update_waits_for_entire_queue() {
        use shizhen_model::Phase::*;
        assert!(
            [Queued, Downloading, Processing, Pausing]
                .into_iter()
                .all(busy)
        );
        assert!([Paused, Failed, Completed].into_iter().all(|p| !busy(p)));
    }
    #[test]
    fn compares_stable_versions_only() {
        assert!(describe(release("v2.10.0"), "2.9.9").unwrap().available);
        for tag in ["v2.0.0", "v2.1.0"] {
            assert!(!describe(release(tag), "2.1.0").unwrap().available);
        }
        for tag in [
            "v2",
            "v2.1.0-rc.1",
            "v2.1.0+build",
            "v2.1.0/other",
            "v../../",
        ] {
            assert!(describe(release(tag), CURRENT).is_err());
        }
        let mut r = release("v3.0.0");
        r.draft = true;
        assert!(describe(r, CURRENT).is_err());
        let mut r = release("v3.0.0");
        r.prerelease = true;
        assert!(describe(r, CURRENT).is_err());
    }
    #[test]
    fn requires_exact_package_and_digest() {
        let r = describe(release("v3.0.0"), CURRENT).unwrap();
        assert!(verify(b"zip", &r).is_ok());
        assert!(verify(b"bad", &r).is_err());
        assert!(verify(b"zi", &r).is_err());
        let mut source = release("v3.0.0");
        source.assets[0].name = "shizhen-v3.0.0-source.zip".into();
        assert!(describe(source, CURRENT).unwrap().digest.is_none());
        let mut bad = release("v3.0.0");
        bad.assets[0].digest = None;
        assert!(describe(bad, CURRENT).unwrap().digest.is_none());
    }
    fn archive(extra: &str) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        for part in [
            "拾帧.exe",
            "shizhen-cli.exe",
            "WebView2Loader.dll",
            "ENGINE-SETUP.txt",
            "SHA256SUMS.txt",
            extra,
        ] {
            z.start_file(
                format!("slug/{part}"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            z.write_all(b"demo").unwrap();
        }
        z.finish().unwrap().into_inner()
    }
    #[test]
    fn staging_is_all_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let token = CancellationToken::new();
        for part in ["../oops", "/foo", r"..\file", "a:b", "a/../b", "./oops"] {
            assert!(unpack(archive(part), p, "slug", &token).is_err());
            assert_eq!(fs::read_dir(p).unwrap().count(), 0);
        }
        let stop = CancellationToken::new();
        stop.cancel();
        assert!(unpack(archive("license"), p, "slug", &stop).is_err());
        let dest = unpack(archive("licenses/notice"), p, "slug", &token).unwrap();
        assert_eq!(fs::read(dest.join("licenses/notice")).unwrap(), b"demo");
        assert!(unpack(archive("other"), p, "slug", &token).is_err());
        assert!(!dest.join("other").exists());
    }
    #[tokio::test]
    #[ignore = "requires a local release manifest and ZIP"]
    async fn packaged_upgrade() {
        let folder = PathBuf::from(std::env::var_os("SHIZHEN_RELEASE_TEST").unwrap());
        let release =
            serde_json::from_slice(&fs::read(folder.join("update.json")).unwrap()).unwrap();
        let update = describe(release, "2.0.0").unwrap();
        assert!(update.available);
        assert_eq!(update.version, CURRENT);
        let slug = format!("shizhen-v{CURRENT}-windows-x64");
        let bytes = fs::read(folder.join(format!("{slug}.zip"))).unwrap();
        upgrade::authenticate(&update).unwrap();
        let mut update = update;
        update.version.push('0');
        assert!(upgrade::authenticate(&update).is_err());
        update.version.pop();
        verify(&bytes, &update).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dest = unpack(bytes, dir.path(), &slug, &CancellationToken::new()).unwrap();
        assert!(dest.join("licenses/components.json").is_file());
    }
    #[tokio::test]
    #[ignore = "requires public GitHub connectivity"]
    async fn live_release() {
        let c = client("").unwrap();
        let info = latest(&c).await.unwrap();
        println!("GitHub v{} ({} bytes)", info.version, info.size);
        assert!(info.digest.is_some());
        upgrade::authenticate(&info).unwrap();
        let (data, slug) = fetch_package(&c, &info, |_| {}).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        unpack(data, dir.path(), &slug, &CancellationToken::new()).unwrap();
    }
}
