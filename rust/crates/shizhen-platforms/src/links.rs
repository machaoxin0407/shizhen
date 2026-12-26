use std::collections::HashSet;

use regex::Regex;
use url::Url;

pub const BLOB_HINT: &str = "这是播放器的临时地址。请复制地址栏中的播放页网址，用「网页识别」打开。";

pub fn is_blob_text(text: &str) -> bool {
    text.to_ascii_lowercase().contains("blob:")
}

pub fn check_http_url(text: &str) -> Option<String> {
    if text.is_empty() || text.len() > 16000 || text.chars().any(char::is_control) || text.contains('\\') {
        return None;
    }
    let uri = Url::parse(text).ok()?;
    if (uri.scheme() != "http" && uri.scheme() != "https")
        || uri.host_str().is_none_or(str::is_empty)
        || !uri.username().is_empty()
        || uri.password().is_some()
    {
        return None;
    }
    Some(uri.to_string())
}

pub fn extract_links(raw: &str) -> (Vec<String>, usize) {
    if raw.trim().is_empty() {
        return (vec![], 0);
    }
    let split_re = Regex::new(r"(?i)[,;](?:https?://|magnet:\?)").unwrap();
    let mut normalized = String::with_capacity(raw.len() + 16);
    let mut last = 0;
    for m in split_re.find_iter(raw) {
        normalized.push_str(&raw[last..m.start()]);
        normalized.push(' ');
        normalized.push_str(&raw[m.start() + 1..m.end()]);
        last = m.end();
    }
    normalized.push_str(&raw[last..]);

    let url_re = Regex::new(
        r#"(?i)(?:magnet:|https?://|(?:www\.|(?:b23\.tv|bili2233\.cn|(?:m\.)?bilibili\.com|(?:v\.|m\.)?douyin\.com|iesdouyin\.com|youtu\.be|youtube\.com|tiktok\.com|xhslink\.(?:com|cn)|xiaohongshu\.com|(?:v\.|c\.)?kuaishou\.com|mp\.weixin\.qq\.com|(?:m\.|video\.)?weibo\.(?:com|cn)|xiaoyuzhoufm\.com|(?:m\.)?ximalaya\.com|vimeo\.com|x\.com)/))[^\s<>"“”‘’，。；！？：〖〗【】「」《》、（）\u{200B}-\u{200F}\u{FEFF}]+"#,
    )
    .unwrap();
    let short_re = Regex::new(
        r"(?i)^https?://(?:(?:www\.)?xhslink\.(?:cn|com)|v\.douyin\.com|v\.kuaishou\.com|b23\.tv|bili2233\.cn)/[a-z0-9_./~-]+",
    )
    .unwrap();

    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut invalid_magnets = 0usize;

    for m in url_re.find_iter(&normalized) {
        let start = m.start();
        if start >= 5 && normalized.as_bytes()[start - 5..start].eq_ignore_ascii_case(b"blob:") {
            continue;
        }
        // Avoid matching bare domain suffixes immediately preceded by an alphanumeric or email/path char.
        let matched = m.as_str();
        if !matched.to_ascii_lowercase().starts_with("http://")
            && !matched.to_ascii_lowercase().starts_with("https://")
            && !matched.to_ascii_lowercase().starts_with("magnet:")
            && start > 0
            && let Some(prev) = normalized[..start].chars().next_back()
            && (prev.is_ascii_alphanumeric() || matches!(prev, '_' | '.' | '@' | '/' | ':'))
        {
            continue;
        }
        let mut s = matched
            .trim_end_matches(['.', ',', ';', '!', '\'', ':'])
            .to_string();
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            while s.ends_with(close) {
                let closes = s.chars().filter(|&c| c == close).count();
                let opens = s.chars().filter(|&c| c == open).count();
                if closes > opens {
                    s.pop();
                } else {
                    break;
                }
            }
        }
        if s.len() >= 7 && s.as_bytes()[..7].eq_ignore_ascii_case(b"magnet:") {
            if is_valid_magnet_basic(&s) {
                if seen.insert(s.clone()) {
                    result.push(s);
                }
            } else {
                invalid_magnets += 1;
            }
            continue;
        }
        if !s.to_ascii_lowercase().starts_with("http://") && !s.to_ascii_lowercase().starts_with("https://") {
            s = format!("https://{s}");
        }
        if let Some(sm) = short_re.find(&s) {
            let end = sm.end();
            if end < s.len() {
                let next_ch = s[end..].chars().next();
                if !matches!(next_ch, Some('?') | Some('#')) {
                    s = sm.as_str().trim_end_matches('.').to_string();
                }
            }
            if s.to_ascii_lowercase().starts_with("http://") {
                s = format!("https://{}", &s[7..]);
            }
        }
        if let Some(valid) = check_http_url(&s)
            && seen.insert(valid.clone())
        {
            result.push(valid);
        }
    }
    (result, invalid_magnets)
}

