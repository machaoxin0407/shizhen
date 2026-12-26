use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest, Sha256};
use shizhen_direct::throttle::build_http_client;
use shizhen_model::{EngineError, Result};

use crate::process::run_process;

const GITHUB_RELEASES_BASE: &str = "https://github.com/yt-dlp/yt-dlp/releases";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub asset_name: String,
    pub download_url: String,
    pub checksums_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineUpdateResult {
    pub updated: bool,
    pub previous_version: String,
    pub new_version: String,
    pub sha256: String,
}

fn target_asset_name(engine_dir: &Path) -> &'static str {
    #[cfg(windows)]
    {
        if engine_dir.join("_internal").is_dir() {
            "yt-dlp_win.zip"
        } else {
            "yt-dlp.exe"
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = engine_dir;
        "yt-dlp_macos"
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = engine_dir;
        "yt-dlp_linux"
    }
}

fn yt_dlp_bin_path(engine_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        engine_dir.join("yt-dlp.exe")
    }
    #[cfg(not(windows))]
    {
        engine_dir.join("yt-dlp")
    }
}

/// Check latest `yt-dlp` release using HTTP redirect on `/releases/latest` (zero GitHub API rate-limit issues!).
pub async fn check_yt_dlp_update(
    engine_dir: &Path,
    current_version: &str,
    proxy_url: Option<&str>,
) -> Result<EngineUpdateInfo> {
    check_yt_dlp_update_from(GITHUB_RELEASES_BASE, engine_dir, current_version, proxy_url).await
}

pub async fn check_yt_dlp_update_from(
    releases_base: &str,
    engine_dir: &Path,
    current_version: &str,
    proxy_url: Option<&str>,
) -> Result<EngineUpdateInfo> {
    let base = releases_base.trim_end_matches('/');
    let latest_url = format!("{base}/latest");
    let http = build_http_client(
        proxy_url,
        Duration::from_secs(12),
        Some(Duration::from_secs(20)),
        reqwest::redirect::Policy::none(),
        Some("Shizhen/2.0"),
    );
    let resp = http
        .get(&latest_url)
        .send()
        .await
        .map_err(|_| EngineError::msg("无法连接更新源，请检查网络或代理设置。"))?;

    let tag = if let Some(loc) = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
    {
        loc.trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string()
    } else if resp.status().is_success() {
        resp.text()
            .await
            .unwrap_or_default()
            .trim()
            .to_string()
    } else {
        return Err(EngineError::msg("检查更新失败，服务器未返回有效版本号。"));
    };

    if tag.is_empty() || tag.len() > 32 || tag.chars().any(|c| !c.is_ascii_alphanumeric() && c != '.' && c != '-' && c != '_') {
        return Err(EngineError::msg("检测到无效的版本标签，已中止更新。"));
    }

    let asset = target_asset_name(engine_dir).to_string();
    let download_url = format!("{base}/download/{tag}/{asset}");
    let checksums_url = format!("{base}/download/{tag}/SHA2-256SUMS");
    let cur = current_version.trim().to_string();
    let update_available = cur.is_empty() || cur != tag;

    Ok(EngineUpdateInfo {
        current_version: cur,
        latest_version: tag,
        update_available,
        asset_name: asset,
        download_url,
        checksums_url,
    })
}

/// Download `yt-dlp` release + verify exact SHA-256 against `SHA2-256SUMS` + atomic backup/swap + smoke test + auto-rollback!
pub async fn update_yt_dlp(
    engine_dir: &Path,
    current_version: &str,
    proxy_url: Option<&str>,
) -> Result<EngineUpdateResult> {
    let info = check_yt_dlp_update(engine_dir, current_version, proxy_url).await?;
    apply_yt_dlp_update(engine_dir, &info, proxy_url).await
}

