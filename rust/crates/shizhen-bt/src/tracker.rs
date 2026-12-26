use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use shizhen_direct::throttle::build_http_client;
use tokio::net::{UdpSocket, lookup_host};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::bencode::{self, BVal};
use crate::reference::MagnetReference;

const DHT_ROUTERS: &[&str] = &[
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "router.utorrent.com:6881",
    "dht.libtorrent.org:25401",
];

pub fn info_hash_20(source: &MagnetReference) -> [u8; 20] {
    if let Some(v1) = source.v1 {
        v1
    } else if let Some(v2) = source.v2 {
        let mut h = [0u8; 20];
        h.copy_from_slice(&v2[..20]);
        h
    } else {
        [0u8; 20]
    }
}

pub fn make_peer_id() -> [u8; 20] {
    let mut id = *b"-SZ0200-000000000000";
    let hex_str = uuid::Uuid::new_v4().simple().to_string();
    id[8..20].copy_from_slice(&hex_str.as_bytes()[..12]);
    id
}

fn raw_percent_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 3);
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

pub fn parse_compact_peers_v4(data: &[u8]) -> Vec<SocketAddr> {
    let mut peers = Vec::new();
    for chunk in data.chunks_exact(6) {
        let ip = Ipv4Addr::new(chunk[0], chunk[1], chunk[2], chunk[3]);
        let port = u16::from_be_bytes([chunk[4], chunk[5]]);
        if port > 0 && !ip.is_unspecified() {
            peers.push(SocketAddr::new(IpAddr::V4(ip), port));
        }
    }
    peers
}

pub fn parse_compact_peers_v6(data: &[u8]) -> Vec<SocketAddr> {
    let mut peers = Vec::new();
    for chunk in data.chunks_exact(18) {
        let mut arr = [0u8; 16];
        arr.copy_from_slice(&chunk[..16]);
        let ip = Ipv6Addr::from(arr);
        let port = u16::from_be_bytes([chunk[16], chunk[17]]);
        if port > 0 && !ip.is_unspecified() {
            peers.push(SocketAddr::new(IpAddr::V6(ip), port));
        }
    }
    peers
}

fn filter_peer_scope(addr: SocketAddr, local_only: bool) -> bool {
    if local_only {
        addr.ip().is_loopback()
    } else {
        !addr.ip().is_loopback() && !addr.ip().is_unspecified()
    }
}

/// Announce to an HTTP or HTTPS tracker (BEP 3).
pub async fn announce_http(
    client: &reqwest::Client,
    tracker_url: &str,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    left: i64,
    local_only: bool,
    event_started: bool,
) -> Vec<SocketAddr> {
    let sep = if tracker_url.contains('?') { '&' } else { '?' };
    let ev = if event_started { "&event=started" } else { "" };
    let url = format!(
        "{tracker_url}{sep}info_hash={}&peer_id={}&port=6881&uploaded=0&downloaded=0&left={}&compact=1{ev}",
        raw_percent_encode(&info_hash),
        raw_percent_encode(&peer_id),
        left.max(0),
    );
    let Ok(resp) = timeout(Duration::from_secs(10), client.get(&url).send()).await else {
        return vec![];
    };
    let Ok(resp) = resp else {
        return vec![];
    };
    if !resp.status().is_success() {
        return vec![];
    }
    let Ok(body) = timeout(Duration::from_secs(10), resp.bytes()).await else {
        return vec![];
    };
    let Ok(body) = body else {
        return vec![];
    };
    let Ok(val) = bencode::decode(&body) else {
        return vec![];
    };
    let mut peers = Vec::new();
    if let Some(p) = val.get(b"peers") {
        if let Some(raw) = p.as_bytes() {
            peers.extend(parse_compact_peers_v4(raw));
        } else if let Some(list) = p.as_list() {
            for item in list {
                if let (Some(ip_s), Some(port)) = (
                    item.get(b"ip").and_then(BVal::as_str),
                    item.get(b"port").and_then(BVal::as_i64),
                ) && let Ok(ip) = ip_s.parse::<IpAddr>()
                    && (1..=65535).contains(&port)
                {
                    peers.push(SocketAddr::new(ip, port as u16));
                }
            }
        }
    }
    if let Some(raw6) = val.get(b"peers6").and_then(BVal::as_bytes) {
        peers.extend(parse_compact_peers_v6(raw6));
    }
    peers.retain(|a| filter_peer_scope(*a, local_only));
    peers
}

