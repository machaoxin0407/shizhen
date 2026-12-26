use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use shizhen_model::{EngineError, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use url::Url;

use crate::bencode::{self, BVal};
use crate::catalog::MAX_METADATA;
use crate::tracker::parse_compact_peers_v4;

const BT_PROTO: &[u8] = b"\x13BitTorrent protocol";
pub const BLOCK_SIZE: usize = 16 * 1024;
pub const EXT_UT_METADATA: u8 = 1;
pub const EXT_UT_PEX: u8 = 2;

#[derive(Debug)]
pub enum PeerMsg {
    KeepAlive,
    Choke,
    Unchoke,
    Have(u32),
    Bitfield(Vec<u8>),
    Piece { index: u32, begin: u32, data: Vec<u8> },
    Extended { ext_id: u8, payload: Vec<u8> },
    Hashes {
        root: [u8; 32],
        base_layer: u32,
        index: u32,
        length: u32,
        proof_layers: u32,
        hashes: Vec<[u8; 32]>,
    },
    HashReject {
        root: [u8; 32],
    },
    Other,
}

pub struct PeerConn {
    stream: TcpStream,
    pub remote_ut_metadata: Option<u8>,
    pub remote_ut_pex: Option<u8>,
    pub metadata_size: Option<usize>,
    pub bitfield: Vec<bool>,
    pub choked: bool,
}

impl PeerConn {
    pub async fn connect(
        addr: SocketAddr,
        info_hash: [u8; 20],
        peer_id: [u8; 20],
        piece_count: usize,
        proxy_url: Option<&str>,
    ) -> Result<Self> {
        let mut stream = connect_tcp_maybe_proxy(addr, proxy_url).await?;
        let _ = stream.set_nodelay(true);

        // Send BEP 3 + BEP 10 handshake
        let mut hs = [0u8; 68];
        hs[0..20].copy_from_slice(BT_PROTO);
        hs[25] = 0x10; // BEP 10 extension protocol
        hs[28..48].copy_from_slice(&info_hash);
        hs[48..68].copy_from_slice(&peer_id);
        timeout(Duration::from_secs(6), stream.write_all(&hs))
            .await
            .map_err(|_| EngineError::msg("握手超时"))?
            .map_err(|_| EngineError::msg("握手发送失败"))?;

        let mut reply = [0u8; 68];
        timeout(Duration::from_secs(8), stream.read_exact(&mut reply))
            .await
            .map_err(|_| EngineError::msg("节点握手超时"))?
            .map_err(|_| EngineError::msg("节点关闭连接"))?;
        if &reply[0..20] != BT_PROTO || reply[28..48] != info_hash {
            return Err(EngineError::msg("节点协议或校验和不匹配"));
        }

        let mut conn = Self {
            stream,
            remote_ut_metadata: None,
            remote_ut_pex: None,
            metadata_size: None,
            bitfield: vec![false; piece_count],
            choked: true,
        };

        // If peer supports BEP 10, send our extended handshake immediately
        if (reply[25] & 0x10) != 0 {
            let mut m = BTreeMap::new();
            m.insert(b"ut_metadata".to_vec(), BVal::Int(EXT_UT_METADATA as i64));
            m.insert(b"ut_pex".to_vec(), BVal::Int(EXT_UT_PEX as i64));
            let mut d = BTreeMap::new();
            d.insert(b"m".to_vec(), BVal::Dict(m));
            d.insert(b"v".to_vec(), BVal::Bytes(b"Shizhen 2.0".to_vec()));
            conn.send_extended(0, &BVal::Dict(d).encode()).await?;
        }
        Ok(conn)
    }

    pub async fn send_msg(&mut self, msg_id: u8, payload: &[u8]) -> Result<()> {
        let len = (1 + payload.len()) as u32;
        let mut buf = Vec::with_capacity(5 + payload.len());
        buf.extend_from_slice(&len.to_be_bytes());
        buf.push(msg_id);
        buf.extend_from_slice(payload);
        timeout(Duration::from_secs(8), self.stream.write_all(&buf))
            .await
            .map_err(|_| EngineError::msg("发送消息超时"))?
            .map_err(|_| EngineError::msg("发送消息失败"))?;
        Ok(())
    }

    pub async fn send_extended(&mut self, ext_id: u8, payload: &[u8]) -> Result<()> {
        let mut full = Vec::with_capacity(1 + payload.len());
        full.push(ext_id);
        full.extend_from_slice(payload);
        self.send_msg(20, &full).await
    }

    pub async fn send_interested(&mut self) -> Result<()> {
        self.send_msg(2, &[]).await
    }

    pub async fn send_request(&mut self, piece: u32, begin: u32, length: u32) -> Result<()> {
        let mut p = [0u8; 12];
        p[0..4].copy_from_slice(&piece.to_be_bytes());
        p[4..8].copy_from_slice(&begin.to_be_bytes());
        p[8..12].copy_from_slice(&length.to_be_bytes());
        self.send_msg(6, &p).await
    }

    pub async fn send_cancel(&mut self, piece: u32, begin: u32, length: u32) -> Result<()> {
        let mut p = [0u8; 12];
        p[0..4].copy_from_slice(&piece.to_be_bytes());
        p[4..8].copy_from_slice(&begin.to_be_bytes());
        p[8..12].copy_from_slice(&length.to_be_bytes());
        self.send_msg(8, &p).await
    }

    pub async fn send_hash_request(
        &mut self,
        root: [u8; 32],
        base_layer: u32,
        index: u32,
        length: u32,
        proof_layers: u32,
    ) -> Result<()> {
        let mut p = [0u8; 48];
        p[0..32].copy_from_slice(&root);
        p[32..36].copy_from_slice(&base_layer.to_be_bytes());
        p[36..40].copy_from_slice(&index.to_be_bytes());
        p[40..44].copy_from_slice(&length.to_be_bytes());
        p[44..48].copy_from_slice(&proof_layers.to_be_bytes());
        self.send_msg(21, &p).await
    }

    pub async fn read_msg(&mut self, read_timeout: Duration) -> Result<PeerMsg> {
        let mut len_buf = [0u8; 4];
        timeout(read_timeout, self.stream.read_exact(&mut len_buf))
            .await
            .map_err(|_| EngineError::msg("读取节点消息超时"))?
            .map_err(|_| EngineError::msg("节点断开连接"))?;
        let size = u32::from_be_bytes(len_buf) as usize;
        if size == 0 {
            return Ok(PeerMsg::KeepAlive);
        }
        if size > 128 * 1024 {
            return Err(EngineError::msg("节点消息过大"));
        }
        let mut body = vec![0u8; size];
        timeout(read_timeout, self.stream.read_exact(&mut body))
            .await
            .map_err(|_| EngineError::msg("读取节点消息体超时"))?
            .map_err(|_| EngineError::msg("节点断开连接"))?;

        match body[0] {
            0 => {
                self.choked = true;
                Ok(PeerMsg::Choke)
            }
            1 => {
                self.choked = false;
                Ok(PeerMsg::Unchoke)
            }
            4 if size == 5 => {
                let idx = u32::from_be_bytes([body[1], body[2], body[3], body[4]]);
                if (idx as usize) < self.bitfield.len() {
                    self.bitfield[idx as usize] = true;
                }
                Ok(PeerMsg::Have(idx))
            }
            5 => {
                let raw = body[1..].to_vec();
                for i in 0..self.bitfield.len() {
                    let byte = raw.get(i / 8).copied().unwrap_or(0);
                    let mask = 0x80 >> (i % 8);
                    self.bitfield[i] = (byte & mask) != 0;
                }
                Ok(PeerMsg::Bitfield(raw))
            }
            7 if size >= 9 => {
                let index = u32::from_be_bytes([body[1], body[2], body[3], body[4]]);
                let begin = u32::from_be_bytes([body[5], body[6], body[7], body[8]]);
                Ok(PeerMsg::Piece {
                    index,
                    begin,
                    data: body[9..].to_vec(),
                })
            }
            20 if size >= 2 => {
                let ext_id = body[1];
                let payload = body[2..].to_vec();
                if ext_id == 0
                    && let Ok(dict) = bencode::decode(&payload)
                {
                    if let Some(m) = dict.get(b"m") {
                        if let Some(id) = m.get(b"ut_metadata").and_then(BVal::as_i64)
                            && (1..=255).contains(&id)
                        {
                            self.remote_ut_metadata = Some(id as u8);
                        }
                        if let Some(id) = m.get(b"ut_pex").and_then(BVal::as_i64)
                            && (1..=255).contains(&id)
                        {
                            self.remote_ut_pex = Some(id as u8);
                        }
                    }
                    if let Some(ms) = dict.get(b"metadata_size").and_then(BVal::as_i64)
                        && ms > 0
                        && (ms as usize) <= MAX_METADATA
                    {
                        self.metadata_size = Some(ms as usize);
                    }
                }
                Ok(PeerMsg::Extended { ext_id, payload })
            }
            22 if size >= 49 && (size - 49) % 32 == 0 => {
                let mut root = [0u8; 32];
                root.copy_from_slice(&body[1..33]);
                let base_layer = u32::from_be_bytes([body[33], body[34], body[35], body[36]]);
                let index = u32::from_be_bytes([body[37], body[38], body[39], body[40]]);
                let length = u32::from_be_bytes([body[41], body[42], body[43], body[44]]);
                let proof_layers = u32::from_be_bytes([body[45], body[46], body[47], body[48]]);
                let mut hashes = Vec::new();
                for chunk in body[49..].chunks_exact(32) {
                    let mut h = [0u8; 32];
                    h.copy_from_slice(chunk);
                    hashes.push(h);
                }
                Ok(PeerMsg::Hashes {
                    root,
                    base_layer,
                    index,
                    length,
                    proof_layers,
                    hashes,
                })
            }
            23 if size >= 33 => {
                let mut root = [0u8; 32];
                root.copy_from_slice(&body[1..33]);
                Ok(PeerMsg::HashReject { root })
            }
            _ => Ok(PeerMsg::Other),
        }
    }

    pub fn has_piece(&self, piece: usize) -> bool {
        self.bitfield.get(piece).copied().unwrap_or(false)
    }
}

/// Extract IPv4 peers from a BEP 11 `ut_pex` extended message.
pub fn parse_pex_peers(payload: &[u8]) -> Vec<SocketAddr> {
    let Ok(val) = bencode::decode(payload) else {
        return vec![];
    };
    val.get(b"added")
        .and_then(BVal::as_bytes)
        .map(parse_compact_peers_v4)
        .unwrap_or_default()
}

/// Fetch raw BEP 9 `info` dictionary bytes from a single peer.
pub async fn fetch_metadata_from_peer(
    addr: SocketAddr,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    proxy_url: Option<&str>,
) -> Result<Vec<u8>> {
    let mut conn = PeerConn::connect(addr, info_hash, peer_id, 0, proxy_url).await?;

    // Wait for remote extended handshake with ut_metadata + metadata_size
    for _ in 0..16 {
        if conn.remote_ut_metadata.is_some() && conn.metadata_size.is_some() {
            break;
        }
        let _ = conn.read_msg(Duration::from_secs(6)).await?;
    }
    let remote_id = conn
        .remote_ut_metadata
        .ok_or_else(|| EngineError::msg("节点不支持元数据交换"))?;
    let total_size = conn
        .metadata_size
        .ok_or_else(|| EngineError::msg("节点未提供元数据大小"))?;
    if total_size == 0 || total_size > MAX_METADATA {
        return Err(EngineError::msg("元数据大小超出限制"));
    }

    let piece_count = total_size.div_ceil(BLOCK_SIZE);
    let mut pieces: Vec<Option<Vec<u8>>> = vec![None; piece_count];
    let mut received = 0usize;

    // Request metadata pieces in batches of 4
    let mut next_req = 0usize;
    while received < piece_count {
        while next_req < piece_count && next_req < received + 4 {
            let mut req = BTreeMap::new();
            req.insert(b"msg_type".to_vec(), BVal::Int(0));
            req.insert(b"piece".to_vec(), BVal::Int(next_req as i64));
            conn.send_extended(remote_id, &BVal::Dict(req).encode()).await?;
            next_req += 1;
        }
        match conn.read_msg(Duration::from_secs(10)).await? {
            PeerMsg::Extended {
                ext_id: EXT_UT_METADATA,
                payload,
            } => {
                let (header, offset) = bencode::decode_prefix(&payload)?;
                let msg_type = header.get(b"msg_type").and_then(BVal::as_i64).unwrap_or(-1);
                let idx = header.get(b"piece").and_then(BVal::as_i64).unwrap_or(-1);
                if msg_type == 2 {
                    return Err(EngineError::msg("节点拒绝提供元数据"));
                }
                if msg_type == 1 && idx >= 0 && (idx as usize) < piece_count {
                    let i = idx as usize;
                    let expected_len = if i + 1 == piece_count {
                        total_size - i * BLOCK_SIZE
                    } else {
                        BLOCK_SIZE
                    };
                    let slice = &payload[offset..];
                    if slice.len() == expected_len && pieces[i].is_none() {
                        pieces[i] = Some(slice.to_vec());
                        received += 1;
                    }
                }
            }
            _ => continue,
        }
    }

    let mut out = Vec::with_capacity(total_size);
    for p in pieces {
        out.extend_from_slice(&p.ok_or_else(|| EngineError::msg("元数据不完整"))?);
    }
    Ok(out)
}

/// Connect to a BT peer directly, or tunnel through the configured HTTP CONNECT / SOCKS5 proxy.
/// Loopback peers (local test swarms) always connect directly.
pub(crate) async fn connect_tcp_maybe_proxy(
    addr: SocketAddr,
    proxy_url: Option<&str>,
) -> Result<TcpStream> {
    let clean_proxy = proxy_url.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw_proxy) = clean_proxy else {
        return connect_direct(addr).await;
    };
    if addr.ip().is_loopback() {
        return connect_direct(addr).await;
    }
    connect_via_proxy_unchecked(addr, raw_proxy).await
}

