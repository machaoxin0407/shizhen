//! Profile-scoped local RPC. No HTTP listener, no URLs or cookies in status replies.
use serde::{Deserialize, Serialize};
use shizhen_model::{Job, Phase, Transfer};
use std::path::Path;
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
pub enum Request {
    Submit(Box<Job>, bool),
    List,
    Status(Uuid),
    Control(Uuid, Action),
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Pause,
    Resume,
    Cancel,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub job_id: Uuid,
    pub title: String,
    pub phase: Phase,
    pub percent: f64,
    pub bytes: u64,
    pub total: u64,
    pub total_estimated: bool,
    pub speed_bps: f64,
    pub eta_sec: u64,
    pub step: String,
    pub error: String,
    pub file_path: String,
    pub pixels: i32,
    pub duration: String,
    pub companions: Vec<String>,
}
impl Status {
    pub fn new(j: &Job, live: Option<Transfer>) -> Self {
        let t = live.unwrap_or_default();
        let done = j.phase == Phase::Completed;
        Self {
            job_id: j.id,
            title: j.title.clone(),
            phase: j.phase,
            percent: j.percent,
            bytes: if done { j.file_size } else { t.bytes },
            total: if done { j.file_size } else { t.total },
            total_estimated: t.total_estimated,
            speed_bps: t.speed,
            eta_sec: t.eta,
            step: t.step,
            error: j.error.clone(),
            file_path: j.file_path.clone(),
            pixels: j.saved_pixels,
            duration: j.saved_duration.clone(),
            companions: j.companion_files.clone(),
        }
    }
}

pub type Reply = Result<Vec<Status>, String>;

#[cfg(windows)]
pub mod local {
    use super::*;
    use std::{fs, io, sync::Arc, time::Duration};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
    use tokio::time::{sleep, timeout};
    const FILE: &str = "desktop-queue-v1.json";
    const MAX: usize = 4 * 1024 * 1024;
    const LIMIT: Duration = Duration::from_secs(15);
    fn pipe(id: Uuid) -> String {
        format!(r"\\.\pipe\shizhen-{}", id.simple())
    }

    async fn send<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
        let b = serde_json::to_vec(msg)?;
        if b.len() > MAX {
            return Err(io::Error::other("队列消息过大"));
        }
        w.write_u32(b.len() as u32).await?;
        w.write_all(&b).await
    }
    async fn recv<R: AsyncRead + Unpin, T: serde::de::DeserializeOwned>(
        r: &mut R,
    ) -> io::Result<T> {
        let n = r.read_u32().await? as usize;
        if n > MAX {
            return Err(io::Error::other("队列消息过大"));
        }
        let mut b = vec![0; n];
        r.read_exact(&mut b).await?;
        Ok(serde_json::from_slice(&b)?)
    }

    pub async fn serve(
        dir: &Path,
        dispatch: impl Fn(Request) -> Reply + Send + Sync + 'static,
    ) -> io::Result<()> {
        let (id, key) = (Uuid::new_v4(), Uuid::new_v4());
        let name = pipe(id);
        let mut server = ServerOptions::new()
            .reject_remote_clients(true)
            .first_pipe_instance(true)
            .create(&name)?;
        let tmp = dir.join(format!("queue-{id}.tmp"));
        fs::write(&tmp, serde_json::to_vec(&(id, key))?)?;
        fs::rename(tmp, dir.join(FILE))?;
        let dispatch = Arc::new(dispatch);
        let slots = Arc::new(tokio::sync::Semaphore::new(32));
        loop {
            let permit = slots.clone().acquire_owned().await.unwrap();
            server.connect().await?;
            let next = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&name)?;
            let mut conn = std::mem::replace(&mut server, next);
            let handle = dispatch.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = timeout(LIMIT, async {
                    let (token, req): (Uuid, Request) = recv(&mut conn).await?;
                    if token != key {
                        return Ok(());
                    }
                    let result = handle(req);
                    send(&mut conn, &result).await?;
                    // Windows drops unread bytes if the server disconnects too soon.
                    conn.read_u8().await.map(|_| ())
                })
                .await;
            });
        }
    }

    // Only an absent endpoint BEFORE transmission permits independent execution.
    // Never re-submit a job after a lost reply.
    pub async fn call(dir: &Path, request: Request) -> Result<Option<Vec<Status>>, String> {
        let bytes = match fs::read(dir.join(FILE)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            v => v.map_err(|e| e.to_string())?,
        };
        let (id, key): (Uuid, Uuid) =
            serde_json::from_slice(&bytes).map_err(|_| "桌面队列配置无效")?;
        let name = pipe(id);
        timeout(LIMIT, async {
            let mut conn = loop {
                match ClientOptions::new().open(&name) {
                    Ok(c) => break c,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(e) if e.raw_os_error() == Some(231) => {
                        sleep(Duration::from_millis(40)).await
                    }
                    Err(e) => return Err(e.to_string()),
                }
            };
            send(&mut conn, &(key, request))
                .await
                .map_err(|e| e.to_string())?;
            let response: Reply = recv(&mut conn)
                .await
                .map_err(|_| "桌面连接中断，请查询队列确认任务状态")?;
            let _ = conn.write_u8(1).await;
            response.map(Some)
        })
        .await
        .map_err(|_| "桌面队列响应超时，请查询任务状态")?
    }
}

#[cfg(windows)]
pub use local::call;
#[cfg(not(windows))]
pub async fn call(_dir: &Path, _request: Request) -> Result<Option<Vec<Status>>, String> {
    Ok(None)
}
