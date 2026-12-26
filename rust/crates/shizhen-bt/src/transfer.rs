use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::RANGE;
use sha1::{Digest as _, Sha1};
use sha2::Sha256;
use shizhen_direct::output::{clean_work_dir, prepare_work_dir};
use shizhen_direct::throttle::{BandwidthLimiter, build_http_client};
use shizhen_model::{EngineError, Job, Result, SavedFile, Transfer};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::catalog::{MagnetCatalog, MagnetFile};
use crate::peer::{
    BLOCK_SIZE, EXT_UT_PEX, PeerConn, PeerMsg, fetch_metadata_from_peer, parse_pex_peers,
};
use crate::reference::MagnetReference;
use crate::storage::{commit_magnet, prepare_payload, read_catalog, save_catalog};
use crate::tracker::{info_hash_20, make_peer_id, spawn_peer_discovery};

const ENDGAME_THRESHOLD: usize = 5;
const MAX_ENDGAME_DUPLICATES: usize = 3;

fn idle_speed(last_speed: f64, idle: Duration) -> f64 {
    last_speed * ((4.0 - idle.as_secs_f64()) / 2.0).clamp(0.0, 1.0)
}

/// Fetch verified torrent metadata from peers for a magnet link (BEP 9/10).
pub async fn get_magnet_files(url: &str, cancel: CancellationToken) -> Result<MagnetCatalog> {
    get_magnet_files_with_proxy(url, None, cancel).await
}

pub async fn get_magnet_files_with_proxy(
    url: &str,
    proxy_url: Option<&str>,
    cancel: CancellationToken,
) -> Result<MagnetCatalog> {
    if cancel.is_cancelled() {
        return Err(EngineError::msg("已取消操作。"));
    }
    let source = MagnetReference::parse(url)?;
    let info_hash = info_hash_20(&source);
    let peer_id = make_peer_id();
    let local_cancel = cancel.child_token();
    let (peer_tx, mut peer_rx) = mpsc::unbounded_channel::<SocketAddr>();

    let effective_proxy = if source.local_only() { None } else { proxy_url };
    spawn_peer_discovery(
        source.clone(),
        false,
        source.size.unwrap_or(1024),
        peer_id,
        effective_proxy,
        None,
        peer_tx,
        local_cancel.clone(),
    );

    let (result_tx, mut result_rx) = mpsc::channel::<MagnetCatalog>(1);
    let mut tried = HashSet::new();
    let mut pending = VecDeque::new();
    let slots = Arc::new(Semaphore::new(32));
    let proxy_owned = effective_proxy.map(String::from);

    let res = timeout(Duration::from_secs(90), async {
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(EngineError::msg("已取消操作。"));
                }
                Some(catalog) = result_rx.recv() => {
                    return Ok(catalog);
                }
                Some(addr) = peer_rx.recv(), if pending.len() < 256 => {
                    if tried.insert(addr) {
                        pending.push_back(addr);
                    }
                }
                permit = slots.clone().acquire_owned(), if !pending.is_empty() => {
                    let permit = permit.map_err(|_| EngineError::Cancelled)?;
                    let addr = pending.pop_front().expect("pending queue is nonempty");
                    let src_c = source.clone();
                    let res_tx = result_tx.clone();
                    let lc = local_cancel.clone();
                    let px = proxy_owned.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let fetched = tokio::select! {
                            _ = lc.cancelled() => return,
                            r = fetch_metadata_from_peer(addr, info_hash, peer_id, px.as_deref()) => r,
                        };
                        if let Ok(raw_info) = fetched
                            && let Ok(catalog) = MagnetCatalog::from_metadata(&src_c, &raw_info)
                        {
                            let _ = res_tx.send(catalog).await;
                        }
                    });
                }
            }
        }
    })
    .await;

    local_cancel.cancel();
    match res {
        Ok(r) => r,
        Err(_) => Err(EngineError::msg(
            "暂未找到提供文件列表的节点。请检查网络、Tracker 或稍后重试。",
        )),
    }
}

/// Persist validated metadata before a task can be paused or queued.
pub fn prepare_magnet(job: &Job, catalog: &MagnetCatalog) -> Result<()> {
    let source = MagnetReference::parse(&job.source.url)?;
    source.verify(catalog.v1, catalog.v2)?;
    let selection = job
        .magnet
        .as_ref()
        .ok_or_else(|| EngineError::msg("此磁力任务未选择文件。"))?;
    let _ = catalog.select(&selection.indices)?;
    let work = prepare_work_dir(job)?;
    if let Err(e) = save_catalog(&work, catalog) {
        clean_work_dir(job, false);
        return Err(e);
    }
    Ok(())
}

#[derive(Clone)]
struct PieceSlice {
    file_index: usize,
    file_offset: u64,
    piece_offset: usize,
    len: usize,
}

#[derive(Clone)]
struct PiecePlan {
    length: usize,
    v1_hash: Option<[u8; 20]>,
    v2_file_index: Option<usize>,
    v2_piece_in_file: usize,
    slices: Vec<PieceSlice>,
}

struct DownloadPlan {
    pieces: Vec<PiecePlan>,
    needed_indices: Vec<usize>,
    file_paths: Vec<PathBuf>,
    file_rel_paths: Vec<String>,
    raw_name: String,
    single_file: bool,
    v2_roots: HashMap<usize, ([u8; 32], usize)>,
    is_v2_only: bool,
    piece_length: usize,
}