pub async fn apply_yt_dlp_update(
    engine_dir: &Path,
    info: &EngineUpdateInfo,
    proxy_url: Option<&str>,
) -> Result<EngineUpdateResult> {
    if !info.update_available {
        return Ok(EngineUpdateResult {
            updated: false,
            previous_version: info.current_version.clone(),
            new_version: info.latest_version.clone(),
            sha256: String::new(),
        });
    }

    let http = build_http_client(
        proxy_url,
        Duration::from_secs(15),
        Some(Duration::from_secs(180)),
        reqwest::redirect::Policy::limited(6),
        Some("Shizhen/2.0"),
    );

    // 1. Fetch & parse SHA2-256SUMS
    let sums_resp = http
        .get(&info.checksums_url)
        .send()
        .await
        .map_err(|_| EngineError::msg("下载 SHA-256 校验清单失败，请检查网络。"))?;
    if !sums_resp.status().is_success() {
        return Err(EngineError::msg("未找到官方 SHA-256 校验清单，为安全已中止更新。"));
    }
    let sums_text = sums_resp
        .text()
        .await
        .map_err(|_| EngineError::msg("读取 SHA-256 校验清单失败。"))?;
    let expected_sha = parse_sha256_for_asset(&sums_text, &info.asset_name)
        .ok_or_else(|| EngineError::msg("校验清单中缺少目标安装包哈希，已中止更新。"))?;

    // 2. Download binary / zip (bounded <= 80 MB)
    let dl_resp = http
        .get(&info.download_url)
        .send()
        .await
        .map_err(|_| EngineError::msg("下载新版 yt-dlp 失败，请检查网络。"))?;
    if !dl_resp.status().is_success() {
        return Err(EngineError::msg("下载新版 yt-dlp 失败，服务器返回错误状态。"));
    }
    if dl_resp.content_length().is_some_and(|l| l > 80 * 1024 * 1024) {
        return Err(EngineError::msg("更新包体积异常，已中止。"));
    }
    let payload = dl_resp
        .bytes()
        .await
        .map_err(|_| EngineError::msg("下载新版 yt-dlp 时连接中断。"))?;
    if payload.is_empty() || payload.len() > 80 * 1024 * 1024 {
        return Err(EngineError::msg("更新包为空或超出大小限制。"));
    }

    // 3. Strict SHA-256 verification BEFORE touching engine/
    let actual_sha = hex::encode(Sha256::digest(&payload));
    if actual_sha != expected_sha {
        return Err(EngineError::msg(
            "更新包 SHA-256 校验不匹配，可能已损坏或被篡改，已自动拦截。",
        ));
    }

    // 4. Stage extracted new files into engine/.yt-dlp-stage
    let stage_dir = engine_dir.join(".yt-dlp-stage");
    let backup_dir = engine_dir.join(".yt-dlp-backup");
    let _ = fs::remove_dir_all(&stage_dir);
    let _ = fs::remove_dir_all(&backup_dir);
    fs::create_dir_all(&stage_dir)
        .map_err(|_| EngineError::msg("无法在 engine 目录创建更新临时文件夹，请检查写权限。"))?;

    let is_zip = info.asset_name.ends_with(".zip");
    if is_zip {
        extract_zip_safe(&payload, &stage_dir)?;
    } else {
        let bin_name = yt_dlp_bin_path(engine_dir)
            .file_name()
            .unwrap()
            .to_os_string();
        let target = stage_dir.join(bin_name);
        fs::write(&target, &payload)
            .map_err(|_| EngineError::msg("写入暂存引擎文件失败。"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(0o755));
        }
    }

    let staged_bin = yt_dlp_bin_path(&stage_dir);
    if !staged_bin.is_file() {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(EngineError::msg("更新包内未找到有效的 yt-dlp 可执行文件。"));
    }

    // 5. Atomic backup -> swap -> smoke test -> rollback on failure!
    fs::create_dir_all(&backup_dir)
        .map_err(|_| EngineError::msg("无法创建引擎备份目录。"))?;
    let cur_bin = yt_dlp_bin_path(engine_dir);
    let cur_internal = engine_dir.join("_internal");
    let staged_internal = stage_dir.join("_internal");
    let bak_bin = yt_dlp_bin_path(&backup_dir);
    let bak_internal = backup_dir.join("_internal");

    let had_bin = cur_bin.is_file();
    let had_internal = cur_internal.is_dir();

    let swap_internal = is_zip && had_internal && staged_internal.is_dir();
    let swap_res: Result<()> = (|| {
        if had_bin {
            fs::rename(&cur_bin, &bak_bin)
                .map_err(|_| EngineError::msg("无法备份当前 yt-dlp（可能有任务正在运行，请先暂停所有任务）。"))?;
        }
        if swap_internal {
            fs::rename(&cur_internal, &bak_internal)
                .map_err(|_| EngineError::msg("无法备份当前 _internal 目录（请先暂停所有任务）。"))?;
        }
        fs::rename(&staged_bin, &cur_bin)
            .map_err(|_| EngineError::msg("替换新版 yt-dlp 失败。"))?;
        if is_zip && staged_internal.is_dir() {
            fs::rename(&staged_internal, &cur_internal)
                .map_err(|_| EngineError::msg("替换新版 _internal 目录失败。"))?;
        }
        Ok(())
    })();

    if let Err(e) = swap_res {
        rollback_engine(&cur_bin, &cur_internal, &bak_bin, &bak_internal, had_bin, swap_internal);
        let _ = fs::remove_dir_all(&stage_dir);
        let _ = fs::remove_dir_all(&backup_dir);
        return Err(e);
    }

    // 6. Smoke-check new yt-dlp --version; automatically roll back if broken!
    let verified = run_process(
        &cur_bin,
        &[
            "--ignore-config".into(),
            "--no-plugin-dirs".into(),
            "--version".into(),
        ],
        None,
        64 * 1024,
    )
    .await;

    let new_ver = match verified {
        Ok(out) if !out.trim().is_empty() => out.trim().to_string(),
        _ => {
            rollback_engine(&cur_bin, &cur_internal, &bak_bin, &bak_internal, had_bin, swap_internal);
            let _ = fs::remove_dir_all(&stage_dir);
            let _ = fs::remove_dir_all(&backup_dir);
            return Err(EngineError::msg("新版 yt-dlp 自检失败，已自动回滚到原版本。"));
        }
    };

    let _ = fs::remove_dir_all(&stage_dir);
    let _ = fs::remove_dir_all(&backup_dir);

    Ok(EngineUpdateResult {
        updated: true,
        previous_version: info.current_version.clone(),
        new_version: new_ver,
        sha256: actual_sha,
    })
}

