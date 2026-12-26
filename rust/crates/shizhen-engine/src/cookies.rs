use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use shizhen_model::{EngineError, Result, display};
use url::Url;

pub const MAX_COOKIE_BYTES: u64 = 10_485_760;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieInspection {
    pub valid: bool,
    pub exists: bool,
    pub error: String,
    pub cookie_count: usize,
    pub valid_cookie_count: usize,
    pub expired_count: usize,
    pub domains: Vec<String>,
    pub suggested_name: String,
}

pub fn check_cookie_file(path: &Path) -> Result<()> {
    let meta = fs::metadata(path).map_err(|_| {
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("cookies.txt");
        EngineError::msg(format!("找不到登录文件「{fname}」，可能已被移动或删除。"))
    })?;
    let len = meta.len();
    if len == 0 || len > MAX_COOKIE_BYTES {
        return Err(EngineError::msg("登录文件为空或超过 10 MB。"));
    }
    let content = fs::read_to_string(path).map_err(|_| EngineError::msg("无法读取登录文件（请确认是 UTF-8 文本）。"))?;
    let first = content
        .trim_start_matches('\u{FEFF}')
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if first != "# Netscape HTTP Cookie File" && first != "# HTTP Cookie File" {
        return Err(EngineError::msg("请选择 Netscape 格式的 cookies.txt 文件。"));
    }
    Ok(())
}