struct SharedState {
    completed: Vec<bool>,
    /// Number of concurrent workers currently downloading each piece (supports Endgame Mode!).
    in_flight_counts: Vec<usize>,
    /// Swarm piece availability for Rarest-First scheduling.
    availability: Vec<u32>,
    queue: VecDeque<usize>,
    v2_piece_hashes: HashMap<usize, Vec<[u8; 32]>>,
    v2_pending_roots: HashSet<usize>,
    done_selected_bytes: u64,
    total_selected_bytes: u64,
    selected_set: HashSet<usize>,
    total_needed: usize,
    completed_needed: usize,
}

impl SharedState {
    fn remaining_needed(&self) -> usize {
        self.total_needed.saturating_sub(self.completed_needed)
    }

    /// Pick the next needed piece for a peer using Rarest-First ordering;
    /// enters Endgame Mode automatically when <= ENDGAME_THRESHOLD pieces remain!
    fn pick_piece_for_peer(
        &mut self,
        plan: &DownloadPlan,
        has_piece: impl Fn(usize) -> bool,
        already_attempted_endgame: &HashSet<usize>,
    ) -> Option<(usize, bool)> {
        if self.completed_needed >= self.total_needed {
            return None;
        }
        // Clean out completed or in-flight items from queue head lazily while searching for rarest eligible piece
        let mut best_pos: Option<usize> = None;
        let mut best_avail: u32 = u32::MAX;
        for (pos, &idx) in self.queue.iter().enumerate() {
            if self.completed[idx] || self.in_flight_counts[idx] > 0 {
                continue;
            }
            let v2_ready = plan.pieces[idx]
                .v2_file_index
                .is_none_or(|fi| self.v2_piece_hashes.contains_key(&fi));
            if v2_ready && has_piece(idx) {
                let avail = self.availability.get(idx).copied().unwrap_or(0);
                if avail < best_avail {
                    best_avail = avail;
                    best_pos = Some(pos);
                    if avail <= 1 {
                        break;
                    }
                }
            }
        }
        if let Some(pos) = best_pos {
            let idx = self.queue.remove(pos)?;
            self.in_flight_counts[idx] += 1;
            return Some((idx, false));
        }

        // Endgame Mode: when <= 5 pieces remain and all are currently in-flight on other peers,
        // allow fast peers to race them concurrently and cancel duplicates on completion.
        if self.remaining_needed() <= ENDGAME_THRESHOLD {
            let mut best_eg: Option<(usize, usize)> = None;
            for &idx in &plan.needed_indices {
                if self.completed[idx] || already_attempted_endgame.contains(&idx) {
                    continue;
                }
                let cnt = self.in_flight_counts[idx];
                if cnt == 0 || cnt >= MAX_ENDGAME_DUPLICATES {
                    continue;
                }
                let v2_ready = plan.pieces[idx]
                    .v2_file_index
                    .is_none_or(|fi| self.v2_piece_hashes.contains_key(&fi));
                if v2_ready && has_piece(idx) {
                    if best_eg.is_none_or(|(_, c)| cnt < c) {
                        best_eg = Some((idx, cnt));
                    }
                }
            }
            if let Some((idx, _)) = best_eg {
                self.in_flight_counts[idx] += 1;
                return Some((idx, true));
            }
        }
        None
    }

    /// Pick next needed piece for an HTTP BEP 19 WebSeed worker (sequential preference for HTTP caching).
    fn pick_piece_for_webseed(&mut self, plan: &DownloadPlan) -> Option<usize> {
        if self.completed_needed >= self.total_needed {
            return None;
        }
        let mut found_pos = None;
        for (pos, &idx) in self.queue.iter().enumerate() {
            if self.completed[idx] || self.in_flight_counts[idx] > 0 {
                continue;
            }
            let v2_ready = plan.pieces[idx]
                .v2_file_index
                .is_none_or(|fi| self.v2_piece_hashes.contains_key(&fi));
            if v2_ready {
                found_pos = Some(pos);
                break;
            }
        }
        if let Some(pos) = found_pos {
            let idx = self.queue.remove(pos)?;
            self.in_flight_counts[idx] += 1;
            return Some(idx);
        }
        // WebSeed also assists in Endgame if a P2P peer is stalled!
        if self.remaining_needed() <= ENDGAME_THRESHOLD {
            for &idx in &plan.needed_indices {
                if !self.completed[idx] && self.in_flight_counts[idx] < MAX_ENDGAME_DUPLICATES {
                    let v2_ready = plan.pieces[idx]
                        .v2_file_index
                        .is_none_or(|fi| self.v2_piece_hashes.contains_key(&fi));
                    if v2_ready {
                        self.in_flight_counts[idx] += 1;
                        return Some(idx);
                    }
                }
            }
        }
        None
    }

    fn release_piece(&mut self, idx: usize, requeue_front: bool) {
        self.in_flight_counts[idx] = self.in_flight_counts[idx].saturating_sub(1);
        if !self.completed[idx] && self.in_flight_counts[idx] == 0 && !self.queue.contains(&idx) {
            if requeue_front {
                self.queue.push_front(idx);
            } else {
                self.queue.push_back(idx);
            }
        }
    }

    fn mark_completed(&mut self, idx: usize, piece: &PiecePlan) -> bool {
        self.in_flight_counts[idx] = self.in_flight_counts[idx].saturating_sub(1);
        if !self.completed[idx] {
            self.completed[idx] = true;
            self.completed_needed += 1;
            for s in &piece.slices {
                if self.selected_set.contains(&s.file_index) {
                    self.done_selected_bytes += s.len as u64;
                }
            }
        }
        self.completed_needed >= self.total_needed
    }
}

