use chrono::Local;
use regex::Regex;
use shizhen_model::{Job, Phase, Preferences};

use crate::VideoEngine;

/// Build a privacy-scrubbed diagnostic summary (auto-redacts cookies, tokens,
/// proxy credentials, private keys, and sensitive query parameters).
pub fn build_diagnostic_report(
    engine: &VideoEngine,
    engine_version: &str,
    prefs: &Preferences,
    jobs: &[Job],
) -> String {
    let js_rt = match engine.js_runtime() {
        Some((kind, _)) => kind,
        None => "missing",
    };
    let proxy_status = if prefs.proxy_url.trim().is_empty() {
        "system (auto)".to_string()
    } else {
        redact_proxy(&prefs.proxy_url)
    };
    let cookie_status = if !prefs.cookie_profiles.is_empty() {
        let enabled = prefs.cookie_profiles.iter().filter(|p| p.enabled).count();
        format!("{enabled} enabled / {} total (paths redacted)", prefs.cookie_profiles.len())
    } else if prefs.cookie_file.trim().is_empty() {
        "none".to_string()
    } else {
        "configured (path redacted)".to_string()
    };
    let failed: Vec<&Job> = jobs.iter().filter(|j| j.phase == Phase::Failed).take(8).collect();
    let active_cnt = jobs
        .iter()
        .filter(|j| matches!(j.phase, Phase::Queued | Phase::Downloading | Phase::Processing))
        .count();
    let done_cnt = jobs.iter().filter(|j| j.phase == Phase::Completed).count();

    let mut out = String::new();
    out.push_str("# 拾帧 · 诊断报告（已自动脱敏）\n");
    out.push_str(&format!("- 生成时间: {}\n", Local::now().format("%Y-%m-%d %H:%M:%S")));
    out.push_str(&format!("- 应用版本: 拾帧 v{} (Rust + Tauri 2)\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!("- 运行平台: {} / {}\n", std::env::consts::OS, std::env::consts::ARCH));
    out.push_str(&format!(
        "- 引擎状态: ready={} | yt-dlp={} | js_runtime={} | probe=shizhen-probe (zero ffprobe)\n",
        engine.ready(),
        if engine_version.is_empty() { "unknown" } else { engine_version },
        js_rt
    ));
    out.push_str(&format!(
        "- 网络配置: proxy={} | speed_limit={} KB/s | threads={} | concurrency={}\n",
        proxy_status, prefs.speed_limit_kbps, prefs.direct_threads, prefs.concurrency
    ));
    out.push_str(&format!(
        "- 偏好设置: theme={} | close_to_tray={} | notify={} | post_action={} | cookie_file={}\n",
        prefs.theme, prefs.close_to_tray, prefs.notify_on_complete, prefs.post_action, cookie_status
    ));
    out.push_str(&format!(
        "- 任务统计: total={} | active={} | completed={} | failed={}\n",
        jobs.len(),
        active_cnt,
        done_cnt,
        failed.len()
    ));

    if !failed.is_empty() {
        out.push_str("\n## 最近失败任务（已脱敏）\n");
        for j in failed {
            out.push_str(&format!(
                "- [{}] kind={:?} | host={} | error={}\n",
                redact_secrets(&j.title),
                j.quality.effective_kind(),
                extract_host_only(&j.source.url),
                redact_secrets(&j.error)
            ));
        }
    }
    out
}

pub fn redact_proxy(raw: &str) -> String {
    if let Some((scheme, rest)) = raw.split_once("://") {
        let host_part = rest.rsplit('@').next().unwrap_or(rest);
        if rest.contains('@') {
            return format!("{scheme}://***@{host_part}");
        }
        return format!("{scheme}://{host_part}");
    }
    "configured".to_string()
}

fn extract_host_only(url: &str) -> String {
    if url.len() >= 7 && url.as_bytes()[..7].eq_ignore_ascii_case(b"magnet:") {
        return "magnet (hash redacted)".to_string();
    }
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

pub fn redact_secrets(text: &str) -> String {
    let re_param = Regex::new(
        r"(?i)([?&](?:token|auth|sig|signature|key|cookie|sess|session|secret|password|pass|access_token|auth_key)=)[^&\s]+",
    )
    .unwrap();
    let s1 = re_param.replace_all(text, "${1}***");
    let re_hdr = Regex::new(r"(?i)(cookie|authorization|x-auth-token)\s*[:=]\s*[^\r\n;]+").unwrap();
    let s2 = re_hdr.replace_all(&s1, "${1}: ***");
    let re_user = Regex::new(r"(?i)(https?://|socks5h?://)[^/\s@]+@").unwrap();
    re_user.replace_all(&s2, "${1}***@").into_owned()
}