fn is_valid_magnet_basic(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.starts_with("magnet:?") && (lower.contains("xt=urn:btih:") || lower.contains("xt=urn:btmh:1220") || lower.contains("xt=urn%3abtih%3a"))
}

const KNOWN_SITES: &[(&str, &str)] = &[
    ("bilibili.com", "哔哩哔哩"),
    ("b23.tv", "哔哩哔哩"),
    ("bili2233.cn", "哔哩哔哩"),
    ("youtube.com", "YouTube"),
    ("youtu.be", "YouTube"),
    ("douyin.com", "抖音"),
    ("iesdouyin.com", "抖音"),
    ("tiktok.com", "TikTok"),
    ("weibo.com", "微博"),
    ("weibo.cn", "微博"),
    ("xiaohongshu.com", "小红书"),
    ("xhslink.com", "小红书"),
    ("xhslink.cn", "小红书"),
    ("kuaishou.com", "快手"),
    ("chenzhongtech.com", "快手"),
    ("gifshow.com", "快手"),
    ("mp.weixin.qq.com", "微信公众号"),
    ("xiaoyuzhoufm.com", "小宇宙"),
    ("ximalaya.com", "喜马拉雅"),
    ("instagram.com", "Instagram"),
    ("vimeo.com", "Vimeo"),
    ("twitch.tv", "Twitch"),
    ("x.com", "X"),
    ("twitter.com", "X"),
    ("facebook.com", "Facebook"),
    ("youku.com", "优酷"),
    ("v.qq.com", "腾讯视频"),
    ("iqiyi.com", "爱奇艺"),
    ("dailymotion.com", "Dailymotion"),
    ("reddit.com", "Reddit"),
    ("acfun.cn", "AcFun"),
];

pub fn is_known_media_site(text: &str) -> bool {
    if text.len() >= 7 && text[..7].eq_ignore_ascii_case("magnet:") {
        return true;
    }
    let Ok(uri) = Url::parse(text) else {
        return false;
    };
    let host = uri
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if KNOWN_SITES
        .iter()
        .any(|&(domain, _)| host == domain || host.ends_with(&format!(".{domain}")))
    {
        return true;
    }
    const EXTRA_MEDIA_HOSTS: &[&str] = &[
        "nicovideo.jp",
        "soundcloud.com",
        "bandcamp.com",
        "ixigua.com",
        "mgtv.com",
        "cctv.com",
        "ted.com",
        "kick.com",
        "rumble.com",
        "odysee.com",
        "threads.net",
        "pinterest.com",
        "fb.watch",
        "music.163.com",
        "y.qq.com",
    ];
    EXTRA_MEDIA_HOSTS
        .iter()
        .any(|&domain| host == domain || host.ends_with(&format!(".{domain}")))
}

pub fn site_label(text: &str) -> String {
    if text.len() >= 7 && text[..7].eq_ignore_ascii_case("magnet:") {
        return "磁力链接".to_string();
    }
    let Ok(uri) = Url::parse(text) else {
        return "视频".to_string();
    };
    let host = uri
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    for &(domain, label) in KNOWN_SITES {
        if host == domain || host.ends_with(&format!(".{domain}")) {
            return label.to_string();
        }
    }
    host.strip_prefix("www.").unwrap_or(&host).to_string()
}