fn build_plan(
    catalog: &MagnetCatalog,
    selected: &[MagnetFile],
    payload_root: &Path,
) -> Result<DownloadPlan> {
    let piece_len = catalog.piece_length as usize;
    let selected_set: HashSet<usize> = selected.iter().map(|f| f.index).collect();
    let file_paths: Vec<PathBuf> = catalog
        .all_files
        .iter()
        .map(|f| payload_root.join(&f.path))
        .collect();
    let file_rel_paths: Vec<String> = catalog
        .all_files
        .iter()
        .map(|f| f.path.replace('\\', "/"))
        .collect();

    let is_v2_only = catalog.v1.is_none() && catalog.v2.is_some();
    let mut pieces = Vec::new();
    let mut needed_indices = Vec::new();
    let mut v2_roots = HashMap::new();

    if !is_v2_only {
        let total_stream: u64 = catalog.all_files.iter().map(|f| f.bytes as u64).sum();
        if catalog.pieces_v1.is_empty() {
            return Err(EngineError::msg("种子缺少分片校验信息。"));
        }
        let mut file_ranges = Vec::with_capacity(catalog.all_files.len());
        let mut cursor = 0u64;
        for f in &catalog.all_files {
            let end = cursor + f.bytes as u64;
            file_ranges.push((f.index, cursor, end));
            cursor = end;
        }
        for (i, &hash) in catalog.pieces_v1.iter().enumerate() {
            let p_start = (i as u64) * (piece_len as u64);
            if p_start >= total_stream {
                break;
            }
            let p_end = (p_start + piece_len as u64).min(total_stream);
            let p_len = (p_end - p_start) as usize;
            let mut slices = Vec::new();
            let mut touches_selected = false;
            for &(fi, f_start, f_end) in &file_ranges {
                if f_end <= p_start || f_start >= p_end {
                    continue;
                }
                let ov_start = p_start.max(f_start);
                let ov_end = p_end.min(f_end);
                if ov_end > ov_start {
                    if selected_set.contains(&fi) {
                        touches_selected = true;
                    }
                    slices.push(PieceSlice {
                        file_index: fi,
                        file_offset: ov_start - f_start,
                        piece_offset: (ov_start - p_start) as usize,
                        len: (ov_end - ov_start) as usize,
                    });
                }
            }
            if touches_selected {
                needed_indices.push(i);
            }
            pieces.push(PiecePlan {
                length: p_len,
                v1_hash: Some(hash),
                v2_file_index: None,
                v2_piece_in_file: 0,
                slices,
            });
        }
    } else {
        let mut global_idx = 0usize;
        for f in &catalog.all_files {
            if f.bytes <= 0 {
                continue;
            }
            let f_pieces = (f.bytes as usize).div_ceil(piece_len);
            if let Some(root) = f.pieces_root {
                v2_roots.insert(f.index, (root, f_pieces));
            }
            for k in 0..f_pieces {
                let off = (k as u64) * (piece_len as u64);
                let len = ((f.bytes as u64) - off).min(piece_len as u64) as usize;
                let idx = global_idx;
                global_idx += 1;
                if selected_set.contains(&f.index) {
                    needed_indices.push(idx);
                }
                pieces.push(PiecePlan {
                    length: len,
                    v1_hash: None,
                    v2_file_index: Some(f.index),
                    v2_piece_in_file: k,
                    slices: vec![PieceSlice {
                        file_index: f.index,
                        file_offset: off,
                        piece_offset: 0,
                        len,
                    }],
                });
            }
        }
    }

    Ok(DownloadPlan {
        pieces,
        needed_indices,
        file_paths,
        file_rel_paths,
        raw_name: catalog.raw_name.clone(),
        single_file: catalog.all_files.len() == 1,
        v2_roots,
        is_v2_only,
        piece_length: piece_len,
    })
}

fn v2_piece_hash(data: &[u8], piece_length: usize) -> [u8; 32] {
    let blocks_per_piece = (piece_length / BLOCK_SIZE).max(1);
    if blocks_per_piece == 1 {
        return Sha256::digest(data).into();
    }
    let mut layer: Vec<[u8; 32]> = data
        .chunks(BLOCK_SIZE)
        .map(|c| Sha256::digest(c).into())
        .collect();
    let target = blocks_per_piece.next_power_of_two();
    while layer.len() < target {
        layer.push([0u8; 32]);
    }
    merkle_collapse(layer)
}

fn merkle_collapse(mut nodes: Vec<[u8; 32]>) -> [u8; 32] {
    if nodes.is_empty() {
        return [0u8; 32];
    }
    let target = nodes.len().next_power_of_two();
    while nodes.len() < target {
        nodes.push([0u8; 32]);
    }
    while nodes.len() > 1 {
        let mut next = Vec::with_capacity(nodes.len() / 2);
        for pair in nodes.chunks_exact(2) {
            let mut h = Sha256::new();
            h.update(pair[0]);
            h.update(pair[1]);
            next.push(h.finalize().into());
        }
        nodes = next;
    }
    nodes[0]
}

