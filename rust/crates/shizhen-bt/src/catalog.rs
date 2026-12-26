use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{MAIN_SEPARATOR, Path};

use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use shizhen_direct::output::{file_title, is_reserved_name, is_symlink, is_video};
use shizhen_direct::{accepts_url, is_loopback_host};
use shizhen_model::{EngineError, MagnetSelection, Result, display};
use url::Url;

use crate::bencode::{BVal, decode_with_raw_info};
use crate::reference::MagnetReference;

pub const MAX_FILES: usize = 10_000;
pub const MAX_METADATA: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct MagnetFile {
    pub index: usize,
    pub path: String,
    pub bytes: i64,
    /// Optional BEP 52 Merkle pieces root for BT v2 files.
    pub pieces_root: Option<[u8; 32]>,
}

impl MagnetFile {
    pub fn is_video(&self) -> bool {
        is_video(Path::new(&self.path))
    }

    pub fn size_display(&self) -> String {
        display::size(self.bytes as f64)
    }
}

#[derive(Debug, Clone)]
pub struct MagnetCatalog {
    pub data: Vec<u8>,
    pub v1: Option<[u8; 20]>,
    pub v2: Option<[u8; 32]>,
    pub is_private: bool,
    pub piece_length: i64,
    /// Concatenated 20-byte SHA-1 piece hashes for BT v1 / hybrid torrents.
    pub pieces_v1: Vec<[u8; 20]>,
    /// Verified BEP 19 HTTP/HTTPS WebSeed URLs (`url-list`).
    pub web_seeds: Vec<String>,
    /// Original torrent `info.name` (needed for BEP 19 multi-file WebSeed path joining).
    pub raw_name: String,
    pub name: String,
    /// Full list of files inside the torrent (including zero-byte files, preserving exact torrent indices).
    pub all_files: Vec<MagnetFile>,
    /// Selectable non-empty files.
    pub files: Vec<MagnetFile>,
    pub bytes: i64,
}

impl MagnetCatalog {
    pub fn load_torrent_file(path: &Path) -> Result<(Self, MagnetReference)> {
        if !path.is_file() || is_symlink(path) {
            return Err(EngineError::msg("找不到有效的 .torrent 种子文件。"));
        }
        let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if len == 0 || len as usize > MAX_METADATA {
            return Err(EngineError::msg("种子文件为空或超过 16 MB 上限。"));
        }
        let raw = fs::read(path)
            .map_err(|_| EngineError::msg("无法读取种子文件，请检查文件权限。"))?;
        let (outer, raw_info) = decode_with_raw_info(&raw)?;
        let info = outer
            .get(b"info")
            .ok_or_else(|| EngineError::msg("种子文件缺少有效的 info 信息。"))?;
        let mut raw_trackers = Vec::new();
        if let Some(single) = outer.get(b"announce").and_then(BVal::as_str) {
            raw_trackers.push(single);
        }
        if let Some(tiers) = outer.get(b"announce-list").and_then(BVal::as_list) {
            for tier in tiers {
                if let Some(urls) = tier.as_list() {
                    for u in urls {
                        if let Some(s) = u.as_str() {
                            raw_trackers.push(s);
                        }
                    }
                }
            }
        }
        let (v1, v2) = compute_info_hashes(info, &raw_info);
        let is_private = info.get(b"private").and_then(BVal::as_i64) == Some(1);
        let raw_name = info.get(b"name").and_then(BVal::as_str);
        let parsed_files = extract_files(info)?;
        let total_size: i64 = parsed_files
            .iter()
            .filter(|f| !f.is_padding)
            .try_fold(0i64, |acc, f| acc.checked_add(f.length))
            .ok_or_else(|| EngineError::msg("种子文件总大小溢出。"))?;
        let reference = MagnetReference::from_torrent(
            v1,
            v2,
            raw_name.as_deref(),
            Some(total_size),
            &raw_trackers,
        );
        if is_private && reference.trackers.is_empty() {
            return Err(EngineError::msg("此私有种子未包含可用的 Tracker 地址。"));
        }
        let catalog = Self::from_metadata(&reference, &raw)?;
        Ok((catalog, reference))
    }

