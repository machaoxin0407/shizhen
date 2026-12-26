use regex::Regex;
use shizhen_model::{EngineError, display};

pub fn from_engine(raw: &str) -> EngineError {
    let s = raw.to_ascii_lowercase();
    let has = |hints: &[&str]| hints.iter().any(|h| s.contains(h));

    if has(&["drm protected", "drm-protected", "drm protection", "protected by drm", "has drm"]) {
        return EngineError::msg("视频受 DRM 保护，无法下载。");
    }
    if has(&["no space left", "disk full", "not enough space", "winerror 112"]) {
        return EngineError::msg("磁盘空间不足。请释放空间或更换保存位置。");
    }
    if has(&["cookie file", "netscape format", "cookies must be"]) {
        return EngineError::msg("无法读取登录文件，请在设置中重新选择 Netscape 格式的 cookies.txt。");
    }
    if has(&["permission denied", "access is denied", "winerror 5", "unable to open for writing"]) {
        return EngineError::msg("无法写入目标文件。请检查目录权限或文件占用。");
    }
    if has(&["unsupported url", "not a valid url", "unknown url type"]) {
        return EngineError::unsupported("暂不支持此链接。请粘贴视频播放页或媒体直链。");
    }
    if has(&[
        "private video", "members-only", "requires purchase", "subscriber-only",
        "premium-only", "only available to", "requires payment",
    ]) {
        return EngineError::msg("这是私密、付费或仅限会员的内容。请确认账号有权访问。");
    }
    if has(&["not available in your country", "geo-restricted", "geo restricted", "not available from your location"]) {
        return EngineError::msg("该视频在当前地区不可用。");
    }
    if has(&["captcha", "not a bot", "verify you are", "challenge", "verification required"]) {
        return EngineError::msg("网站要求浏览器验证。可点「网页识别」打开播放页。若仍受限，请使用站点提供的保存方式。");
    }
    if has(&["fresh cookies (not necessarily logged in)", "fresh cookies are needed"]) {
        return EngineError::unsupported("平台要求更新登录状态。可在设置中重新选择自己的登录文件。");
    }
    if has(&[
        "sign in", "login", "log in", "cookies", "authentication",
        "http error 401", "age-restricted", "需要登录", "请先登录",
    ]) {
        return EngineError::msg("平台要求登录或验证。可在设置中选择你自己的登录文件后重试。");
    }
    if has(&["http error 403", "forbidden"]) {
        return EngineError::msg("站点拒绝了请求（403）。请检查访问权限，或重新粘贴最新的分享链接。");
    }
    if has(&["http error 404", "video unavailable", "not found", "has been removed", "deleted by"]) {
        return EngineError::msg("视频不存在或已失效。请检查链接及访问权限。");
    }
    if has(&["http error 429", "too many requests", "rate limit"]) {
        return EngineError::msg("请求过于频繁。请降低并发数，稍后再试。");
    }
    if has(&[
        "timed out", "timeout", "connection", "resolve host", "getaddrinfo",
        "network", "certificate verify", "dns", "proxyerror", "ssl:",
    ]) {
        return EngineError::msg("无法连接到站点。请检查网络，确认浏览器可以打开此链接。");
    }
    if has(&["requested format", "no video formats", "format is not available"]) {
        return EngineError::msg("该画质目前不可用。请重新解析链接并选择其他画质。");
    }
    if has(&["ffmpeg", "postprocessing", "post-processing"]) {
        return EngineError::msg("音视频合并失败。请检查 FFmpeg、磁盘空间和文件占用。");
    }
    if has(&["unable to extract", "unable to download webpage", "no media", "did not get any data"]) {
        return EngineError::unsupported("未能从页面提取视频。请检查访问权限或尝试更新 yt-dlp。");
    }

    let line = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .next_back()
        .unwrap_or("");
    let url_re = Regex::new(r#"(?i)https?://[^\s"']+"#).unwrap();
    let redacted = url_re.replace_all(line, "[链接]").replace("ERROR: ", "");
    let detail = display::clean(&redacted, 190);
    if detail.is_empty() {
        EngineError::msg("引擎未能处理该链接。请稍后重试。")
    } else {
        EngineError::msg(detail)
    }
}