async fn connect_direct(addr: SocketAddr) -> Result<TcpStream> {
    timeout(Duration::from_secs(6), TcpStream::connect(addr))
        .await
        .map_err(|_| EngineError::msg("连接节点超时"))?
        .map_err(|_| EngineError::msg("无法连接节点"))
}

async fn connect_via_proxy_unchecked(addr: SocketAddr, raw_proxy: &str) -> Result<TcpStream> {
    let u = Url::parse(raw_proxy).map_err(|_| EngineError::msg("代理地址格式无效"))?;
    let host = u
        .host_str()
        .ok_or_else(|| EngineError::msg("代理地址缺少主机名"))?;
    let port = u
        .port_or_known_default()
        .ok_or_else(|| EngineError::msg("代理地址缺少端口"))?;
    let scheme = u.scheme().to_ascii_lowercase();
    let user = percent_decode_str(u.username());
    let pass = u.password().map(percent_decode_str);

    let mut stream = timeout(Duration::from_secs(8), TcpStream::connect((host, port)))
        .await
        .map_err(|_| EngineError::msg("连接代理超时"))?
        .map_err(|_| EngineError::msg("无法连接代理服务器"))?;

    match scheme.as_str() {
        "socks5" | "socks5h" => {
            let has_auth = !user.is_empty() || pass.is_some();
            if has_auth {
                timeout(Duration::from_secs(6), stream.write_all(&[0x05, 0x02, 0x00, 0x02]))
                    .await
                    .map_err(|_| EngineError::msg("SOCKS5 代理握手超时"))?
                    .map_err(|_| EngineError::msg("SOCKS5 代理写入失败"))?;
            } else {
                timeout(Duration::from_secs(6), stream.write_all(&[0x05, 0x01, 0x00]))
                    .await
                    .map_err(|_| EngineError::msg("SOCKS5 代理握手超时"))?
                    .map_err(|_| EngineError::msg("SOCKS5 代理写入失败"))?;
            }
            let mut choice = [0u8; 2];
            timeout(Duration::from_secs(6), stream.read_exact(&mut choice))
                .await
                .map_err(|_| EngineError::msg("SOCKS5 代理响应超时"))?
                .map_err(|_| EngineError::msg("SOCKS5 代理关闭连接"))?;
            if choice[0] != 0x05 {
                return Err(EngineError::msg("SOCKS5 代理协议无效"));
            }
            match choice[1] {
                0x00 => {}
                0x02 if has_auth => {
                    let ub = user.as_bytes();
                    let pb = pass.as_deref().unwrap_or("").as_bytes();
                    if ub.len() > 255 || pb.len() > 255 {
                        return Err(EngineError::msg("SOCKS5 代理认证信息过长"));
                    }
                    let mut auth = Vec::with_capacity(3 + ub.len() + pb.len());
                    auth.push(0x01);
                    auth.push(ub.len() as u8);
                    auth.extend_from_slice(ub);
                    auth.push(pb.len() as u8);
                    auth.extend_from_slice(pb);
                    timeout(Duration::from_secs(6), stream.write_all(&auth))
                        .await
                        .map_err(|_| EngineError::msg("SOCKS5 认证发送超时"))?
                        .map_err(|_| EngineError::msg("SOCKS5 认证发送失败"))?;
                    let mut auth_rep = [0u8; 2];
                    timeout(Duration::from_secs(6), stream.read_exact(&mut auth_rep))
                        .await
                        .map_err(|_| EngineError::msg("SOCKS5 认证响应超时"))?
                        .map_err(|_| EngineError::msg("SOCKS5 认证连接关闭"))?;
                    if auth_rep[1] != 0x00 {
                        return Err(EngineError::msg("SOCKS5 代理认证失败"));
                    }
                }
                _ => return Err(EngineError::msg("SOCKS5 代理不支持当前认证方式")),
            }

            let mut req = Vec::with_capacity(22);
            req.extend_from_slice(&[0x05, 0x01, 0x00]);
            match addr.ip() {
                IpAddr::V4(ip) => {
                    req.push(0x01);
                    req.extend_from_slice(&ip.octets());
                }
                IpAddr::V6(ip) => {
                    req.push(0x04);
                    req.extend_from_slice(&ip.octets());
                }
            }
            req.extend_from_slice(&addr.port().to_be_bytes());
            timeout(Duration::from_secs(8), stream.write_all(&req))
                .await
                .map_err(|_| EngineError::msg("SOCKS5 连接节点超时"))?
                .map_err(|_| EngineError::msg("SOCKS5 连接节点失败"))?;

            let mut head = [0u8; 4];
            timeout(Duration::from_secs(8), stream.read_exact(&mut head))
                .await
                .map_err(|_| EngineError::msg("SOCKS5 节点隧道响应超时"))?
                .map_err(|_| EngineError::msg("SOCKS5 代理关闭连接"))?;
            if head[0] != 0x05 || head[1] != 0x00 {
                return Err(EngineError::msg("SOCKS5 代理无法连接到该节点"));
            }
            let skip = match head[3] {
                0x01 => 4 + 2,
                0x04 => 16 + 2,
                0x03 => {
                    let mut len = [0u8; 1];
                    timeout(Duration::from_secs(4), stream.read_exact(&mut len))
                        .await
                        .map_err(|_| EngineError::msg("SOCKS5 响应超时"))?
                        .map_err(|_| EngineError::msg("SOCKS5 响应读取失败"))?;
                    len[0] as usize + 2
                }
                _ => return Err(EngineError::msg("SOCKS5 响应地址类型无效")),
            };
            let mut tail = vec![0u8; skip];
            timeout(Duration::from_secs(4), stream.read_exact(&mut tail))
                .await
                .map_err(|_| EngineError::msg("SOCKS5 响应超时"))?
                .map_err(|_| EngineError::msg("SOCKS5 响应读取失败"))?;
            Ok(stream)
        }
        "http" | "https" => {
            let target = match addr.ip() {
                IpAddr::V4(ip) => format!("{ip}:{}", addr.port()),
                IpAddr::V6(ip) => format!("[{ip}]:{}", addr.port()),
            };
            let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
            if !user.is_empty() || pass.is_some() {
                let cred = format!("{user}:{}", pass.as_deref().unwrap_or(""));
                req.push_str(&format!(
                    "Proxy-Authorization: Basic {}\r\n",
                    encode_base64(cred.as_bytes())
                ));
            }
            req.push_str("\r\n");
            timeout(Duration::from_secs(8), stream.write_all(req.as_bytes()))
                .await
                .map_err(|_| EngineError::msg("HTTP 代理发送超时"))?
                .map_err(|_| EngineError::msg("HTTP 代理写入失败"))?;

            // Read 1 byte at a time until `\r\n\r\n` so we never consume bytes from the tunneled BT stream.
            let mut resp = Vec::with_capacity(256);
            let mut byte = [0u8; 1];
            timeout(Duration::from_secs(8), async {
                loop {
                    stream
                        .read_exact(&mut byte)
                        .await
                        .map_err(|_| EngineError::msg("HTTP 代理关闭连接"))?;
                    resp.push(byte[0]);
                    if resp.len() >= 4 && &resp[resp.len() - 4..] == b"\r\n\r\n" {
                        return Ok::<(), EngineError>(());
                    }
                    if resp.len() > 4096 {
                        return Err(EngineError::msg("HTTP 代理响应头过大"));
                    }
                }
            })
            .await
            .map_err(|_| EngineError::msg("HTTP 代理响应超时"))??;

            let first_line = String::from_utf8_lossy(&resp)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            let status_code = first_line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(0);
            if status_code != 200 {
                return Err(EngineError::msg("HTTP 代理拒绝了节点连接"));
            }
            Ok(stream)
        }
        _ => Err(EngineError::msg("不支持的代理协议")),
    }
}