/// Parse metadata (domains, valid/expired counts, suggested label) from a Netscape cookies.txt file.
/// Never stores or returns any cookie values!
pub fn inspect_cookie_file(path: &Path) -> CookieInspection {
    let exists = path.is_file();
    if !exists {
        return CookieInspection {
            valid: false,
            exists: false,
            error: "文件不存在或已被移动".into(),
            suggested_name: fallback_file_stem(path),
            ..Default::default()
        };
    }
    if let Err(e) = check_cookie_file(path) {
        return CookieInspection {
            valid: false,
            exists: true,
            error: e.to_string(),
            suggested_name: fallback_file_stem(path),
            ..Default::default()
        };
    }

    let content = match fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => {
            return CookieInspection {
                valid: false,
                exists: true,
                error: "无法读取登录文件".into(),
                suggested_name: fallback_file_stem(path),
                ..Default::default()
            };
        }
    };

    let now_unix = Utc::now().timestamp();
    let mut cookie_count = 0usize;
    let mut valid_cookie_count = 0usize;
    let mut expired_count = 0usize;
    let mut domain_counts: HashMap<String, (usize, usize)> = HashMap::new(); // (valid, total)

    for raw_line in content.trim_start_matches('\u{FEFF}').lines() {
        let line = raw_line.trim();
        let Some(fields) = parse_netscape_line(line) else {
            continue;
        };
        cookie_count += 1;
        let exp = fields[4].trim().parse::<i64>().unwrap_or(0);
        let is_expired = exp > 0 && exp < now_unix;
        if is_expired {
            expired_count += 1;
        } else {
            valid_cookie_count += 1;
        }
        let site = normalize_site_domain(fields[0]);
        if !site.is_empty() {
            let entry = domain_counts.entry(site).or_insert((0, 0));
            if !is_expired {
                entry.0 += 1;
            }
            entry.1 += 1;
        }
    }

    let mut ranked: Vec<(String, usize, usize)> = domain_counts
        .into_iter()
        .map(|(d, (v, t))| (d, v, t))
        .collect();
    ranked.sort_by(|a, b| {
        platform_priority(&b.0)
            .cmp(&platform_priority(&a.0))
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    let domains: Vec<String> = ranked.into_iter().take(12).map(|(d, _, _)| d).collect();
    let suggested_name = suggest_profile_name(&domains, path);

    if cookie_count == 0 {
        return CookieInspection {
            valid: false,
            exists: true,
            error: "文件里没有有效的 Cookie 记录".into(),
            suggested_name,
            ..Default::default()
        };
    }

    CookieInspection {
        valid: true,
        exists: true,
        error: String::new(),
        cookie_count,
        valid_cookie_count,
        expired_count,
        domains,
        suggested_name,
    }
}

/// Merge one or more Netscape cookies.txt files into an ephemeral Netscape string.
/// Earlier files in `sources` take precedence when `(domain, path, name)` collides.
pub fn merge_cookie_files(sources: &[String]) -> Result<String> {
    let mut out = String::from("# Netscape HTTP Cookie File\n");
    let mut seen: HashSet<(String, String, String)> = HashSet::new();

    for src in sources {
        let p = Path::new(src);
        check_cookie_file(p)?;
        let content = fs::read_to_string(p).map_err(|_| EngineError::msg("无法读取登录文件。"))?;
        for raw_line in content.trim_start_matches('\u{FEFF}').lines() {
            let line = raw_line.trim();
            let Some(fields) = parse_netscape_line(line) else {
                continue;
            };
            let key = (
                fields[0].trim().to_ascii_lowercase(),
                fields[2].trim().to_string(),
                fields[5].trim().to_string(),
            );
            if !seen.insert(key) {
                continue;
            }
            if out.len() + line.len() + 1 > MAX_COOKIE_BYTES as usize {
                return Err(EngineError::msg("合并后的登录文件超过 10 MB 上限，请减少启用的文件数量。"));
            }
            out.push_str(line);
            out.push('\n');
        }
    }
    Ok(out)
}

/// Check whether any enabled Netscape cookie file contains at least one non-expired
/// cookie belonging to any of `target_domains` (e.g. `["douyin.com", "iesdouyin.com"]`).
/// Gracefully ignores missing or unreadable files so one stale profile never blocks unrelated sites.
pub fn has_valid_cookies_for_domains(sources: &[String], target_domains: &[&str]) -> bool {
    if sources.is_empty() || target_domains.is_empty() {
        return false;
    }
    let targets: Vec<String> = target_domains
        .iter()
        .map(|d| d.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .collect();
    if targets.is_empty() {
        return false;
    }
    let now_unix = Utc::now().timestamp();
    for src in sources {
        let p = Path::new(src);
        let Ok(meta) = fs::metadata(p) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_COOKIE_BYTES {
            continue;
        }
        let Ok(content) = fs::read_to_string(p) else {
            continue;
        };
        for raw_line in content.trim_start_matches('\u{FEFF}').lines() {
            let line = raw_line.trim();
            let Some(fields) = parse_netscape_line(line) else {
                continue;
            };
            let exp = fields[4].trim().parse::<i64>().unwrap_or(0);
            if exp > 0 && exp < now_unix {
                continue;
            }
            let clean_dom = fields[0]
                .trim()
                .trim_start_matches('.')
                .trim_end_matches('.')
                .to_ascii_lowercase();
            if clean_dom.is_empty() {
                continue;
            }
            let site_dom = normalize_site_domain(&clean_dom);
            if targets.iter().any(|t| {
                clean_dom == *t || clean_dom.ends_with(&format!(".{t}")) || site_dom == *t
            }) {
                return true;
            }
        }
    }
    false
}

/// Build an RFC-scoped `Cookie` HTTP header matching `url` (domain, path, secure flag, non-expired)
/// from the enabled Netscape cookie files. Earlier files in `sources` take precedence.
pub fn cookie_header_for_url(sources: &[String], url: &Url) -> Option<String> {
    if sources.is_empty() {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let is_https = url.scheme().eq_ignore_ascii_case("https");
    let req_path = if url.path().is_empty() { "/" } else { url.path() };
    let now_unix = Utc::now().timestamp();

    let mut seen_names: HashSet<String> = HashSet::new();
    let mut pairs: Vec<String> = Vec::new();
    let mut total_len = 0usize;

    'files: for src in sources {
        let p = Path::new(src);
        let Ok(meta) = fs::metadata(p) else {
            continue;
        };
        if meta.len() == 0 || meta.len() > MAX_COOKIE_BYTES {
            continue;
        }
        let Ok(content) = fs::read_to_string(p) else {
            continue;
        };
        for raw_line in content.trim_start_matches('\u{FEFF}').lines() {
            let line = raw_line.trim();
            let Some(fields) = parse_netscape_line(line) else {
                continue;
            };
            let exp = fields[4].trim().parse::<i64>().unwrap_or(0);
            if exp > 0 && exp < now_unix {
                continue;
            }
            if fields[3].trim().eq_ignore_ascii_case("TRUE") && !is_https {
                continue;
            }
            let raw_dom = fields[0].trim().to_ascii_lowercase();
            let clean_dom = raw_dom.trim_start_matches('.').trim_end_matches('.');
            if clean_dom.is_empty() {
                continue;
            }
            let allow_sub = raw_dom.starts_with('.') || fields[1].trim().eq_ignore_ascii_case("TRUE");
            let dom_ok = host == clean_dom || (allow_sub && host.ends_with(&format!(".{clean_dom}")));
            if !dom_ok {
                continue;
            }
            let cpath = fields[2].trim();
            let path_ok = cpath.is_empty()
                || cpath == "/"
                || req_path == cpath
                || (req_path.starts_with(cpath)
                    && (cpath.ends_with('/')
                        || req_path.as_bytes().get(cpath.len()) == Some(&b'/')));
            if !path_ok {
                continue;
            }
            let name = fields[5].trim();
            let val = fields[6].trim();
            if name.is_empty()
                || name.chars().any(|c| c.is_control() || c == ';' || c == '=')
                || val.chars().any(|c| c.is_control() || c == ';')
            {
                continue;
            }
            if !seen_names.insert(name.to_string()) {
                continue;
            }
            let pair = format!("{name}={val}");
            if total_len + pair.len() + 2 > 16 * 1024 {
                break 'files;
            }
            total_len += pair.len() + 2;
            pairs.push(pair);
        }
    }

    if pairs.is_empty() {
        None
    } else {
        Some(pairs.join("; "))
    }
}

/// Return site domains that appear in 2 or more enabled profiles (potential multi-account conflict).
pub fn detect_domain_conflicts(enabled_domain_lists: &[Vec<String>]) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for list in enabled_domain_lists {
        let unique: HashSet<&str> = list.iter().map(String::as_str).collect();
        for d in unique {
            *counts.entry(d).or_insert(0) += 1;
        }
    }
    let mut conflicts: Vec<String> = counts
        .into_iter()
        .filter(|(_, c)| *c >= 2)
        .map(|(d, _)| d.to_string())
        .collect();
    conflicts.sort_by(|a, b| platform_priority(b).cmp(&platform_priority(a)).then_with(|| a.cmp(b)));
    conflicts
}

fn parse_netscape_line(line: &str) -> Option<[&str; 7]> {
    if line.is_empty() {
        return None;
    }
    let data = if let Some(rest) = line.strip_prefix("#HttpOnly_") {
        rest
    } else if line.starts_with('#') {
        return None;
    } else {
        line
    };
    let mut iter = data.splitn(7, '\t');
    let f0 = iter.next()?;
    let f1 = iter.next()?;
    let f2 = iter.next()?;
    let f3 = iter.next()?;
    let f4 = iter.next()?;
    let f5 = iter.next()?;
    let f6 = iter.next()?;
    if f0.trim().is_empty() || f5.trim().is_empty() {
        return None;
    }
    Some([f0, f1, f2, f3, f4, f5, f6])
}

pub fn normalize_site_domain(raw: &str) -> String {
    let host = raw.trim().trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return String::new();
    }
    let parts: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if parts.len() <= 2 {
        return parts.join(".");
    }
    let tail2 = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    let is_multi_tld = matches!(
        tail2.as_str(),
        "com.cn" | "net.cn" | "org.cn" | "gov.cn" | "co.jp" | "co.uk" | "com.hk" | "com.tw" | "com.au" | "co.kr"
    );
    let take = if is_multi_tld && parts.len() >= 3 { 3 } else { 2 };
    parts[parts.len() - take..].join(".")
}