    pub fn from_metadata(source: &MagnetReference, metadata: &[u8]) -> Result<Self> {
        if metadata.is_empty() || metadata.len() > MAX_METADATA {
            return Err(EngineError::msg("磁力文件列表为空或超过 16 MB。"));
        }
        let (outer, raw_info) = decode_with_raw_info(metadata)?;
        let info = outer
            .get(b"info")
            .ok_or_else(|| EngineError::msg("磁力元数据无效。请检查链接是否完整。"))?;

        let (v1, v2) = compute_info_hashes(info, &raw_info);
        source.verify(v1, v2)?;

        let is_private = info.get(b"private").and_then(BVal::as_i64) == Some(1);
        if is_private && source.trackers.is_empty() {
            return Err(EngineError::msg("此种子需要原始 Tracker。请使用包含 Tracker 的完整磁力链接。"));
        }

        let piece_length = info
            .get(b"piece length")
            .and_then(BVal::as_i64)
            .unwrap_or(0);
        if piece_length <= 0 || piece_length > 64 * 1024 * 1024 {
            return Err(EngineError::msg("文件列表过大或分片大小不受支持。"));
        }

        let raw_files = extract_files(info)?;
        if raw_files.is_empty() || raw_files.len() > MAX_FILES {
            return Err(EngineError::msg("文件列表过大或分片大小不受支持。"));
        }

        let mut pieces_v1 = Vec::new();
        if let Some(raw_pieces) = info.get(b"pieces").and_then(BVal::as_bytes) {
            if raw_pieces.len() % 20 != 0 {
                return Err(EngineError::msg("种子分片校验信息长度无效。"));
            }
            for chunk in raw_pieces.chunks_exact(20) {
                let mut h = [0u8; 20];
                h.copy_from_slice(chunk);
                pieces_v1.push(h);
            }
        }

        // Extract & strictly validate optional BEP 19 `url-list` HTTP/HTTPS WebSeeds.
        let mut web_seeds = Vec::new();
        if let Some(ul) = outer.get(b"url-list") {
            let mut raw_urls = Vec::new();
            if let Some(single) = ul.as_str() {
                raw_urls.push(single);
            } else if let Some(list) = ul.as_list() {
                for item in list {
                    if let Some(s) = item.as_str() {
                        raw_urls.push(s);
                    }
                }
            }
            for raw_u in raw_urls {
                if web_seeds.len() >= 8 {
                    break;
                }
                if let Some(clean_u) = valid_web_seed(&raw_u, source.local_only())
                    && !web_seeds.contains(&clean_u)
                {
                    web_seeds.push(clean_u);
                }
            }
        }

        // Rebuild canonical .torrent bytes containing ONLY verified info + accepted trackers + verified web seeds.
        let mut torrent_bytes = Vec::with_capacity(raw_info.len() + 256);
        torrent_bytes.push(b'd');
        if !source.trackers.is_empty() {
            torrent_bytes.extend_from_slice(b"8:announce");
            torrent_bytes.extend_from_slice(&BVal::Bytes(source.trackers[0].as_bytes().to_vec()).encode());
            torrent_bytes.extend_from_slice(b"13:announce-listl");
            for tr in &source.trackers {
                torrent_bytes.push(b'l');
                torrent_bytes.extend_from_slice(&BVal::Bytes(tr.as_bytes().to_vec()).encode());
                torrent_bytes.push(b'e');
            }
            torrent_bytes.push(b'e');
        }
        torrent_bytes.extend_from_slice(b"4:info");
        torrent_bytes.extend_from_slice(&raw_info);
        if !web_seeds.is_empty() {
            torrent_bytes.extend_from_slice(b"8:url-listl");
            for ws in &web_seeds {
                torrent_bytes.extend_from_slice(&BVal::Bytes(ws.as_bytes().to_vec()).encode());
            }
            torrent_bytes.push(b'e');
        }
        torrent_bytes.push(b'e');

        let raw_name = info
            .get(b"name")
            .and_then(BVal::as_str)
            .unwrap_or_else(|| source.title());
        let name = file_title(&raw_name, 120);

        let mut all_files = Vec::with_capacity(raw_files.len());
        let mut files = Vec::with_capacity(raw_files.len());
        let mut names = HashSet::<String>::new();
        let mut dirs = HashSet::<String>::new();
        let mut total_bytes: i64 = 0;

        for (i, entry) in raw_files.into_iter().enumerate() {
            let safe = safe_relative_path(&entry.path)?;
            let lower = safe.to_ascii_lowercase();
            if !names.insert(lower.clone()) || dirs.contains(&lower) || entry.length < 0 {
                return Err(unsafe_name());
            }
            let mut cur = Path::new(&safe).parent();
            while let Some(dir) = cur {
                let d_str = dir.to_string_lossy();
                if d_str.is_empty() {
                    break;
                }
                let dl = d_str.to_ascii_lowercase();
                if names.contains(&dl) {
                    return Err(unsafe_name());
                }
                dirs.insert(dl);
                cur = dir.parent();
            }
            let mf = MagnetFile {
                index: i,
                path: safe,
                bytes: entry.length,
                pieces_root: entry.pieces_root,
            };
            if entry.length > 0 && !entry.is_padding {
                total_bytes = total_bytes
                    .checked_add(entry.length)
                    .ok_or_else(|| EngineError::msg("种子文件总大小溢出。"))?;
                files.push(mf.clone());
            }
            all_files.push(mf);
        }

        if total_bytes <= 0 {
            return Err(EngineError::msg("这条磁力链接没有可下载的非空文件。"));
        }

        Ok(Self {
            data: torrent_bytes,
            v1,
            v2,
            is_private,
            piece_length,
            pieces_v1,
            web_seeds,
            raw_name,
            name,
            all_files,
            files,
            bytes: total_bytes,
        })
    }