/// Announce to a UDP tracker (BEP 15).
pub async fn announce_udp(
    tracker_url: &str,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    left: i64,
    local_only: bool,
    event_started: bool,
) -> Vec<SocketAddr> {
    let Ok(u) = Url::parse(tracker_url) else {
        return vec![];
    };
    let Some(host) = u.host_str() else {
        return vec![];
    };
    let port = u.port().unwrap_or(80);
    let Ok(Ok(mut addrs)) = timeout(Duration::from_secs(5), lookup_host((host, port))).await else {
        return vec![];
    };
    let Some(remote) = addrs.find(|a| a.is_ipv4()) else {
        return vec![];
    };
    let bind_addr = if local_only { "127.0.0.1:0" } else { "0.0.0.0:0" };
    let Ok(sock) = UdpSocket::bind(bind_addr).await else {
        return vec![];
    };
    if sock.connect(remote).await.is_err() {
        return vec![];
    }

    let tx_id: u32 = u32::from_be_bytes([peer_id[8], peer_id[9], peer_id[10], peer_id[11]]);
    let mut connect_req = [0u8; 16];
    connect_req[0..8].copy_from_slice(&0x417_2710_1980u64.to_be_bytes());
    connect_req[8..12].copy_from_slice(&0u32.to_be_bytes());
    connect_req[12..16].copy_from_slice(&tx_id.to_be_bytes());

    let mut buf = [0u8; 4096];
    let mut conn_id = None;
    for _ in 0..2 {
        if sock.send(&connect_req).await.is_err() {
            return vec![];
        }
        if let Ok(Ok(n)) = timeout(Duration::from_secs(4), sock.recv(&mut buf)).await
            && n >= 16
            && u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) == 0
            && u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) == tx_id
        {
            conn_id = Some(u64::from_be_bytes([
                buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
            ]));
            break;
        }
    }
    let Some(conn_id) = conn_id else {
        return vec![];
    };

    let tx2 = tx_id.wrapping_add(1);
    let mut ann = [0u8; 98];
    ann[0..8].copy_from_slice(&conn_id.to_be_bytes());
    ann[8..12].copy_from_slice(&1u32.to_be_bytes()); // action = announce
    ann[12..16].copy_from_slice(&tx2.to_be_bytes());
    ann[16..36].copy_from_slice(&info_hash);
    ann[36..56].copy_from_slice(&peer_id);
    ann[56..64].copy_from_slice(&0u64.to_be_bytes()); // downloaded
    ann[64..72].copy_from_slice(&(left.max(0) as u64).to_be_bytes()); // left
    ann[72..80].copy_from_slice(&0u64.to_be_bytes()); // uploaded
    ann[80..84].copy_from_slice(&(if event_started { 2u32 } else { 0u32 }).to_be_bytes()); // event = started / none
    ann[84..88].copy_from_slice(&0u32.to_be_bytes()); // ip = default
    ann[88..92].copy_from_slice(&tx2.to_be_bytes()); // key
    ann[92..96].copy_from_slice(&(-1i32).to_be_bytes()); // num_want
    ann[96..98].copy_from_slice(&6881u16.to_be_bytes()); // port

    for _ in 0..2 {
        if sock.send(&ann).await.is_err() {
            return vec![];
        }
        if let Ok(Ok(n)) = timeout(Duration::from_secs(4), sock.recv(&mut buf)).await
            && n >= 20
            && u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) == 1
            && u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) == tx2
        {
            let mut peers = parse_compact_peers_v4(&buf[20..n]);
            peers.retain(|a| filter_peer_scope(*a, local_only));
            return peers;
        }
    }
    vec![]
}