fn read_piece_from_disk(plan: &DownloadPlan, piece: &PiecePlan) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; piece.length];
    for s in &piece.slices {
        let p = &plan.file_paths[s.file_index];
        let mut f = fs::File::open(p).ok()?;
        let meta = f.metadata().ok()?;
        if meta.len() < s.file_offset + s.len as u64 {
            return None;
        }
        use std::io::{Read, Seek, SeekFrom};
        f.seek(SeekFrom::Start(s.file_offset)).ok()?;
        f.read_exact(&mut buf[s.piece_offset..s.piece_offset + s.len])
            .ok()?;
    }
    Some(buf)
}

fn write_piece_to_disk(plan: &DownloadPlan, piece: &PiecePlan, data: &[u8]) -> Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    for s in &piece.slices {
        let p = &plan.file_paths[s.file_index];
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)
                .map_err(|_| EngineError::msg("磁力任务创建目录失败。"))?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(p)
            .map_err(|_| EngineError::msg("磁力任务读写失败。请检查保存位置和剩余空间。"))?;
        f.seek(SeekFrom::Start(s.file_offset))
            .map_err(|_| EngineError::msg("磁力任务写入定位失败。"))?;
        f.write_all(&data[s.piece_offset..s.piece_offset + s.len])
            .map_err(|e| {
                if e.raw_os_error() == Some(112) {
                    EngineError::msg("磁盘空间不足，请清理后继续。")
                } else {
                    EngineError::msg("磁力任务读写失败。请检查保存位置和剩余空间。")
                }
            })?;
    }
    Ok(())
}

fn verify_piece(
    plan: &DownloadPlan,
    piece: &PiecePlan,
    data: &[u8],
    v2_hashes: &HashMap<usize, Vec<[u8; 32]>>,
) -> bool {
    if data.len() != piece.length {
        return false;
    }
    if let Some(expected) = piece.v1_hash {
        let actual: [u8; 20] = Sha1::digest(data).into();
        return actual == expected;
    }
    if let Some(fi) = piece.v2_file_index
        && let Some(hashes) = v2_hashes.get(&fi)
        && let Some(&expected) = hashes.get(piece.v2_piece_in_file)
    {
        return v2_piece_hash(data, plan.piece_length) == expected;
    }
    false
}

/// Download selected files of a BitTorrent / Magnet job with Rarest-First, Endgame Mode,
/// BEP 19 WebSeed, BandwidthLimiter, and resume piece verification.
pub async fn download_magnet(
    job: &Job,
    initial_catalog: Option<&MagnetCatalog>,
    on_progress: Arc<dyn Fn(Transfer) + Send + Sync>,
    cancel: CancellationToken,
) -> Result<SavedFile> {
    download_magnet_with_config(
        job,
        initial_catalog,
        None,
        BandwidthLimiter::unlimited(),
        on_progress,
        cancel,
    )
    .await
}

