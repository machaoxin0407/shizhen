//! Two-process update. The installed executable is also the helper; the downloaded
//! executable is only started after signature validation and a successful swap.
use super::{CURRENT, Update, unpack, verify};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const BAD_SIG: &str = "新版发布签名无效，请前往 GitHub 发布页核对。";
const PREFIX: &str = ".shizhen-upgrade-";
const EXE: &str = "拾帧.exe";
const DLL: &str = "WebView2Loader.dll";
const HELPER: &str = "apply.exe";
const WAIT: Duration = Duration::from_millis(100);

#[cfg(windows)]
pub(super) fn authenticate(update: &Update) -> Result<(), String> {
    use windows::Win32::Security::Cryptography::*;
    let digest = update.digest.as_ref().ok_or(BAD_SIG)?;
    let signature =
        hex::decode(update.signature.as_deref().ok_or(BAD_SIG)?).map_err(|_| BAD_SIG)?;
    if signature.len() != 64 {
        return Err(BAD_SIG.into());
    }
    let msg = format!(
        "shizhen-v{}-windows-x64.zip\n{}\n{digest}\n",
        update.version, update.size
    );
    let hash = Sha256::digest(msg.as_bytes());
    let public = hex::decode(include_str!("release-public.hex").trim()).map_err(|_| BAD_SIG)?;
    let mut key = BCRYPT_KEY_HANDLE::default();
    // The Windows ECDSA P-256 provider accepts the fixed-width r || s format.
    unsafe {
        BCryptImportKeyPair(
            BCRYPT_ECDSA_P256_ALG_HANDLE,
            None,
            BCRYPT_ECCPUBLIC_BLOB,
            &mut key,
            &public,
            0,
        )
        .ok()
        .map_err(|_| BAD_SIG)?;
        let result = BCryptVerifySignature(key, None, &hash, &signature, BCRYPT_FLAGS(0));
        let _ = BCryptDestroyKey(key);
        result.ok().map_err(|_| BAD_SIG.into())
    }
}
#[cfg(not(windows))]
pub(super) fn authenticate(_: &Update) -> Result<(), String> {
    Err(BAD_SIG.into())
}

fn work_dir(root: &Path, id: Uuid) -> PathBuf {
    root.join(format!("{PREFIX}{id}"))
}

pub(super) struct Ready {
    child: Child,
    folder: tempfile::TempDir,
}

impl Ready {
    pub(super) fn commit(self) -> io::Result<()> {
        let Self { mut child, folder } = self;
        if child.try_wait()?.is_some() {
            return Err(io::Error::other("helper stopped"));
        }
        if let Err(err) = fs::write(folder.path().join("go"), b"") {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        let _ = folder.keep();
        Ok(())
    }
    pub(super) fn abort(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn stage(
    update: Update,
    data: Vec<u8>,
    cancel: CancellationToken,
) -> Result<Ready, String> {
    let exe = std::env::current_exe().map_err(|_| "无法定位当前程序。")?;
    if exe.file_name() != Some(EXE.as_ref()) {
        return Err("请保留便携版的原始文件名「拾帧.exe」。".into());
    }
    let root = exe.parent().ok_or("无法定位安装目录。")?;
    let id = Uuid::new_v4();
    let prefix = format!("{PREFIX}{id}");
    let folder = tempfile::Builder::new()
        .prefix(&prefix)
        .rand_bytes(0)
        .tempdir_in(root)
        .map_err(|_| "无法写入程序目录，请将便携版移到有写入权限的位置。")?;
    let work = folder.path();
    let io_err = "无法准备升级文件，请检查磁盘空间和目录权限。";
    fs::write(work.join("package.zip"), data).map_err(|_| io_err)?;
    fs::write(
        work.join("release.json"),
        serde_json::to_vec(&update).map_err(|_| io_err)?,
    )
    .map_err(|_| io_err)?;
    fs::copy(&exe, work.join(HELPER)).map_err(|_| io_err)?;
    fs::copy(root.join(DLL), work.join(DLL)).map_err(|_| io_err)?;
    let mut child = Command::new(work.join(HELPER))
        .current_dir(work)
        .arg("--shizhen-upgrade-helper")
        .arg(std::process::id().to_string())
        .spawn()
        .map_err(|_| "无法启动升级助手，原程序未修改。")?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(45) && !cancel.is_cancelled() {
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        if work.join("ready").is_file() {
            return Ok(Ready { child, folder });
        }
        thread::sleep(WAIT);
    }
    let _ = child.kill();
    let _ = child.wait();
    if cancel.is_cancelled() {
        return Err(super::CANCELLED.into());
    }
    Err("升级包预检失败，请检查程序目录、文件完整性与可用空间。".into())
}

fn valid_file(rel: &Path) -> bool {
    let mut parts = rel.components();
    let Some(std::path::Component::Normal(top)) = parts.next() else {
        return false;
    };
    let Some(name) = top.to_str() else {
        return false;
    };
    if matches!(name, "licenses" | "sources") {
        return rel.components().count() > 1
            && parts.all(|p| matches!(p, std::path::Component::Normal(_)));
    }
    parts.next().is_none()
        && matches!(
            name,
            EXE | DLL
                | "shizhen-cli.exe"
                | "ENGINE-SETUP.txt"
                | "engines.json"
                | "SHA256SUMS.txt"
                | "SKILL.md"
                | "LICENSE"
                | "THIRD-PARTY.md"
        )
}

fn link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.is_symlink()
    }
}

fn collect(dir: &Path, base: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let m = fs::symlink_metadata(&path)?;
        if link(&m) {
            return Err(io::Error::other("link in payload"));
        }
        if m.is_dir() {
            collect(&path, base, files)?;
        } else {
            let rel = path.strip_prefix(base).map_err(io::Error::other)?;
            if !m.is_file() || !valid_file(rel) {
                return Err(io::Error::other("unexpected file"));
            }
            files.push(rel.to_owned());
        }
    }
    Ok(())
}