fn platform_priority(domain: &str) -> u8 {
    match domain {
        "youtube.com" => 100,
        "bilibili.com" => 95,
        "douyin.com" => 90,
        "xiaohongshu.com" => 88,
        "x.com" | "twitter.com" => 85,
        "weibo.com" => 80,
        "kuaishou.com" => 78,
        "instagram.com" | "tiktok.com" | "twitch.tv" | "nicovideo.jp" | "vimeo.com" => 75,
        "google.com" => 10, // rank below youtube.com when both exist
        _ => 40,
    }
}

fn suggest_profile_name(domains: &[String], path: &Path) -> String {
    if let Some(primary) = domains.first() {
        let known = match primary.as_str() {
            "youtube.com" => Some("YouTube 凭证"),
            "bilibili.com" => Some("B 站凭证"),
            "douyin.com" => Some("抖音凭证"),
            "xiaohongshu.com" => Some("小红书凭证"),
            "kuaishou.com" => Some("快手凭证"),
            "weibo.com" => Some("微博凭证"),
            "x.com" | "twitter.com" => Some("X / Twitter 凭证"),
            "instagram.com" => Some("Instagram 凭证"),
            "tiktok.com" => Some("TikTok 凭证"),
            "twitch.tv" => Some("Twitch 凭证"),
            "nicovideo.jp" => Some("Niconico 凭证"),
            "vimeo.com" => Some("Vimeo 凭证"),
            "google.com" => Some("Google 凭证"),
            _ => None,
        };
        if let Some(label) = known {
            return label.to_string();
        }
        return format!("{primary} 凭证");
    }
    fallback_file_stem(path)
}