pub async fn download_magnet_with_config(
    job: &Job,
    initial_catalog: Option<&MagnetCatalog>,
    proxy_url: Option<&str>,
    limiter: BandwidthLimiter,
    on_progress: Arc<dyn Fn(Transfer) + Send + Sync>,
    cancel: CancellationToken,
) -> Result<SavedFile> {
    let source = MagnetReference::parse(&job.source.url)?;
    let selection = job
        .magnet
        .as_ref()
        .ok_or_else(|| EngineError::msg("此磁力任务未选择文件。"))?;
    if let Some(cat) = initial_catalog {
        prepare_magnet(job, cat)?;
    }
    let work = prepare_work_dir(job)?;
    let catalog = match read_catalog(&work, &source)? {
        Some(c) => c,
        None => {
            on_progress(Transfer {
                percent: job.percent,
                step: "正在重新获取磁力文件列表".into(),
                ..Default::default()
            });
            let fetched = get_magnet_files_with_proxy(&source.url, proxy_url, cancel.clone()).await?;
            save_catalog(&work, &fetched)?;
            fetched
        }
    };
    let selected = catalog.select(&selection.indices)?;
    let total_selected: i64 = selected.iter().map(|f| f.bytes).sum();
    let payload_root = prepare_payload(&work, &catalog)?;

    if cancel.is_cancelled() {
        return Err(EngineError::msg("已取消操作。"));
    }

    on_progress(Transfer {
        percent: job.percent,
        total: total_selected as u64,
        step: "正在检查已下载分片".into(),
        ..Default::default()
    });

    let plan = Arc::new(build_plan(&catalog, &selected, &payload_root)?);
    let selected_set: HashSet<usize> = selected.iter().map(|f| f.index).collect();

    let mut v2_piece_hashes = HashMap::new();
    let mut v2_pending_roots = HashSet::new();
    if plan.is_v2_only {
        for (&fi, &(root, count)) in &plan.v2_roots {
            if !selected_set.contains(&fi) {
                continue;
            }
            if count == 1 {
                v2_piece_hashes.insert(fi, vec![root]);
            } else {
                v2_pending_roots.insert(fi);
            }
        }
    }

    let piece_count = plan.pieces.len();
    let mut completed = vec![false; piece_count];
    let mut queue = VecDeque::new();
    let mut done_selected_bytes = 0u64;
    let mut completed_needed = 0usize;

    for &idx in &plan.needed_indices {
        let piece = &plan.pieces[idx];
        if let Some(disk_data) = read_piece_from_disk(&plan, piece)
            && verify_piece(&plan, piece, &disk_data, &v2_piece_hashes)
        {
            completed[idx] = true;
            completed_needed += 1;
            for s in &piece.slices {
                if selected_set.contains(&s.file_index) {
                    done_selected_bytes += s.len as u64;
                }
            }
        } else {
            queue.push_back(idx);
        }
    }

    let total_needed = plan.needed_indices.len();
    let shared = Arc::new(Mutex::new(SharedState {
        completed,
        in_flight_counts: vec![0; piece_count],
        availability: vec![0; piece_count],
        queue,
        v2_piece_hashes,
        v2_pending_roots,
        done_selected_bytes,
        total_selected_bytes: total_selected as u64,
        selected_set,
        total_needed,
        completed_needed,
    }));

    if completed_needed < total_needed {
        let info_hash = info_hash_20(&source);
        let peer_id = make_peer_id();
        let done_notify = Arc::new(Notify::new());
        let session_cancel = cancel.child_token();
        let (peer_tx, mut peer_rx) = mpsc::unbounded_channel::<SocketAddr>();
        let received_bytes = Arc::new(AtomicU64::new(0));
        let active_peers = Arc::new(AtomicUsize::new(0));
        let fatal_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let effective_proxy = if source.local_only() { None } else { proxy_url };
        spawn_peer_discovery(
            source.clone(),
            catalog.is_private,
            total_selected.saturating_sub(done_selected_bytes as i64),
            peer_id,
            effective_proxy,
            Some(active_peers.clone()),
            peer_tx.clone(),
            session_cancel.clone(),
        );

        // Spawn BEP 19 HTTP WebSeed workers if the torrent includes verified `url-list` mirrors!
        let webseed_http = (!catalog.web_seeds.is_empty()).then(|| {
            build_http_client(
                effective_proxy,
                Duration::from_secs(12),
                Some(Duration::from_secs(30)),
                reqwest::redirect::Policy::limited(5),
                Some("Shizhen/2.0"),
            )
        });
        for ws_url in catalog.web_seeds.clone() {
            if let Some(ref http_c) = webseed_http {
                let http_w = http_c.clone();
                let plan_w = plan.clone();
                let shared_w = shared.clone();
                let notify_w = done_notify.clone();
                let cancel_w = session_cancel.clone();
                let rx_w = received_bytes.clone();
                let err_w = fatal_error.clone();
                let lim_w = limiter.clone();
                tokio::spawn(async move {
                    run_webseed_worker(
                        ws_url, http_w, plan_w, shared_w, notify_w, cancel_w, rx_w, err_w, lim_w,
                    )
                    .await;
                });
            }
        }

        // Spawn P2P peer dispatcher with live 48-slot concurrency semaphore + cooldown table
        // so disconnected/choked peers immediately free slots for newly discovered peers!
        let disp_plan = plan.clone();
        let disp_shared = shared.clone();
        let disp_notify = done_notify.clone();
        let disp_cancel = session_cancel.clone();
        let disp_rx_bytes = received_bytes.clone();
        let disp_active = active_peers.clone();
        let disp_err = fatal_error.clone();
        let disp_limiter = limiter.clone();
        let disp_proxy = effective_proxy.map(String::from);
        let local_only = source.local_only();
        let allow_pex = !local_only && !catalog.is_private;
        let peer_tx_pex = peer_tx.clone();

        let dispatcher = tokio::spawn(async move {
            let slots = Arc::new(Semaphore::new(48));
            let in_flight: Arc<Mutex<HashSet<SocketAddr>>> = Arc::new(Mutex::new(HashSet::new()));
            let cooldown: Arc<Mutex<HashMap<SocketAddr, Instant>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let mut pending: VecDeque<SocketAddr> = VecDeque::new();
            let mut pending_set: HashSet<SocketAddr> = HashSet::new();

            loop {
                // Immediately dispatch queued peers whenever concurrency permits are free
                while let Some(addr) = pending.front().copied() {
                    let Ok(permit) = slots.clone().try_acquire_owned() else {
                        break;
                    };
                    pending.pop_front();
                    pending_set.remove(&addr);
                    let now = Instant::now();
                    let on_cd = cooldown
                        .lock()
                        .unwrap()
                        .get(&addr)
                        .is_some_and(|until| *until > now);
                    if on_cd || !in_flight.lock().unwrap().insert(addr) {
                        drop(permit);
                        continue;
                    }
                    let plan_w = disp_plan.clone();
                    let shared_w = disp_shared.clone();
                    let notify_w = disp_notify.clone();
                    let cancel_w = disp_cancel.clone();
                    let rx_w = disp_rx_bytes.clone();
                    let active_w = disp_active.clone();
                    let err_w = disp_err.clone();
                    let lim_w = disp_limiter.clone();
                    let px_w = disp_proxy.clone();
                    let pex_tx = peer_tx_pex.clone();
                    let in_flight_w = in_flight.clone();
                    let cooldown_w = cooldown.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = run_peer_worker(
                            addr,
                            info_hash,
                            peer_id,
                            plan_w,
                            shared_w,
                            notify_w,
                            cancel_w,
                            rx_w,
                            err_w,
                            lim_w,
                            px_w.as_deref(),
                            allow_pex.then_some(pex_tx),
                            active_w,
                        )
                        .await;
                        in_flight_w.lock().unwrap().remove(&addr);
                        let mut cd = cooldown_w.lock().unwrap();
                        let now_end = Instant::now();
                        if cd.len() > 2048 {
                            cd.retain(|_, until| *until > now_end);
                        }
                        cd.insert(addr, now_end + Duration::from_secs(45));
                    });
                }

                tokio::select! {
                    _ = disp_cancel.cancelled() => break,
                    maybe_addr = peer_rx.recv() => {
                        let Some(addr) = maybe_addr else { break; };
                        let now = Instant::now();
                        let on_cd = cooldown
                            .lock()
                            .unwrap()
                            .get(&addr)
                            .is_some_and(|until| *until > now);
                        if !on_cd
                            && pending.len() < 512
                            && !in_flight.lock().unwrap().contains(&addr)
                            && pending_set.insert(addr)
                        {
                            pending.push_back(addr);
                        }
                    }
                    permit = slots.clone().acquire_owned(), if !pending.is_empty() => {
                        drop(permit);
                    }
                }
            }
        });

        let mut last_rx = 0u64;
        let mut last_tick = Instant::now();
        let mut idle_since = Instant::now();
        let mut smooth_speed = 0.0f64;
        let mut last_data_speed = 0.0;
        let mut last_report = None;

        loop {
            if cancel.is_cancelled() {
                session_cancel.cancel();
                dispatcher.abort();
                return Err(EngineError::msg("已暂停下载。"));
            }
            if let Some(msg) = fatal_error.lock().unwrap().clone() {
                session_cancel.cancel();
                dispatcher.abort();
                return Err(EngineError::msg(msg));
            }
            let (done_cnt, done_b, tot_b, waiting_hashes) = {
                let st = shared.lock().unwrap();
                (
                    st.completed_needed,
                    st.done_selected_bytes,
                    st.total_selected_bytes,
                    !st.v2_pending_roots.is_empty(),
                )
            };
            if done_cnt >= total_needed {
                break;
            }
            let cur_rx = received_bytes.load(Ordering::Relaxed);
            let dt = last_tick.elapsed().as_secs_f64().max(0.05);
            if cur_rx != last_rx {
                let inst_speed = (cur_rx.saturating_sub(last_rx)) as f64 / dt;
                smooth_speed = if smooth_speed == 0.0 {
                    inst_speed
                } else {
                    smooth_speed * 0.65 + inst_speed * 0.35
                };
                last_data_speed = smooth_speed;
                last_rx = cur_rx;
                idle_since = Instant::now();
            } else if idle_since.elapsed() > Duration::from_secs(180) {
                session_cancel.cancel();
                dispatcher.abort();
                return Err(EngineError::msg(
                    "连续 3 分钟未收到新分片，可能暂无可用节点。已保留进度，可稍后重试。",
                ));
            } else {
                smooth_speed = idle_speed(last_data_speed, idle_since.elapsed());
            }
            last_tick = Instant::now();

            let pct = if tot_b > 0 {
                ((done_b as f64) * 100.0 / (tot_b as f64)).clamp(0.0, 99.9)
            } else {
                0.0
            };
            let eta = if smooth_speed > 1.0 && tot_b > done_b {
                (((tot_b - done_b) as f64) / smooth_speed).clamp(0.0, 2_592_000.0) as u64
            } else {
                0
            };
            let peers = active_peers.load(Ordering::Relaxed);
            let report = (cur_rx, done_b, waiting_hashes, peers, smooth_speed);
            if last_report != Some(report) {
                last_report = Some(report);
                on_progress(Transfer {
                    percent: pct,
                    bytes: done_b,
                    total: tot_b,
                    total_estimated: false,
                    speed: smooth_speed,
                    eta,
                    step: if waiting_hashes {
                        "正在获取分片校验信息".into()
                    } else {
                        String::new()
                    },
                    peers: Some(peers),
                    upload_speed: 0.0,
                });
            }

            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = done_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }

        session_cancel.cancel();
        dispatcher.abort();
    }

    if cancel.is_cancelled() {
        return Err(EngineError::msg("已暂停下载。"));
    }

    on_progress(Transfer {
        percent: 99.9,
        bytes: total_selected as u64,
        total: total_selected as u64,
        step: "分片已校验，正在保存所选文件".into(),
        ..Default::default()
    });
    commit_magnet(job, &work, &catalog, &selected)
}