fn percent_decode_str(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h = (bytes[i + 1] as char).to_digit(16);
            let l = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (h, l) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i];
        let b1 = if i + 1 < input.len() { input[i + 1] } else { 0 };
        let b2 = if i + 2 < input.len() { input[i + 2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn tunnels_peer_tcp_via_http_connect_and_socks5() {
        // 1. Mock HTTP CONNECT proxy
        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_port = http_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = http_listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            assert!(req.starts_with("CONNECT 198.51.100.10:6881 HTTP/1.1\r\n"));
            assert!(req.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
            sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nHELLO")
                .await
                .unwrap();
        });
        let target: SocketAddr = "198.51.100.10:6881".parse().unwrap();
        let mut s = connect_via_proxy_unchecked(
            target,
            &format!("http://user:pass@127.0.0.1:{http_port}"),
        )
        .await
        .unwrap();
        let mut tail = [0u8; 5];
        s.read_exact(&mut tail).await.unwrap();
        assert_eq!(&tail, b"HELLO");

        // 2. Mock SOCKS5 proxy
        let s5_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let s5_port = s5_listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut sock, _) = s5_listener.accept().await.unwrap();
            let mut g = [0u8; 3];
            sock.read_exact(&mut g).await.unwrap();
            assert_eq!(g, [0x05, 0x01, 0x00]);
            sock.write_all(&[0x05, 0x00]).await.unwrap();
            let mut req = [0u8; 10];
            sock.read_exact(&mut req).await.unwrap();
            assert_eq!(&req[0..4], &[0x05, 0x01, 0x00, 0x01]);
            assert_eq!(&req[4..8], &[198, 51, 100, 10]);
            assert_eq!(u16::from_be_bytes([req[8], req[9]]), 6881);
            sock.write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            sock.write_all(b"SOCKS").await.unwrap();
        });
        let mut s2 =
            connect_via_proxy_unchecked(target, &format!("socks5://127.0.0.1:{s5_port}"))
                .await
                .unwrap();
        let mut tail2 = [0u8; 5];
        s2.read_exact(&mut tail2).await.unwrap();
        assert_eq!(&tail2, b"SOCKS");
    }
}