fn fallback_file_stem(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("登录凭证");
    let cleaned = display::clean(stem, 40);
    if cleaned.is_empty() {
        "登录凭证".into()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspects_httponly_and_expired_and_suggests_youtube() {
        let dir = std::env::temp_dir().join(format!("sz-ck-test-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("yt.txt");
        let future = Utc::now().timestamp() + 86400;
        let past = Utc::now().timestamp() - 86400;
        let body = format!(
            "# Netscape HTTP Cookie File\n\
             # comment line\n\
             .google.com\tTRUE\t/\tTRUE\t{future}\tNID\tabc\n\
             #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t{future}\t__Secure-3PSID\txyz\n\
             .youtube.com\tTRUE\t/\tFALSE\t{past}\tOLD\t123\n"
        );
        fs::write(&file, body).unwrap();

        let info = inspect_cookie_file(&file);
        assert!(info.valid);
        assert_eq!(info.cookie_count, 3);
        assert_eq!(info.valid_cookie_count, 2);
        assert_eq!(info.expired_count, 1);
        assert_eq!(info.domains[0], "youtube.com");
        assert!(info.domains.contains(&"google.com".to_string()));
        assert_eq!(info.suggested_name, "YouTube 凭证");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merges_multiple_cookie_files_with_first_priority_and_detects_conflicts() {
        let dir = std::env::temp_dir().join(format!("sz-ck-merge-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("yt1.txt");
        let f2 = dir.join("bili_and_yt2.txt");
        fs::write(
            &f1,
            "# Netscape HTTP Cookie File\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tFIRST\n",
        )
        .unwrap();
        fs::write(
            &f2,
            "# Netscape HTTP Cookie File\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tSECOND\n.bilibili.com\tTRUE\t/\tFALSE\t0\tSESSDATA\tBILI\n",
        )
        .unwrap();

        let merged = merge_cookie_files(&[f1.to_string_lossy().into(), f2.to_string_lossy().into()]).unwrap();
        assert!(merged.contains("SID\tFIRST"));
        assert!(!merged.contains("SID\tSECOND"));
        assert!(merged.contains("SESSDATA\tBILI"));

        let c = detect_domain_conflicts(&[
            vec!["youtube.com".into()],
            vec!["bilibili.com".into(), "youtube.com".into()],
        ]);
        assert_eq!(c, vec!["youtube.com".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_limit_stops_before_reading_later_profiles() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let files = [dir.join("a"), dir.join("b")];
        let line = "example.org\tFALSE\t/\tFALSE\t0\t";
        fs::write(&files[0], format!("{line}a\t1\n{line}huge\t{}", "x".repeat(16384))).unwrap();
        fs::write(&files[1], format!("{line}b\t2")).unwrap();
        let sources = files.map(|p| p.to_string_lossy().into_owned());
        let url = Url::parse("https://example.org/").unwrap();
        assert_eq!(cookie_header_for_url(&sources, &url).as_deref(), Some("a=1"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scopes_cookies_by_domain_and_builds_share_header() {
        let dir = std::env::temp_dir().join(format!("sz-ck-scope-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        let yt = dir.join("yt.txt");
        let xhs = dir.join("xhs.txt");
        let future = Utc::now().timestamp() + 86400;
        let past = Utc::now().timestamp() - 86400;
        fs::write(
            &yt,
            format!("# Netscape HTTP Cookie File\n#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t{future}\tSID\tYT123\n"),
        )
        .unwrap();
        fs::write(
            &xhs,
            format!(
                "# Netscape HTTP Cookie File\n\
                 .xiaohongshu.com\tTRUE\t/\tTRUE\t{future}\tweb_session\tXHS_OK\n\
                 .xiaohongshu.com\tTRUE\t/\tFALSE\t{past}\texpired_key\tNOPE\n"
            ),
        )
        .unwrap();

        let only_yt = vec![yt.to_string_lossy().into_owned()];
        assert!(!has_valid_cookies_for_domains(&only_yt, &["douyin.com", "iesdouyin.com"]));
        assert!(!has_valid_cookies_for_domains(&only_yt, &["xiaohongshu.com"]));
        assert!(has_valid_cookies_for_domains(&only_yt, &["youtube.com"]));

        let both = vec![yt.to_string_lossy().into_owned(), xhs.to_string_lossy().into_owned()];
        assert!(has_valid_cookies_for_domains(&both, &["xiaohongshu.com"]));
        let xhs_url = Url::parse("https://www.xiaohongshu.com/discovery/item/123456").unwrap();
        let hdr = cookie_header_for_url(&both, &xhs_url).expect("expected xhs cookie header");
        assert_eq!(hdr, "web_session=XHS_OK");
        // Secure cookie must NOT be sent over plain HTTP
        let xhs_http = Url::parse("http://www.xiaohongshu.com/discovery/item/123456").unwrap();
        assert!(cookie_header_for_url(&both, &xhs_http).is_none());
        // YouTube cookie must NOT leak to Douyin
        let dy_url = Url::parse("https://www.iesdouyin.com/share/video/123456/").unwrap();
        assert!(cookie_header_for_url(&both, &dy_url).is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
