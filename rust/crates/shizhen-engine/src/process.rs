use std::path::Path;
use std::process::Stdio;

use shizhen_model::{EngineError, Result};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::problems;

/// Ensures an entire spawned process tree (parent + all grandchildren such as `yt-dlp` -> `ffmpeg`/`qjs`)
/// is terminated atomically when cancelled or dropped — zero orphaned processes.
pub struct ProcessTreeGuard {
    #[cfg(windows)]
    job: isize,
    #[cfg(unix)]
    pgid: i32,
}

impl ProcessTreeGuard {
    #[cfg(windows)]
    pub fn attach(pid: u32) -> Option<Self> {
        unsafe {
            let job = win_job::CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job == 0 {
                return None;
            }
            let mut info = win_job::JobObjectExtendedLimitInformation::default();
            info.basic.limit_flags = win_job::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = win_job::SetInformationJobObject(
                job,
                win_job::JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const win_job::JobObjectExtendedLimitInformation).cast(),
                std::mem::size_of::<win_job::JobObjectExtendedLimitInformation>() as u32,
            );
            if ok == 0 {
                win_job::CloseHandle(job);
                return None;
            }
            let proc = win_job::OpenProcess(
                win_job::PROCESS_SET_QUOTA | win_job::PROCESS_TERMINATE,
                0,
                pid,
            );
            if proc == 0 {
                win_job::CloseHandle(job);
                return None;
            }
            let assigned = win_job::AssignProcessToJobObject(job, proc);
            win_job::CloseHandle(proc);
            if assigned == 0 {
                win_job::CloseHandle(job);
                return None;
            }
            Some(Self { job })
        }
    }

    #[cfg(unix)]
    pub fn attach(pid: u32) -> Option<Self> {
        Some(Self { pgid: pid as i32 })
    }

    #[cfg(not(any(windows, unix)))]
    pub fn attach(_pid: u32) -> Option<Self> {
        None
    }

    pub fn terminate(&mut self) {
        #[cfg(windows)]
        if self.job != 0 {
            unsafe {
                win_job::TerminateJobObject(self.job, 1);
                win_job::CloseHandle(self.job);
            }
            self.job = 0;
        }
        #[cfg(unix)]
        if self.pgid > 0 {
            unsafe {
                libc::kill(-self.pgid, libc::SIGKILL);
            }
            self.pgid = 0;
        }
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.job != 0 {
            unsafe {
                // Closing a handle with JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE kills every remaining descendant.
                win_job::CloseHandle(self.job);
            }
            self.job = 0;
        }
        #[cfg(unix)]
        if self.pgid > 0 {
            unsafe {
                libc::kill(-self.pgid, libc::SIGKILL);
            }
            self.pgid = 0;
        }
    }
}

#[cfg(windows)]
mod win_job {
    pub const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
    pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    pub const PROCESS_TERMINATE: u32 = 0x0001;
    pub const PROCESS_SET_QUOTA: u32 = 0x0100;

    #[repr(C)]
    #[derive(Default)]
    pub struct JobObjectBasicLimitInformation {
        pub per_process_user_time_limit: i64,
        pub per_job_user_time_limit: i64,
        pub limit_flags: u32,
        pub minimum_working_set_size: usize,
        pub maximum_working_set_size: usize,
        pub active_process_limit: u32,
        pub affinity: usize,
        pub priority_class: u32,
        pub scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct IoCounters {
        pub read_operation_count: u64,
        pub write_operation_count: u64,
        pub other_operation_count: u64,
        pub read_transfer_count: u64,
        pub write_transfer_count: u64,
        pub other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct JobObjectExtendedLimitInformation {
        pub basic: JobObjectBasicLimitInformation,
        pub io_info: IoCounters,
        pub process_memory_limit: usize,
        pub job_memory_limit: usize,
        pub peak_process_memory_used: usize,
        pub peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn CreateJobObjectW(
            lp_job_attributes: *const std::ffi::c_void,
            lp_name: *const u16,
        ) -> isize;
        pub fn SetInformationJobObject(
            h_job: isize,
            job_object_information_class: u32,
            lp_job_object_information: *const std::ffi::c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        pub fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32)
        -> isize;
        pub fn AssignProcessToJobObject(h_job: isize, h_process: isize) -> i32;
        pub fn TerminateJobObject(h_job: isize, u_exit_code: u32) -> i32;
        pub fn CloseHandle(h_object: isize) -> i32;
    }
}

pub async fn run_process(
    program: &Path,
    args: &[String],
    handle_line: Option<&mut (dyn FnMut(&str) + Send)>,
    limit: usize,
) -> Result<String> {
    run_process_cancellable(program, args, handle_line, limit, CancellationToken::new()).await
}

pub async fn run_process_cancellable(
    program: &Path,
    args: &[String],
    mut handle_line: Option<&mut (dyn FnMut(&str) + Send)>,
    limit: usize,
    cancel: CancellationToken,
) -> Result<String> {
    if cancel.is_cancelled() {
        return Err(EngineError::msg("已暂停下载。"));
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("DENO_NO_UPDATE_CHECK", "1")
        .env("NO_COLOR", "1")
        .kill_on_drop(true);
    if let Some(dir) = program.parent()
        && !dir.as_os_str().is_empty()
    {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW so child engines never flash a console window.
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd.spawn().map_err(|_| {
        EngineError::msg(format!(
            "无法启动 {}。请检查程序目录是否完整。",
            program.file_name().and_then(|s| s.to_str()).unwrap_or("引擎")
        ))
    })?;
    let mut tree_guard = child.id().and_then(ProcessTreeGuard::attach);

    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();

    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut buf = String::new();
        while let Ok(Some(line)) = reader.next_line().await {
            if buf.len() > 16000 {
                buf.clear();
            }
            buf.push_str(&line);
            buf.push('\n');
        }
        buf
    });

    let mut out_reader = BufReader::new(stdout).lines();
    let mut output = String::new();
    let mut oversized = false;
    let mut cancelled = false;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                cancelled = true;
                if let Some(ref mut g) = tree_guard {
                    g.terminate();
                }
                let _ = child.kill().await;
                break;
            }
            line_res = out_reader.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        if let Some(cb) = handle_line.as_mut() {
                            cb(&line);
                        } else if output.len() + line.len() > limit {
                            oversized = true;
                            if let Some(ref mut g) = tree_guard {
                                g.terminate();
                            }
                            let _ = child.kill().await;
                            break;
                        } else {
                            output.push_str(&line);
                            output.push('\n');
                        }
                    }
                    _ => break,
                }
            }
        }
    }

    let status = tokio::select! {
        _ = cancel.cancelled() => {
            if let Some(ref mut g) = tree_guard {
                g.terminate();
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(EngineError::msg("已暂停下载。"));
        }
        st = child.wait() => st.map_err(|_| EngineError::msg("等待引擎退出失败。"))?,
    };
    let errors = stderr_task.await.unwrap_or_default();

    if cancelled {
        return Err(EngineError::msg("已暂停下载。"));
    }
    if oversized {
        return Err(EngineError::msg("视频信息过大，请尝试单条视频链接。"));
    }
    if !status.success() {
        return Err(problems::from_engine(&errors));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn windows_job_struct_size_matches_sdk() {
        assert_eq!(
            std::mem::size_of::<super::win_job::JobObjectExtendedLimitInformation>(),
            144
        );
    }
}