// Never move whole folders: the user's engine, settings, downloads and even
// unrelated files beside the program stay untouched.
fn preflight(base: &Path, files: &[PathBuf]) -> io::Result<()> {
    for rel in files {
        let mut at = base.to_owned();
        for part in rel.components() {
            at.push(part);
            match fs::symlink_metadata(&at) {
                Ok(meta) if link(&meta) || meta.is_file() != (at == base.join(rel)) => {
                    return Err(io::Error::other("unsafe destination"));
                }
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}
fn rename_retry(from: &Path, to: &Path) -> io::Result<()> {
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        match fs::rename(from, to) {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) && Instant::now() < until => {
                thread::sleep(WAIT)
            }
            result => return result,
        }
    }
}

struct Swap<'a> {
    root: &'a Path,
    old: &'a Path,
    replaced: Vec<(PathBuf, bool)>,
}
impl Swap<'_> {
    fn install(&mut self, stage: &Path, files: &[PathBuf]) -> io::Result<()> {
        preflight(self.root, files)?;
        for rel in files {
            let to = self.root.join(rel);
            let backup = self.old.join(rel);
            fs::create_dir_all(to.parent().unwrap())?;
            let existed = to.try_exists()?;
            if existed {
                fs::create_dir_all(backup.parent().unwrap())?;
                fs::copy(&to, &backup)?;
            }
            rename_retry(&stage.join(rel), &to)?;
            self.replaced.push((rel.clone(), existed));
        }
        Ok(())
    }
    fn rollback(&mut self) -> io::Result<()> {
        let mut status = Ok(());
        for (rel, existed) in self.replaced.drain(..).rev() {
            let to = self.root.join(&rel);
            let result = if existed {
                rename_retry(&self.old.join(&rel), &to)
            } else {
                fs::remove_file(to)
            };
            if let Err(e) = result {
                status = Err(e)
            }
        }
        status
    }
}

#[cfg(windows)]
fn wait_parent(pid: u32, work: &Path) -> io::Result<()> {
    use windows::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    let handle =
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.map_err(io::Error::other)?;
    let result = (|| {
        fs::write(work.join("ready"), b"")?;
        loop {
            let status = unsafe { WaitForSingleObject(handle, 500) };
            if status == WAIT_OBJECT_0 && work.join("go").is_file() {
                return Ok(());
            }
            if status != WAIT_TIMEOUT {
                return Err(io::Error::other("no handoff"));
            }
        }
    })();
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}
#[cfg(not(windows))]
fn wait_parent(_: u32, _: &Path) -> io::Result<()> {
    Err(io::Error::other("Windows only"))
}