    pub fn select(&self, indices: &[usize]) -> Result<Vec<MagnetFile>> {
        if indices.is_empty() || indices.len() > MAX_FILES {
            return Err(EngineError::msg("请先选择要下载的文件。"));
        }
        let wanted: HashSet<usize> = indices.iter().copied().collect();
        let selected: Vec<MagnetFile> = self
            .files
            .iter()
            .filter(|f| wanted.contains(&f.index))
            .cloned()
            .collect();
        if selected.len() != wanted.len() || selected.len() != indices.len() {
            return Err(EngineError::msg("文件选择已失效，请重新获取磁力链接的文件列表。"));
        }
        Ok(selected)
    }

    pub fn choose(&self, indices: &[usize]) -> Result<MagnetSelection> {
        let mut unique = Vec::new();
        let mut seen = HashSet::new();
        for &idx in indices {
            if seen.insert(idx) {
                unique.push(idx);
            }
        }
        let selected = self.select(&unique)?;
        Ok(MagnetSelection {
            indices: selected.into_iter().map(|f| f.index).collect(),
        })
    }
}

fn compute_info_hashes(info: &BVal, raw_info: &[u8]) -> (Option<[u8; 20]>, Option<[u8; 32]>) {
    let has_v1 = info.get(b"pieces").is_some();
    let has_v2 = info.get(b"meta version").and_then(BVal::as_i64) == Some(2)
        || info.get(b"file tree").is_some();
    let v1 = if has_v1 || !has_v2 {
        let digest: [u8; 20] = Sha1::digest(raw_info).into();
        Some(digest)
    } else {
        None
    };
    let v2 = if has_v2 {
        let digest: [u8; 32] = Sha256::digest(raw_info).into();
        Some(digest)
    } else {
        None
    };
    (v1, v2)
}

struct RawFileEntry {
    path: String,
    length: i64,
    is_padding: bool,
    pieces_root: Option<[u8; 32]>,
}