/// Lightweight BEP 5 Mainline DHT `get_peers` iterative lookup for public torrents.
pub async fn discover_dht_peers(
    info_hash: [u8; 20],
    tx: mpsc::UnboundedSender<SocketAddr>,
    cancel: CancellationToken,
) {
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await else {
        return;
    };
    let node_id = make_peer_id();
    let query_bytes = build_dht_get_peers(node_id, info_hash);

    let mut frontier: Vec<SocketAddr> = Vec::new();
    for router in DHT_ROUTERS {
        if let Ok(Ok(addrs)) = timeout(Duration::from_secs(3), lookup_host(*router)).await {
            for a in addrs {
                if a.is_ipv4() {
                    frontier.push(a);
                    break;
                }
            }
        }
    }

    let mut queried = HashSet::new();
    let mut found_peers = HashSet::new();
    let mut buf = [0u8; 2048];

    for _round in 0..4 {
        if cancel.is_cancelled() || frontier.is_empty() || queried.len() >= 96 {
            break;
        }
        let batch: Vec<SocketAddr> = frontier
            .drain(..)
            .filter(|a| queried.insert(*a))
            .take(24)
            .collect();
        for addr in batch {
            let _ = sock.send_to(&query_bytes, addr).await;
        }

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline && !cancel.is_cancelled() {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::select! {
                _ = cancel.cancelled() => return,
                res = timeout(rem, sock.recv_from(&mut buf)) => {
                    let Ok(Ok((n, _src))) = res else { break; };
                    let Ok(val) = bencode::decode(&buf[..n]) else { continue; };
                    let Some(r) = val.get(b"r") else { continue; };
                    if let Some(vals) = r.get(b"values").and_then(BVal::as_list) {
                        for entry in vals {
                            if let Some(raw) = entry.as_bytes() {
                                for peer in parse_compact_peers_v4(raw) {
                                    if filter_peer_scope(peer, false) && found_peers.insert(peer) {
                                        let _ = tx.send(peer);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(nodes) = r.get(b"nodes").and_then(BVal::as_bytes) {
                        for chunk in nodes.chunks_exact(26) {
                            let ip = Ipv4Addr::new(chunk[20], chunk[21], chunk[22], chunk[23]);
                            let port = u16::from_be_bytes([chunk[24], chunk[25]]);
                            let addr = SocketAddr::new(IpAddr::V4(ip), port);
                            if port > 0 && !ip.is_unspecified() && !ip.is_loopback() && !queried.contains(&addr) {
                                frontier.push(addr);
                            }
                        }
                    }
                    if found_peers.len() >= 40 {
                        return;
                    }
                }
            }
        }
    }
}

fn build_dht_get_peers(node_id: [u8; 20], info_hash: [u8; 20]) -> Vec<u8> {
    let mut args = BTreeMap::new();
    args.insert(b"id".to_vec(), BVal::Bytes(node_id.to_vec()));
    args.insert(b"info_hash".to_vec(), BVal::Bytes(info_hash.to_vec()));
    let mut msg = BTreeMap::new();
    msg.insert(b"a".to_vec(), BVal::Dict(args));
    msg.insert(b"q".to_vec(), BVal::Bytes(b"get_peers".to_vec()));
    msg.insert(b"t".to_vec(), BVal::Bytes(b"sz".to_vec()));
    msg.insert(b"y".to_vec(), BVal::Bytes(b"q".to_vec()));
    BVal::Dict(msg).encode()
}

/// Spawn tracker + optional DHT peer discovery feeding into `tx`,
/// with periodic re-announce when active peers drop low so long downloads never starve.
#[allow(clippy::too_many_arguments)]
pub fn spawn_peer_discovery(
    source: MagnetReference,
    is_private: bool,
    left: i64,
    peer_id: [u8; 20],
    proxy_url: Option<&str>,
    active_peers: Option<Arc<AtomicUsize>>,
    tx: mpsc::UnboundedSender<SocketAddr>,
    cancel: CancellationToken,
) {
    let info_hash = info_hash_20(&source);
    let local_only = source.local_only();
    let effective_proxy = if local_only { None } else { proxy_url };
    let client = build_http_client(
        effective_proxy,
        Duration::from_secs(10),
        Some(Duration::from_secs(12)),
        reqwest::redirect::Policy::limited(4),
        Some("Shizhen/2.0"),
    );

    for tracker in source.trackers.clone() {
        let tx_c = tx.clone();
        let client_c = client.clone();
        let cancel_c = cancel.clone();
        let active_c = active_peers.clone();
        tokio::spawn(async move {
            let mut first = true;
            loop {
                let peers = tokio::select! {
                    _ = cancel_c.cancelled() => return,
                    p = async {
                        if tracker.starts_with("udp://") {
                            announce_udp(&tracker, info_hash, peer_id, left, local_only, first).await
                        } else {
                            announce_http(&client_c, &tracker, info_hash, peer_id, left, local_only, first).await
                        }
                    } => p,
                };
                for p in peers {
                    let _ = tx_c.send(p);
                }
                first = false;
                if local_only {
                    return;
                }
                // Wait 90s before next re-announce; skip if swarm is already healthy (>= 12 active peers)
                loop {
                    tokio::select! {
                        _ = cancel_c.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(90)) => {}
                    }
                    if active_c.as_ref().is_none_or(|a| a.load(Ordering::Relaxed) < 12) {
                        break;
                    }
                }
            }
        });
    }

    if !local_only && !is_private {
        let active_dht = active_peers;
        tokio::spawn(async move {
            loop {
                discover_dht_peers(info_hash, tx.clone(), cancel.clone()).await;
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = tokio::time::sleep(Duration::from_secs(90)) => {}
                    }
                    if active_dht.as_ref().is_none_or(|a| a.load(Ordering::Relaxed) < 8) {
                        break;
                    }
                }
            }
        });
    }
}