fn rollback_engine(
    cur_bin: &Path,
    cur_internal: &Path,
    bak_bin: &Path,
    bak_internal: &Path,
    had_bin: bool,
    restore_internal: bool,
) {
    if had_bin && bak_bin.is_file() {
        let _ = fs::remove_file(cur_bin);
        let _ = fs::rename(bak_bin, cur_bin);
    }
    if restore_internal && bak_internal.is_dir() {
        let _ = fs::remove_dir_all(cur_internal);
        let _ = fs::rename(bak_internal, cur_internal);
    }
}

pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    for line in sums_text.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?.trim();
        let name = parts.next()?.trim().trim_start_matches('*');
        if name == asset_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn extract_zip_safe(bytes: &[u8], dest: &Path) -> Result<()> {
    let reader = Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|_| EngineError::msg("更新压缩包格式无效或已损坏。"))?;
    if archive.len() > 20_000 {
        return Err(EngineError::msg("更新压缩包条目过多，已中止。"));
    }
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|_| EngineError::msg("解压更新包条目失败。"))?;
        let Some(rel) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            return Err(EngineError::msg("更新包包含不安全路径，已拦截。"));
        };
        let out_path = dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|_| EngineError::msg("创建更新目录失败。"))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|_| EngineError::msg("创建更新目录失败。"))?;
            }
            let mut out = fs::File::create(&out_path)
                .map_err(|_| EngineError::msg("写出更新文件失败。"))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|_| EngineError::msg("解压更新文件失败。"))?;
        }
    }
    Ok(())
}