#[allow(clippy::too_many_arguments)]
async fn run_webseed_worker(
    base_url: String,
    http: reqwest::Client,
    plan: Arc<DownloadPlan>,
    shared: Arc<Mutex<SharedState>>,
    done_notify: Arc<Notify>,
    cancel: CancellationToken,
    received_bytes: Arc<AtomicU64>,
    fatal_error: Arc<Mutex<Option<String>>>,
    limiter: BandwidthLimiter,
) {
    let mut consecutive_failures = 0usize;
    while !cancel.is_cancelled() && consecutive_failures < 3 {
        let piece_idx = {
            let mut st = shared.lock().unwrap();
            st.pick_piece_for_webseed(&plan)
        };
        let Some(idx) = piece_idx else {
            break;
        };
        let piece = &plan.pieces[idx];
        let mut buf = vec![0u8; piece.length];
        let mut ok_fetch = true;

        for s in &piece.slices {
            if cancel.is_cancelled() {
                ok_fetch = false;
                break;
            }
            let url = build_webseed_url(&base_url, &plan, s.file_index);
            let end = s.file_offset + s.len as u64 - 1;
            let req_fut = http
                .get(&url)
                .header(RANGE, format!("bytes={}-{end}", s.file_offset))
                .send();
            let resp = tokio::select! {
                _ = cancel.cancelled() => { ok_fetch = false; break; }
                r = req_fut => r,
            };
            let Ok(resp) = resp else {
                ok_fetch = false;
                break;
            };
            if !(resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
                || (resp.status() == reqwest::StatusCode::OK && s.file_offset == 0))
            {
                ok_fetch = false;
                break;
            }
            let body = tokio::select! {
                _ = cancel.cancelled() => { ok_fetch = false; break; }
                b = resp.bytes() => b,
            };
            let Ok(bytes) = body else {
                ok_fetch = false;
                break;
            };
            if bytes.len() < s.len {
                ok_fetch = false;
                break;
            }
            if limiter.acquire(s.len, &cancel).await.is_err() {
                ok_fetch = false;
                break;
            }
            buf[s.piece_offset..s.piece_offset + s.len].copy_from_slice(&bytes[..s.len]);
            received_bytes.fetch_add(s.len as u64, Ordering::Relaxed);
        }

        if !ok_fetch {
            shared.lock().unwrap().release_piece(idx, true);
            consecutive_failures += 1;
            continue;
        }

        let verified = {
            let st = shared.lock().unwrap();
            if st.completed[idx] {
                true
            } else {
                verify_piece(&plan, piece, &buf, &st.v2_piece_hashes)
            }
        };
        if verified {
            consecutive_failures = 0;
            let already = shared.lock().unwrap().completed[idx];
            if !already {
                if let Err(e) = write_piece_to_disk(&plan, piece, &buf) {
                    *fatal_error.lock().unwrap() = Some(e.to_string());
                    done_notify.notify_waiters();
                    return;
                }
            }
            let all_done = shared.lock().unwrap().mark_completed(idx, piece);
            if all_done {
                done_notify.notify_waiters();
                break;
            }
        } else {
            shared.lock().unwrap().release_piece(idx, false);
            consecutive_failures += 1;
        }
    }
}

