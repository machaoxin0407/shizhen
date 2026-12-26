use crate::{commands, state::AppState};
use shizhen_engine::queue::{Action, Reply, Request, Status, local};
use shizhen_model::Phase;
use std::{path::Path, sync::Arc};
use tauri::{AppHandle, Manager};

pub fn start(app: AppHandle, state: Arc<AppState>) {
    tauri::async_runtime::spawn(async move {
        let dir = state.data_dir.clone();
        if local::serve(&dir, move |req| dispatch(&app, &state, req))
            .await
            .is_err()
        {
            eprintln!("无法启动本机 MCP 队列服务");
        }
    });
}

fn dispatch(app: &AppHandle, state: &AppState, req: Request) -> Reply {
    let id = match req {
        Request::Submit(mut job, keep) => {
            let _guard = state.editing()?;
            if !shizhen_engine::state::valid_source(&job)
                || job.source.from_page
                || job.id.is_nil()
                || job.title.trim().is_empty()
                || !Path::new(&job.directory).is_absolute()
                || !Path::new(&job.directory).is_dir()
                || !job.file_path.is_empty()
                || !job.companion_files.is_empty()
            {
                return Err("无效的 MCP 下载请求".into());
            }
            job.phase = Phase::Queued;
            job.percent = 0.;
            job.mcp = true;
            job.transient = !keep;
            job.completed_at = None;
            job.error.clear();
            let j = commands::insert_job(app, state, *job, None)?;
            return Ok(vec![Status::new(&j, None)]);
        }
        Request::List => {
            let jobs = state.jobs.lock().unwrap();
            return Ok(jobs
                .iter()
                .filter(|j| j.mcp && j.phase != Phase::Completed)
                .map(|j| Status::new(j, state.live_transfer(j.id)))
                .collect());
        }
        Request::Status(id) => id,
        Request::Control(id, action) => {
            let phase = state
                .jobs
                .lock()
                .unwrap()
                .iter()
                .find(|j| j.mcp && j.id == id)
                .map(|j| j.phase)
                .ok_or("未找到对应的 MCP 任务")?;
            let managed = app.state::<Arc<AppState>>();
            match (action, phase) {
                (Action::Pause, Phase::Queued | Phase::Downloading | Phase::Processing) => {
                    commands::pause_job(app.clone(), managed, id.to_string())?;
                }
                (Action::Resume, Phase::Paused | Phase::Failed) => {
                    commands::resume_job(app.clone(), managed, id.to_string())?;
                }
                (Action::Cancel, p) if p != Phase::Completed => {
                    // Never ask the desktop to delete a finished output, even if it
                    // finishes while this request is crossing the process boundary.
                    let _guard = state.editing()?;
                    commands::remove_by_id(app, state, id, true, Some(false), true)?;
                    return Ok(vec![]);
                }
                _ => return Err("当前任务状态不支持该操作，请刷新进度".into()),
            }
            id
        }
    };
    let jobs = state.jobs.lock().unwrap();
    if let Some(j) = jobs.iter().find(|j| j.mcp && j.id == id) {
        return Ok(vec![Status::new(j, state.live_transfer(id))]);
    }
    if let Some((_, s)) = state.recent.lock().unwrap().get(&id) {
        return Ok(vec![s.clone()]);
    }
    Err("任务已取消、已移除或不属于 MCP".into())
}
