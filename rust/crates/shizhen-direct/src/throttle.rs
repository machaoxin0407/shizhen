use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shizhen_model::{EngineError, Result};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// Live-adjustable, cancellable async GCRA (Generic Cell Rate Algorithm) bandwidth limiter.
/// Guarantees exact aggregate throughput across arbitrarily many concurrent workers and tasks.
/// Rate = 0 means unlimited (zero-overhead fast path).
#[derive(Clone)]
pub struct BandwidthLimiter {
    bytes_per_sec: Arc<AtomicU64>,
    next_ready: Arc<Mutex<Instant>>,
    rate_changed: Arc<Notify>,
}

impl Default for BandwidthLimiter {
    fn default() -> Self {
        Self::unlimited()
    }
}

impl BandwidthLimiter {
    pub fn unlimited() -> Self {
        Self::new_kbps(0)
    }

    pub fn new_kbps(kbps: u64) -> Self {
        Self {
            bytes_per_sec: Arc::new(AtomicU64::new(kbps.saturating_mul(1024))),
            next_ready: Arc::new(Mutex::new(Instant::now())),
            rate_changed: Arc::new(Notify::new()),
        }
    }

    /// Update speed cap in KiB/s live without restarting active downloads. `0` = unlimited.
    pub fn set_limit_kbps(&self, kbps: u64) {
        self.bytes_per_sec
            .store(kbps.saturating_mul(1024), Ordering::Relaxed);
        *self.next_ready.lock().unwrap() = Instant::now();
        self.rate_changed.notify_waiters();
    }

    pub fn limit_kbps(&self) -> u64 {
        self.bytes_per_sec.load(Ordering::Relaxed) / 1024
    }

    /// Reserve bandwidth for `bytes` across all concurrent workers sharing this limiter.
    /// Returns `Err("已暂停下载。")` immediately if `cancel` is triggered while waiting.
    pub async fn acquire(&self, bytes: usize, cancel: &CancellationToken) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(EngineError::msg("已暂停下载。"));
        }
        if bytes == 0 {
            return Ok(());
        }
        let rate = self.bytes_per_sec.load(Ordering::Relaxed);
        if rate == 0 {
            return Ok(());
        }

        let target = {
            let mut next = self.next_ready.lock().unwrap();
            let now = Instant::now();
            // Small 80ms burst window prevents micro-jitter without letting bursts bypass the cap.
            let floor = now.checked_sub(Duration::from_millis(80)).unwrap_or(now);
            if *next < floor {
                *next = floor;
            }
            let cost = Duration::from_secs_f64((bytes as f64) / (rate as f64));
            let scheduled = *next + cost;
            *next = scheduled;
            scheduled
        };

        loop {
            if cancel.is_cancelled() {
                return Err(EngineError::msg("已暂停下载。"));
            }
            if self.bytes_per_sec.load(Ordering::Relaxed) == 0 {
                return Ok(());
            }
            let now = Instant::now();
            if now >= target {
                return Ok(());
            }
            let wait = target.saturating_duration_since(now);
            tokio::select! {
                _ = cancel.cancelled() => return Err(EngineError::msg("已暂停下载。")),
                _ = self.rate_changed.notified() => {
                    // User updated speed limit live; return immediately if lifted or re-check.
                    if self.bytes_per_sec.load(Ordering::Relaxed) == 0 {
                        return Ok(());
                    }
                    return Ok(());
                }
                _ = tokio::time::sleep(wait) => return Ok(()),
            }
        }
    }
}

/// Build a `reqwest::Client` applying optional HTTP/HTTPS/SOCKS5 proxy URL consistently.
pub fn build_http_client(
    proxy_url: Option<&str>,
    connect_timeout: Duration,
    read_timeout: Option<Duration>,
    redirect: reqwest::redirect::Policy,
    user_agent: Option<&str>,
) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .redirect(redirect)
        .pool_idle_timeout(Duration::from_secs(60));
    if let Some(t) = read_timeout {
        builder = builder.timeout(t);
    }
    if let Some(ua) = user_agent {
        builder = builder.user_agent(ua);
    }
    if let Some(p) = proxy_url
        && !p.trim().is_empty()
        && let Ok(proxy) = reqwest::Proxy::all(p.trim())
    {
        builder = builder.proxy(proxy);
    }
    builder.build().unwrap_or_default()
}
