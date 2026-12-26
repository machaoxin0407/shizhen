use shizhen_direct::accepts_url;
use shizhen_model::{EngineError, Result, display};
use url::Url;

pub const INVALID_MAGNET_MSG: &str = "磁力链接无效。请复制完整的 magnet:?xt=urn:btih:… 或 btmh 链接。";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MagnetReference {
    pub v1: Option<[u8; 20]>,
    pub v2: Option<[u8; 32]>,
    pub name: Option<String>,
    pub size: Option<i64>,
    pub trackers: Vec<String>,
    pub url: String,
}

impl MagnetReference {
    pub fn starts(text: &str) -> bool {
        text.len() >= 7 && text.as_bytes()[..7].eq_ignore_ascii_case(b"magnet:")
    }

    pub fn key(&self) -> String {
        if let Some(v1) = self.v1 {
            hex::encode_upper(v1)
        } else if let Some(v2) = self.v2 {
            hex::encode_upper(v2)
        } else {
            String::new()
        }
    }

    pub fn version(&self) -> &'static str {
        match (self.v1.is_some(), self.v2.is_some()) {
            (true, true) => "BT v1 + v2",
            (true, false) => "BT v1",
            (false, true) => "BT v2",
            (false, false) => "BT",
        }
    }

    pub fn title(&self) -> String {
        match self.name.as_deref() {
            Some(n) if !n.trim().is_empty() => n.to_string(),
            _ => {
                let k = self.key();
                format!("磁力任务 {}", &k[..k.len().min(12)])
            }
        }
    }

    pub fn local_only(&self) -> bool {
        !self.trackers.is_empty() && self.trackers.iter().all(|t| is_loopback_tracker(t))
    }

    pub fn discovery(&self) -> String {
        if self.local_only() {
            "本机 Tracker".to_string()
        } else if self.trackers.is_empty() {
            "DHT".to_string()
        } else {
            format!("{} 个 Tracker + DHT", self.trackers.len())
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        Self::try_parse(raw).ok_or_else(|| EngineError::msg(INVALID_MAGNET_MSG))
    }

    fn build(
        v1: Option<[u8; 20]>,
        v2: Option<[u8; 32]>,
        name: Option<String>,
        size: Option<i64>,
        trackers: Vec<String>,
    ) -> Self {
        let mut parts = Vec::new();
        if let Some(h) = v1 {
            parts.push(format!("xt=urn:btih:{}", hex::encode_upper(h)));
        }
        if let Some(h) = v2 {
            parts.push(format!("xt=urn:btmh:1220{}", hex::encode_upper(h)));
        }
        if let Some(n) = name.as_deref()
            && !n.trim().is_empty()
        {
            parts.push(format!("dn={}", percent_encode_component(n)));
        }
        if let Some(sz) = size
            && sz > 0
        {
            parts.push(format!("xl={sz}"));
        }
        for tr in &trackers {
            parts.push(format!("tr={}", percent_encode_component(tr)));
        }
        let url = format!("magnet:?{}", parts.join("&"));
        Self {
            v1,
            v2,
            name,
            size,
            trackers,
            url,
        }
    }

    pub fn try_parse(raw: &str) -> Option<Self> {
        if raw.len() <= 8
            || raw.len() > 32768
            || !raw.as_bytes()[..8].eq_ignore_ascii_case(b"magnet:?")
            || raw.chars().any(char::is_control)
        {
            return None;
        }
        let mut v1: Option<[u8; 20]> = None;
        let mut v2: Option<[u8; 32]> = None;
        let mut name: Option<String> = None;
        let mut size: Option<i64> = None;
        let mut trackers: Vec<String> = Vec::new();
        let mut explicit_supported_trackers = false;

        let query_part = raw[8..].split('#').next().unwrap_or("");
        let query = query_part
            .replace("&amp;", "&")
            .replace("&AMP;", "&");
        for part in query.split('&').filter(|s| !s.is_empty()) {
            let eq = part.find('=')?;
            if eq == 0 {
                continue;
            }
            let key = part[..eq].to_ascii_lowercase();
            let val = percent_decode_form(&part[eq + 1..]);
            if key == "xt" && val.len() > 9 && val.as_bytes()[..9].eq_ignore_ascii_case(b"urn:btih:") {
                let hash_str = &val[9..];
                let parsed = if hash_str.len() == 32 {
                    decode_base32_20(hash_str)?
                } else if hash_str.len() == 40 && hash_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                    let bytes = hex::decode(hash_str).ok()?;
                    bytes.try_into().ok()?
                } else {
                    return None;
                };
                if v1.is_some_and(|existing| existing != parsed) {
                    return None;
                }
                v1 = Some(parsed);
            } else if key == "xt"
                && val.len() > 9
                && val.as_bytes()[..9].eq_ignore_ascii_case(b"urn:btmh:")
            {
                let hash_str = &val[9..];
                if hash_str.len() != 68
                    || !hash_str.starts_with("1220")
                    || !hash_str.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return None;
                }
                let bytes = hex::decode(&hash_str[4..]).ok()?;
                let parsed: [u8; 32] = bytes.try_into().ok()?;
                if v2.is_some_and(|existing| existing != parsed) {
                    return None;
                }
                v2 = Some(parsed);
            } else if key == "dn" && name.is_none() {
                let cleaned = display::clean(&val, 200);
                if !cleaned.is_empty() {
                    name = Some(cleaned);
                }
            } else if key == "xl"
                && let Ok(length) = val.parse::<i64>()
                && length > 0
            {
                size = Some(length);
            } else if key == "tr" && !val.trim().is_empty() {
                // Ignore unsupported tracker schemes such as WebTorrent `ws://` / `wss://`
                // so public magnets gracefully fall back to DHT, while still rejecting
                // magnets whose only HTTP/HTTPS/UDP trackers fail SSRF validation.
                let is_unsupported_scheme = Url::parse(val.trim())
                    .ok()
                    .is_some_and(|u| !matches!(u.scheme(), "http" | "https" | "udp"));
                if !is_unsupported_scheme {
                    explicit_supported_trackers = true;
                }
                if trackers.len() < 48
                    && let Some(clean_tr) = valid_tracker(&val)
                    && !trackers.contains(&clean_tr)
                {
                    trackers.push(clean_tr);
                }
            }
        }
        if (v1.is_none() && v2.is_none()) || (explicit_supported_trackers && trackers.is_empty()) {
            return None;
        }
        let any_loop = trackers.iter().any(|t| is_loopback_tracker(t));
        let any_pub = trackers.iter().any(|t| !is_loopback_tracker(t));
        if any_loop && any_pub {
            return None;
        }
        let built = Self::build(v1, v2, name, size, trackers);
        if built.url.len() <= 32768 {
            Some(built)
        } else {
            None
        }
    }

    pub fn supplement(&self, other: &Self) -> Self {
        if self.key() != other.key()
            || self.url == other.url
            || (self.v2.is_some() && other.v2.is_some() && self.v2 != other.v2)
            || (!self.trackers.is_empty()
                && !other.trackers.is_empty()
                && self.local_only() != other.local_only())
        {
            return self.clone();
        }
        let mut trackers = self.trackers.clone();
        for t in &other.trackers {
            if trackers.len() >= 48 {
                break;
            }
            if !trackers.contains(t) {
                trackers.push(t.clone());
            }
        }
        let combined = Self::build(
            self.v1,
            self.v2.or(other.v2),
            self.name.clone().or_else(|| other.name.clone()),
            self.size.or(other.size),
            trackers,
        );
        if combined.url.len() <= 32768 && combined.url != self.url {
            combined
        } else {
            self.clone()
        }
    }

    pub fn from_torrent(
        v1: Option<[u8; 20]>,
        v2: Option<[u8; 32]>,
        name: Option<&str>,
        size: Option<i64>,
        raw_trackers: &[String],
    ) -> Self {
        let mut trackers = Vec::new();
        for raw in raw_trackers {
            if trackers.len() >= 48 {
                break;
            }
            if !raw.trim().is_empty()
                && let Some(clean) = valid_tracker(raw)
                && !trackers.contains(&clean)
            {
                trackers.push(clean);
            }
        }
        let any_loop = trackers.iter().any(|t| is_loopback_tracker(t));
        let any_pub = trackers.iter().any(|t| !is_loopback_tracker(t));
        if any_loop && any_pub {
            trackers.retain(|t| !is_loopback_tracker(t));
        }
        let clean_name = name
            .map(|n| display::clean(n, 200))
            .filter(|n| !n.is_empty());
        let valid_size = size.filter(|&s| s > 0);
        let built = Self::build(v1, v2, clean_name.clone(), valid_size, trackers.clone());
        if built.url.len() > 32768 {
            Self::build(
                v1,
                v2,
                clean_name,
                valid_size,
                trackers.into_iter().take(12).collect(),
            )
        } else {
            built
        }
    }

    pub fn verify(&self, actual_v1: Option<[u8; 20]>, actual_v2: Option<[u8; 32]>) -> Result<()> {
        if (self.v1.is_some() && self.v1 != actual_v1)
            || (self.v2.is_some() && self.v2 != actual_v2)
        {
            return Err(EngineError::msg("收到的文件列表与磁力链接不匹配，已停止。"));
        }
        Ok(())
    }
}

