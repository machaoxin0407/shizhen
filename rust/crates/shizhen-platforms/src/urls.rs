use regex::Regex;
use shizhen_direct::accepts_url;
use shizhen_model::{EngineError, Result};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Site {
    Other,
    Douyin,
    RedNote,
    Bilibili,
    Kuaishou,
    WeChat,
    Weibo,
    Xiaoyuzhou,
    Ximalaya,
}

pub fn in_zone(host: &str, zone: &str) -> bool {
    host == zone || host.ends_with(&format!(".{zone}"))
}

pub fn owner(url: &Url) -> Site {
    let h = url.host_str().unwrap_or("").to_ascii_lowercase();
    if in_zone(&h, "douyin.com") || in_zone(&h, "iesdouyin.com") {
        Site::Douyin
    } else if in_zone(&h, "xiaohongshu.com") || in_zone(&h, "xhslink.com") || in_zone(&h, "xhslink.cn") {
        Site::RedNote
    } else if in_zone(&h, "bilibili.com") || matches!(h.as_str(), "b23.tv" | "bili2233.cn") {
        Site::Bilibili
    } else if in_zone(&h, "kuaishou.com") || in_zone(&h, "chenzhongtech.com") || in_zone(&h, "gifshow.com") {
        Site::Kuaishou
    } else if h == "mp.weixin.qq.com" {
        Site::WeChat
    } else if in_zone(&h, "weibo.com") || in_zone(&h, "weibo.cn") {
        Site::Weibo
    } else if in_zone(&h, "xiaoyuzhoufm.com") {
        Site::Xiaoyuzhou
    } else if in_zone(&h, "ximalaya.com") {
        Site::Ximalaya
    } else {
        Site::Other
    }
}

pub fn is_short_bili(url: &Url) -> bool {
    matches!(url.host_str().unwrap_or("").to_ascii_lowercase().as_str(), "b23.tv" | "bili2233.cn")
}

pub fn web_address(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "http")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

pub fn secure(url: &Url) -> Url {
    if url.scheme() == "https" {
        url.clone()
    } else {
        let mut u = url.clone();
        let _ = u.set_scheme("https");
        let _ = u.set_port(None);
        u
    }
}

pub fn is_media(url: &Url, site: Site) -> bool {
    if !web_address(url) {
        return false;
    }
    let h = url.host_str().unwrap_or("").to_ascii_lowercase();
    match site {
        Site::Douyin => {
            in_zone(&h, "douyinvod.com")
                || in_zone(&h, "snssdk.com")
                || in_zone(&h, "douyin.com")
                || in_zone(&h, "iesdouyin.com")
                || in_zone(&h, "ixigua.com")
                || in_zone(&h, "bytecdn.cn")
                || in_zone(&h, "douyincdn.com")
                || in_zone(&h, "douyinpic.com")
                || in_zone(&h, "byteimg.com")
                || in_zone(&h, "pstatp.com")
                || in_zone(&h, "ibytedtos.com")
        }
        Site::RedNote => in_zone(&h, "xhscdn.com") || in_zone(&h, "xhscdn.net") || in_zone(&h, "xiaohongshu.com"),
        Site::Kuaishou => {
            in_zone(&h, "kwimgs.com")
                || in_zone(&h, "yximgs.com")
                || in_zone(&h, "kuaishou.com")
                || in_zone(&h, "ksyungslb.com")
                || in_zone(&h, "kwaicdn.com")
                || in_zone(&h, "chenzhongtech.com")
                || in_zone(&h, "gifshow.com")
        }
        Site::WeChat => in_zone(&h, "qpic.cn") || in_zone(&h, "qq.com") || in_zone(&h, "qlogo.cn"),
        Site::Weibo => {
            in_zone(&h, "weibocdn.com")
                || in_zone(&h, "sinaimg.cn")
                || in_zone(&h, "weibo.com")
                || in_zone(&h, "weibo.cn")
                || in_zone(&h, "miaopai.com")
        }
        Site::Xiaoyuzhou => {
            in_zone(&h, "xyzcdn.net")
                || in_zone(&h, "xiaoyuzhoufm.com")
                || accepts_url(&Url::parse("https://www.xiaoyuzhoufm.com/").unwrap(), url)
        }
        Site::Ximalaya => in_zone(&h, "xmcdn.com") || in_zone(&h, "ximalaya.com"),
        _ => false,
    }
}

pub fn referer_for(site: Site) -> &'static str {
    match site {
        Site::Douyin => "https://www.iesdouyin.com/",
        Site::RedNote => "https://www.xiaohongshu.com/",
        Site::Kuaishou => "https://www.kuaishou.com/",
        Site::WeChat => "https://mp.weixin.qq.com/",
        Site::Weibo => "https://m.weibo.cn/",
        Site::Xiaoyuzhou => "https://www.xiaoyuzhoufm.com/",
        Site::Ximalaya => "https://www.ximalaya.com/",
        _ => "https://www.bilibili.com/",
    }
}