fn build_webseed_url(base: &str, plan: &DownloadPlan, file_index: usize) -> String {
    if plan.single_file {
        if base.ends_with('/') {
            format!("{base}{}", encode_path_segments(&plan.raw_name))
        } else {
            base.to_string()
        }
    } else {
        let prefix = if base.ends_with('/') {
            base.to_string()
        } else {
            format!("{base}/")
        };
        format!(
            "{prefix}{}/{}",
            encode_path_segments(&plan.raw_name),
            encode_path_segments(&plan.file_rel_paths[file_index])
        )
    }
}

fn encode_path_segments(path: &str) -> String {
    path.split('/')
        .map(|seg| {
            let mut out = String::with_capacity(seg.len());
            for &b in seg.as_bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                    out.push(b as char);
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

struct ActivePiece {
    idx: usize,
    buf: Vec<u8>,
    next_off: usize,
    got: usize,
    pending_blocks: Vec<(u32, u32)>,
    is_endgame: bool,
}

#[allow(clippy::too_many_arguments)]
async fn run_peer_worker(
    addr: SocketAddr,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    plan: Arc<DownloadPlan>,
    shared: Arc<Mutex<SharedState>>,
    done_notify: Arc<Notify>,
    cancel: CancellationToken,
    received_bytes: Arc<AtomicU64>,
    fatal_error: Arc<Mutex<Option<String>>>,
    limiter: BandwidthLimiter,
    proxy_url: Option<&str>,
    pex_tx: Option<mpsc::UnboundedSender<SocketAddr>>,
    active_peers: Arc<AtomicUsize>,
) -> Result<()> {
    let mut conn = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        c = PeerConn::connect(addr, info_hash, peer_id, plan.pieces.len(), proxy_url) => c?,
    };
    // Count only completed handshakes. Release on errors, cancellation and normal exit.
    struct OnlinePeer(Arc<AtomicUsize>);
    impl Drop for OnlinePeer {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Relaxed);
        }
    }
    active_peers.fetch_add(1, Ordering::Relaxed);
    let _online = OnlinePeer(active_peers);
    conn.send_interested().await?;

    if plan.is_v2_only {
        let pending: Vec<(usize, [u8; 32], usize)> = {
            let st = shared.lock().unwrap();
            st.v2_pending_roots
                .iter()
                .filter_map(|&fi| plan.v2_roots.get(&fi).map(|&(r, cnt)| (fi, r, cnt)))
                .collect()
        };
        let base_layer = (plan.piece_length / BLOCK_SIZE).max(1).trailing_zeros();
        for (_fi, root, cnt) in pending {
            let req_len = (cnt as u32).next_power_of_two();
            let _ = conn.send_hash_request(root, base_layer, 0, req_len, 0).await;
        }
    }

    let mut tracked_avail = vec![false; plan.pieces.len()];
    let mut attempted_endgame = HashSet::<usize>::new();
    let mut current: Option<ActivePiece> = None;

    let res: Result<()> = async {
        loop {
            if cancel.is_cancelled() {
                break;
            }

            // If another peer won our current Endgame piece, send BEP 3 Cancel (msg 8) immediately!
            if let Some(ref cur) = current
                && cur.is_endgame
                && shared.lock().unwrap().completed[cur.idx]
            {
                for &(begin, len) in &cur.pending_blocks {
                    let _ = conn.send_cancel(cur.idx as u32, begin, len).await;
                }
                let idx = cur.idx;
                current = None;
                shared.lock().unwrap().release_piece(idx, false);
            }

            // Pick a piece via Rarest-First (or Endgame Mode when <= 5 pieces remain)
            if !conn.choked && current.is_none() {
                let picked = {
                    let mut st = shared.lock().unwrap();
                    st.pick_piece_for_peer(&plan, |i| conn.has_piece(i), &attempted_endgame)
                };
                if let Some((idx, is_eg)) = picked {
                    if is_eg {
                        attempted_endgame.insert(idx);
                    }
                    let plen = plan.pieces[idx].length;
                    current = Some(ActivePiece {
                        idx,
                        buf: vec![0u8; plen],
                        next_off: 0,
                        got: 0,
                        pending_blocks: Vec::new(),
                        is_endgame: is_eg,
                    });
                }
            }

            // Pipeline up to 8 16-KiB block requests
            if !conn.choked
                && let Some(ref mut cur) = current
            {
                while cur.pending_blocks.len() < 8 && cur.next_off < cur.buf.len() {
                    let len = (cur.buf.len() - cur.next_off).min(BLOCK_SIZE);
                    let begin = cur.next_off as u32;
                    conn.send_request(cur.idx as u32, begin, len as u32).await?;
                    cur.pending_blocks.push((begin, len as u32));
                    cur.next_off += len;
                }
            }

            let msg = tokio::select! {
                _ = cancel.cancelled() => break,
                m = conn.read_msg(Duration::from_secs(15)) => m?,
            };
            match msg {
                PeerMsg::Bitfield(_) => {
                    let mut st = shared.lock().unwrap();
                    for (i, &has) in conn.bitfield.iter().enumerate() {
                        if has && !tracked_avail[i] {
                            tracked_avail[i] = true;
                            st.availability[i] = st.availability[i].saturating_add(1);
                        }
                    }
                }
                PeerMsg::Have(idx) => {
                    let i = idx as usize;
                    if i < tracked_avail.len() && !tracked_avail[i] {
                        tracked_avail[i] = true;
                        let mut st = shared.lock().unwrap();
                        st.availability[i] = st.availability[i].saturating_add(1);
                    }
                }
                PeerMsg::Piece { index, begin, data } => {
                    limiter.acquire(data.len(), &cancel).await?;
                    received_bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                    let mut finished = None;
                    if let Some(ref mut cur) = current
                        && cur.idx == index as usize
                    {
                        cur.pending_blocks.retain(|&(b, _)| b != begin);
                        let start = begin as usize;
                        if start + data.len() <= cur.buf.len() {
                            cur.buf[start..start + data.len()].copy_from_slice(&data);
                            cur.got += data.len();
                            if cur.got >= cur.buf.len() {
                                finished = current.take();
                            }
                        }
                    }
                    if let Some(done_piece) = finished {
                        let idx = done_piece.idx;
                        let piece = &plan.pieces[idx];
                        let (already, ok) = {
                            let st = shared.lock().unwrap();
                            if st.completed[idx] {
                                (true, true)
                            } else {
                                (false, verify_piece(&plan, piece, &done_piece.buf, &st.v2_piece_hashes))
                            }
                        };
                        if ok {
                            if !already {
                                if let Err(e) = write_piece_to_disk(&plan, piece, &done_piece.buf) {
                                    *fatal_error.lock().unwrap() = Some(e.to_string());
                                    done_notify.notify_waiters();
                                    return Err(e);
                                }
                            }
                            let all_done = shared.lock().unwrap().mark_completed(idx, piece);
                            if all_done {
                                done_notify.notify_waiters();
                                break;
                            }
                        } else {
                            shared.lock().unwrap().release_piece(idx, false);
                        }
                    }
                }
                PeerMsg::Hashes { root, hashes, .. } => {
                    let mut st = shared.lock().unwrap();
                    let matched_fi = plan
                        .v2_roots
                        .iter()
                        .find(|&(_, &(r, _))| r == root)
                        .map(|(&fi, &(_, cnt))| (fi, cnt));
                    if let Some((fi, cnt)) = matched_fi
                        && hashes.len() >= cnt
                    {
                        let leaf_hashes = hashes[..cnt].to_vec();
                        if merkle_collapse(leaf_hashes.clone()) == root {
                            st.v2_piece_hashes.insert(fi, leaf_hashes);
                            st.v2_pending_roots.remove(&fi);
                        }
                    }
                }
                PeerMsg::Extended {
                    ext_id: EXT_UT_PEX,
                    payload,
                } => {
                    if let Some(ref tx) = pex_tx {
                        for p in parse_pex_peers(&payload) {
                            if !p.ip().is_loopback() && !p.ip().is_unspecified() {
                                let _ = tx.send(p);
                            }
                        }
                    }
                }
                PeerMsg::Choke => {
                    if let Some(cur) = current.take() {
                        shared.lock().unwrap().release_piece(cur.idx, true);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
    .await;

    // Clean up peer availability & return any unfinished piece
    {
        let mut st = shared.lock().unwrap();
        if let Some(cur) = current.take() {
            st.release_piece(cur.idx, true);
        }
        for (i, had) in tracked_avail.into_iter().enumerate() {
            if had {
                st.availability[i] = st.availability[i].saturating_sub(1);
            }
        }
    }
    res
}

#[cfg(test)]
mod speed_tests {
    use super::*;

    #[test]
    fn idle_decay_uses_elapsed_time_instead_of_poll_count() {
        for (seconds, expected) in [(0, 800.), (2, 800.), (3, 400.), (4, 0.), (90, 0.)] {
            assert_eq!(idle_speed(800., Duration::from_secs(seconds)), expected);
        }
    }
}