pub fn valid_tracker(raw: &str) -> Option<String> {
    if raw.len() < 8
        || raw.len() > 2048
        || raw.chars().any(char::is_control)
        || raw.contains('\\')
    {
        return None;
    }
    let u = Url::parse(raw).ok()?;
    let scheme = u.scheme();
    if !matches!(scheme, "http" | "https" | "udp")
        || u.host_str().unwrap_or("").is_empty()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
    {
        return None;
    }
    let port = u.port_or_known_default().or_else(|| u.port())?;
    if port == 0 {
        return None;
    }
    if is_loopback_url(&u) {
        if port < 1024 || u.path() != "/announce" {
            return None;
        }
    } else {
        let http_u = if scheme == "udp" {
            Url::parse(&format!("http{}", &u.as_str()[3..])).ok()?
        } else {
            u.clone()
        };
        let pub_origin = Url::parse("http://example.org/").unwrap();
        if !accepts_url(&pub_origin, &http_u) {
            return None;
        }
    }
    Some(u.to_string())
}

fn is_loopback_url(u: &Url) -> bool {
    match u.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(d)) => {
            let trimmed = d.trim_start_matches('[').trim_end_matches(']');
            trimmed.eq_ignore_ascii_case("localhost")
                || trimmed
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }
        None => false,
    }
}