fn start(root: &Path, id: Uuid, rollback: bool) -> io::Result<Child> {
    Command::new(root.join(EXE))
        .current_dir(root)
        .env("SHIZHEN_UPGRADE_SESSION", id.to_string())
        .env(
            "SHIZHEN_UPGRADE_RESULT",
            if rollback { "rollback" } else { "updated" },
        )
        .spawn()
}
fn helper() -> io::Result<()> {
    let invalid = || io::Error::other("invalid update session");
    let exe = std::env::current_exe()?;
    let work = exe.parent().ok_or_else(invalid)?;
    let root = work.parent().ok_or_else(invalid)?;
    let id = work
        .file_name()
        .and_then(|p| p.to_str())
        .and_then(|s| s.strip_prefix(PREFIX))
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or_else(invalid)?;
    if work != work_dir(root, id)
        || exe != work.join(HELPER)
        || fs::read(root.join(EXE))? != fs::read(&exe)?
    {
        return Err(invalid());
    }
    let pid = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)?;
    let update: Update = serde_json::from_slice(&fs::read(work.join("release.json"))?)?;
    if semver::Version::parse(&update.version).map_err(|_| invalid())?
        <= semver::Version::parse(CURRENT).unwrap()
    {
        return Err(invalid());
    }
    authenticate(&update).map_err(io::Error::other)?;
    let data = fs::read(work.join("package.zip"))?;
    verify(&data, &update).map_err(io::Error::other)?;
    let slug = format!("shizhen-v{}-windows-x64", update.version);
    let payload = unpack(data, work, &slug, &CancellationToken::new())?;
    let mut files = Vec::new();
    collect(&payload, &payload, &mut files)?;
    files.sort_by_key(|p| p == Path::new(EXE));
    preflight(root, &files)?;
    // The queue may take hours to drain. Keep the hashes in helper memory
    // and verify again before launching, not just at extraction time.
    let hashes = files
        .iter()
        .map(|path| fs::read(payload.join(path)).map(Sha256::digest))
        .collect::<io::Result<Vec<_>>>()?;
    wait_parent(pid, work)?;

    let old = work.join("previous");
    let mut tx = Swap {
        root,
        old: &old,
        replaced: Vec::new(),
    };
    let result = tx.install(&payload, &files).and_then(|_| {
        for (file, expected) in files.iter().zip(hashes) {
            if Sha256::digest(fs::read(root.join(file))?) != expected {
                return Err(invalid());
            }
        }
        start(root, id, false)
    });
    let mut rollback = true;
    if let Ok(mut next) = result {
        let started = Instant::now();
        loop {
            if work.join("started").is_file() {
                rollback = false;
                break;
            }
            if next.try_wait()?.is_some() {
                break;
            }
            // Never kill a live window that could already be accepting jobs.
            if started.elapsed() > Duration::from_secs(60) {
                return Err(io::Error::other("startup unconfirmed"));
            }
            thread::sleep(WAIT);
        }
    }
    if rollback {
        tx.rollback()?;
        start(root, id, true)?;
    }
    if old.is_dir() {
        fs::remove_dir_all(old)?;
    }
    fs::remove_dir_all(payload)?;
    fs::write(work.join("done"), b"")?;
    Ok(())
}
pub(super) fn run() -> i32 {
    if helper().is_ok() { 0 } else { 1 }
}

pub(super) fn acknowledge() -> Option<String> {
    let id = std::env::var("SHIZHEN_UPGRADE_SESSION")
        .ok()?
        .parse::<Uuid>()
        .ok()?;
    let exe = std::env::current_exe().ok()?;
    let work = work_dir(exe.parent()?, id);
    if !work.join("go").is_file() || !work.join(HELPER).is_file() {
        return None;
    }
    fs::write(work.join("started"), b"").ok()?;
    thread::spawn(move || {
        for _ in 0..300 {
            thread::sleep(WAIT);
            if !work.join("done").is_file() {
                continue;
            }
            if fs::remove_file(work.join(HELPER)).is_err() {
                continue;
            }
            for file in [
                "ready",
                "go",
                "started",
                "done",
                "package.zip",
                "release.json",
                DLL,
            ] {
                let _ = fs::remove_file(work.join(file));
            }
            let _ = fs::remove_dir(&work);
            break;
        }
    });
    std::env::var("SHIZHEN_UPGRADE_RESULT").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths_and_side_files() {
        for name in [
            "engine/ffmpeg.exe",
            "engine-cache/data",
            "state.json",
            "licenses/../state.json",
            "other.exe",
            "video.mp4",
        ] {
            assert!(!valid_file(Path::new(name)));
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old = root.join("old");
        let stage = root.join("payload");
        fs::create_dir(&stage).unwrap();
        fs::create_dir(root.join("engine")).unwrap();
        fs::write(root.join("engine/ffmpeg.exe"), "custom").unwrap();
        fs::write(root.join("state.json"), "history").unwrap();
        fs::write(root.join(EXE), "old").unwrap();
        fs::write(stage.join(EXE), "new").unwrap();
        fs::write(stage.join("LICENSE"), "new").unwrap();
        let mut tx = Swap {
            root,
            old: &old,
            replaced: vec![],
        };
        assert!(
            tx.install(&stage, &[EXE.into(), "LICENSE".into(), DLL.into()])
                .is_err()
        );
        assert_eq!(fs::read(root.join(EXE)).unwrap(), b"new");
        tx.rollback().unwrap();
        assert_eq!(fs::read(root.join(EXE)).unwrap(), b"old");
        assert!(!root.join("LICENSE").exists());
        assert_eq!(fs::read(root.join("state.json")).unwrap(), b"history");
        assert_eq!(fs::read(root.join("engine/ffmpeg.exe")).unwrap(), b"custom");
    }
    #[cfg(windows)]
    #[test]
    fn locked_executable_preserves_old_install() {
        use std::os::windows::fs::OpenOptionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let stage = root.join("payload");
        let old = root.join("old");
        fs::create_dir(&stage).unwrap();
        for name in [EXE, DLL] {
            fs::write(root.join(name), "old").unwrap();
            fs::write(stage.join(name), "new").unwrap();
        }
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(root.join(EXE))
            .unwrap();
        let mut tx = Swap {
            root,
            old: &old,
            replaced: Vec::new(),
        };
        assert!(tx.install(&stage, &[DLL.into(), EXE.into()]).is_err());
        tx.rollback().unwrap();
        drop(lock);
        for name in [EXE, DLL] {
            assert_eq!(fs::read(root.join(name)).unwrap(), b"old");
        }
    }
}