fn extract_files(info: &BVal) -> Result<Vec<RawFileEntry>> {
    if let Some(files) = info.get(b"files").and_then(BVal::as_list) {
        let mut out = Vec::with_capacity(files.len());
        for entry in files {
            let len = entry
                .get(b"length")
                .and_then(BVal::as_i64)
                .ok_or_else(|| EngineError::msg("种子文件条目缺少长度。"))?;
            let path_parts = entry
                .get(b"path")
                .and_then(BVal::as_list)
                .ok_or_else(|| EngineError::msg("种子文件条目缺少路径。"))?;
            let segs: Vec<String> = path_parts
                .iter()
                .map(|p| {
                    p.as_str()
                        .ok_or_else(|| EngineError::msg("种子文件路径格式无效。"))
                })
                .collect::<Result<Vec<_>>>()?;
            let is_padding = entry
                .get(b"attr")
                .and_then(BVal::as_str)
                .is_some_and(|a| a.contains('p'));
            out.push(RawFileEntry {
                path: segs.join("/"),
                length: len,
                is_padding,
                pieces_root: None,
            });
        }
        return Ok(out);
    }
    if let Some(len) = info.get(b"length").and_then(BVal::as_i64) {
        let name = info
            .get(b"name")
            .and_then(BVal::as_str)
            .ok_or_else(|| EngineError::msg("种子缺少文件名。"))?;
        return Ok(vec![RawFileEntry {
            path: name,
            length: len,
            is_padding: false,
            pieces_root: None,
        }]);
    }
    if let Some(tree) = info.get(b"file tree").and_then(BVal::as_dict) {
        let mut out = Vec::new();
        walk_v2_tree(tree, &mut Vec::new(), &mut out)?;
        return Ok(out);
    }
    Err(EngineError::msg("种子元数据不包含有效的文件列表。"))
}

fn walk_v2_tree(
    node: &BTreeMap<Vec<u8>, BVal>,
    prefix: &mut Vec<String>,
    out: &mut Vec<RawFileEntry>,
) -> Result<()> {
    for (k, v) in node {
        let Some(sub) = v.as_dict() else {
            return Err(EngineError::msg("BT v2 文件树格式无效。"));
        };
        if k.is_empty() {
            let len = sub
                .get(&b"length"[..])
                .and_then(BVal::as_i64)
                .ok_or_else(|| EngineError::msg("BT v2 文件条目缺少长度。"))?;
            let pieces_root = sub
                .get(&b"pieces root"[..])
                .and_then(BVal::as_bytes)
                .and_then(|b| <[u8; 32]>::try_from(b).ok());
            out.push(RawFileEntry {
                path: prefix.join("/"),
                length: len,
                is_padding: false,
                pieces_root,
            });
        } else {
            prefix.push(String::from_utf8_lossy(k).into_owned());
            walk_v2_tree(sub, prefix, out)?;
            prefix.pop();
        }
    }
    Ok(())
}

fn unsafe_name() -> EngineError {
    EngineError::msg("文件列表包含不安全、重复或不适用于 Windows 的路径，已停止。")
}

pub fn safe_relative_path(path: &str) -> Result<String> {
    if path.trim().is_empty()
        || path.len() > 3000
        || Path::new(path).is_absolute()
        || path.starts_with('/')
        || path.starts_with('\\')
    {
        return Err(unsafe_name());
    }
    let segments: Vec<&str> = path.split(['\\', '/']).collect();
    if segments.len() > 48 {
        return Err(unsafe_name());
    }
    for &seg in &segments {
        if seg.is_empty()
            || seg.len() > 240
            || seg == "."
            || seg == ".."
            || seg.ends_with('.')
            || seg.ends_with(' ')
            || seg.chars().any(is_invalid_filename_char)
            || display::clean(seg, 240) != seg
            || is_reserved_name(seg)
            || seg.eq_ignore_ascii_case("desktop.ini")
            || seg.to_ascii_lowercase().ends_with(".!mt")
        {
            return Err(unsafe_name());
        }
    }
    Ok(segments.join(&MAIN_SEPARATOR.to_string()))
}

fn is_invalid_filename_char(c: char) -> bool {
    c < '\x20' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn valid_web_seed(raw: &str, allow_loopback: bool) -> Option<String> {
    let s = raw.trim();
    if s.len() < 10 || s.len() > 2048 || s.chars().any(char::is_control) {
        return None;
    }
    let u = Url::parse(s).ok()?;
    if !matches!(u.scheme(), "http" | "https")
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
    {
        return None;
    }
    if is_loopback_host(&u) {
        if !allow_loopback {
            return None;
        }
    } else {
        let origin = Url::parse("http://example.org/").unwrap();
        if !accepts_url(&origin, &u) {
            return None;
        }
    }
    Some(u.to_string())
}