pub(crate) fn is_loopback_tracker(raw: &str) -> bool {
    Url::parse(raw).map(|u| is_loopback_url(&u)).unwrap_or(false)
}

fn decode_base32_20(s: &str) -> Option<[u8; 20]> {
    let mut bits: u64 = 0;
    let mut bit_count: u32 = 0;
    let mut out = Vec::with_capacity(20);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => (b - b'A') as u64,
            b'a'..=b'z' => (b - b'a') as u64,
            b'2'..=b'7' => (b - b'2' + 26) as u64,
            _ => return None,
        };
        bits = (bits << 5) | v;
        bit_count += 5;
        if bit_count >= 8 {
            bit_count -= 8;
            out.push(((bits >> bit_count) & 0xff) as u8);
        }
    }
    out.try_into().ok()
}

fn percent_decode_form(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_wss_webtorrent_trackers_while_keeping_ssrf_guard() {
        let wss_only = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=wss%3A%2F%2Ftracker.webtorrent.dev";
        let parsed = MagnetReference::try_parse(wss_only).expect("wss-only magnet should fall back to DHT");
        assert!(parsed.trackers.is_empty());

        let ssrf_only = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=http%3A%2F%2F169.254.169.254%2Fannounce";
        assert!(MagnetReference::try_parse(ssrf_only).is_none());

        let mixed = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=http%3A%2F%2F127.0.0.1%3A9000%2Fannounce&tr=https%3A%2F%2Ftracker.example.org%2Fannounce";
        assert!(MagnetReference::try_parse(mixed).is_none());
    }
}