pub fn query_field(url: &Url, name: &str) -> String {
    url.query_pairs()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

pub fn extract_id(url: &Url, site: Site) -> String {
    let path = url.path();
    match site {
        Site::RedNote => {
            let re = Regex::new(r"^/(?:explore|discovery/item|user/profile/[0-9a-fA-F]+)/([0-9a-fA-F]{24})(?:/|$)").unwrap();
            re.captures(path).map(|c| c[1].to_string()).unwrap_or_default()
        }
        Site::Douyin => {
            let re = Regex::new(r"^/(?:share/)?(?:video|note)/([0-9]{12,24})(?:/|$)").unwrap();
            if let Some(c) = re.captures(path) {
                return c[1].to_string();
            }
            let key = if path == "/player/video" { "vid" } else { "modal_id" };
            let modal = query_field(url, key);
            if modal.len() >= 12 && modal.len() <= 24 && modal.chars().all(|c| c.is_ascii_digit()) {
                modal
            } else {
                String::new()
            }
        }
        Site::Kuaishou => {
            let re = Regex::new(r"(?i)^/(?:fw/photo|short-video|photo)/([A-Za-z0-9_-]{6,64})(?:/|$)").unwrap();
            if let Some(c) = re.captures(path) {
                return c[1].to_string();
            }
            let pid = query_field(url, "photoId");
            if (6..=64).contains(&pid.len()) { pid } else { String::new() }
        }
        Site::WeChat => {
            let re = Regex::new(r"^/s/([A-Za-z0-9_-]{8,64})(?:/|$)").unwrap();
            if let Some(c) = re.captures(path) {
                return c[1].to_string();
            }
            let sn = query_field(url, "sn");
            if !sn.is_empty() { sn } else { query_field(url, "mid") }
        }
        Site::Weibo => {
            let re1 = Regex::new(r"(?i)^/(?:status|detail)/([A-Za-z0-9]{6,32})(?:/|$)").unwrap();
            if let Some(c) = re1.captures(path) {
                return c[1].to_string();
            }
            let re2 = Regex::new(r"^/([0-9]{5,16})/([A-Za-z0-9]{6,20})(?:/|$)").unwrap();
            re2.captures(path).map(|c| c[2].to_string()).unwrap_or_default()
        }
        Site::Xiaoyuzhou => {
            let re = Regex::new(r"^/episode/([0-9a-fA-F]{24})(?:/|$)").unwrap();
            re.captures(path).map(|c| c[1].to_string()).unwrap_or_default()
        }
        Site::Ximalaya => {
            let re = Regex::new(r"(?i)^/(?:sound|[^/]+/[0-9]+)/([0-9]{4,20})(?:/|$)").unwrap();
            re.captures(path).map(|c| c[1].to_string()).unwrap_or_default()
        }
        _ => String::new(),
    }
}

pub fn needs_share_page(url: &Url, site: Site) -> bool {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    match site {
        Site::Douyin => matches!(host.as_str(), "v.douyin.com" | "v.iesdouyin.com") || !extract_id(url, site).is_empty(),
        Site::RedNote => !in_zone(&host, "xiaohongshu.com") || !extract_id(url, site).is_empty(),
        Site::Kuaishou => host == "v.kuaishou.com" || !extract_id(url, site).is_empty(),
        Site::WeChat => url.path().to_ascii_lowercase().starts_with("/s") && !extract_id(url, site).is_empty(),
        Site::Weibo | Site::Xiaoyuzhou | Site::Ximalaya => !extract_id(url, site).is_empty(),
        _ => false,
    }
}

pub fn mobile_page(url: &Url, site: Site) -> Result<Url> {
    if owner(url) != site || !web_address(url) {
        return Err(EngineError::msg("无效的分享链接。"));
    }
    let id = extract_id(url, site);
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if site == Site::Douyin && !id.is_empty() {
        if url.path().contains("/note/") {
            return Ok(Url::parse(&format!("https://www.iesdouyin.com/share/note/{id}/")).unwrap());
        }
        if host == "www.iesdouyin.com" && url.path().starts_with("/share/video/") {
            return Ok(secure(url));
        }
        return Ok(Url::parse(&format!("https://www.iesdouyin.com/share/video/{id}/")).unwrap());
    }
    if site == Site::RedNote && !id.is_empty() {
        let q = url.query().map(|q| format!("?{q}")).unwrap_or_default();
        return Ok(Url::parse(&format!("https://www.xiaohongshu.com/discovery/item/{id}{q}")).unwrap());
    }
    if site == Site::Kuaishou && !id.is_empty() && host != "v.kuaishou.com" {
        return Ok(Url::parse(&format!("https://c.kuaishou.com/fw/photo/{id}")).unwrap());
    }
    if site == Site::Weibo && !id.is_empty() {
        return Ok(Url::parse(&format!("https://m.weibo.cn/status/{id}")).unwrap());
    }
    if site == Site::Xiaoyuzhou && !id.is_empty() {
        return Ok(Url::parse(&format!("https://www.xiaoyuzhoufm.com/episode/{id}")).unwrap());
    }
    if site == Site::Ximalaya && !id.is_empty() {
        return Ok(Url::parse(&format!("https://m.ximalaya.com/sound/{id}")).unwrap());
    }
    Ok(secure(url))
}

pub fn normalize_bili(url: &Url) -> Result<Url> {
    if owner(url) != Site::Bilibili || !web_address(url) {
        return Err(EngineError::msg("B 站分享链接跳转到了站外，请检查原始链接。"));
    }
    let re = Regex::new(r"(?i)^/(?:video/)?(BV[0-9a-zA-Z]{10}|av[0-9]+)(?:/|$)").unwrap();
    let Some(cap) = re.captures(url.path()) else {
        return Ok(secure(url));
    };
    let raw_id = &cap[1];
    let id = if raw_id[..2].eq_ignore_ascii_case("bv") {
        format!("BV{}", &raw_id[2..])
    } else {
        format!("av{}", &raw_id[2..])
    };
    let p = query_field(url, "p")
        .parse::<u32>()
        .ok()
        .filter(|&n| n > 0)
        .map(|n| format!("?p={n}"))
        .unwrap_or_default();
    Ok(Url::parse(&format!("https://www.bilibili.com/video/{id}/{p}")).unwrap())
}

pub fn media_url(raw: &str, site: Site) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_string()
    };
    let url = Url::parse(&candidate).ok()?;
    if !is_media(&url, site) {
        return None;
    }
    Some(secure(&url).to_string())
}
