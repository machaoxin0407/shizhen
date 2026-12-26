use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use shizhen_model::{Job, LocalState, Phase, Preferences};
use shizhen_platforms::check_http_url;
use uuid::Uuid;

pub struct StateStore {
    directory: PathBuf,
    pub recovered: bool,
    seen: HashSet<Uuid>,
    pending_refresh: bool,
    last_change: Option<(std::time::SystemTime, u64)>,
}

impl StateStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            recovered: false,
            seen: HashSet::new(),
            pending_refresh: false,
            last_change: None,
        }
    }

    fn path_name(&self) -> PathBuf {
        self.directory.join("state.json")
    }

    pub fn load(&mut self, default_directory: &str) -> LocalState {
        let _lock = self.write_lock().ok();
        let mut state = LocalState::default();
        let path = self.path_name();
        if path.exists() {
            match fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<LocalState>(&b).ok())
            {
                Some(s) => state = s,
                None => {
                    let backup = self.directory.join(format!(
                        "state-invalid-{}.json",
                        Utc::now().format("%Y%m%d%H%M%S%3f")
                    ));
                    let _ = fs::rename(&path, backup);
                    self.recovered = true;
                }
            }
        }
        self.remember(&state.jobs);
        let s = &mut state.settings;
        if s.directory.is_empty() || !Path::new(&s.directory).is_absolute() {
            s.directory = default_directory.to_string();
        }
        s.concurrency = s.concurrency.clamp(1, 5);
        s.direct_threads = s.direct_threads.clamp(1, 8);
        if !matches!(
            s.preferred_pixels,
            0 | 2160 | 1440 | 1080 | 720 | 480 | 360 | -1 | -2 | -3
        ) {
            s.preferred_pixels = 0;
        }
        s.companions = s.companions.clone().normalize();
        s.normalize_cookies();

        let mut seen = HashSet::new();
        let mut cleaned = Vec::new();
        for mut job in state.jobs {
            if job.id == Uuid::nil()
                || job.title.is_empty()
                || job.directory.is_empty()
                || !Path::new(&job.directory).is_absolute()
                || !valid_source(&job)
                || !seen.insert(job.id)
            {
                continue;
            }
            if !matches!(job.phase, Phase::Completed | Phase::Failed | Phase::Paused) {
                job.phase = Phase::Paused;
            }
            if job.phase == Phase::Completed && job.file_path.trim().is_empty() {
                job.phase = Phase::Paused;
            }
            if let Some(ref clip) = job.clip
                && !clip.is_valid()
            {
                job.clip = None;
            }
            if let Some(comp) = job.companions.take() {
                job.companions = Some(comp.normalize());
            }
            job.percent = job.percent.clamp(0.0, 100.0);
            cleaned.push(job);
        }
        state.jobs = cleaned;
        state
    }

    fn write_lock(&self) -> std::io::Result<fs::File> {
        fs::create_dir_all(&self.directory)?;
        let file = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.directory.join("state.lock"))?;
        file.lock()?;
        Ok(file)
    }

    fn revision(&self) -> Option<(std::time::SystemTime, u64)> {
        let meta = fs::metadata(self.path_name()).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    fn remember(&mut self, jobs: &[Job]) {
        self.seen = jobs.iter().map(|j| j.id).collect();
        self.last_change = self.revision();
    }

    // Read the unmodified snapshot: startup recovery would turn running jobs into Paused.
    fn read_current(&self) -> std::io::Result<LocalState> {
        match fs::read(self.path_name()) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LocalState::default()),
            Err(e) => Err(e),
        }
    }

    fn write(&self, settings: &Preferences, jobs: &[Job]) -> std::io::Result<()> {
        let tmp = self.directory.join(format!("state-{}.tmp", Uuid::new_v4()));
        let payload = LocalState {
            settings: settings.clone(),
            jobs: jobs.iter().filter(|j| !j.transient).cloned().collect(),
        };
        let result = fs::write(&tmp, serde_json::to_vec(&payload)?)
            .and_then(|_| fs::rename(&tmp, self.path_name()));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    // A standalone CLI owns just its completed row, never settings or queue state.
    pub fn append_completed(&self, job: Job) -> std::io::Result<()> {
        if job.phase != Phase::Completed || job.transient {
            return Err(std::io::Error::other("invalid history row"));
        }
        let _lock = self.write_lock()?;
        let mut disk = self.read_current()?;
        if disk.jobs.iter().all(|j| j.id != job.id) {
            disk.jobs.insert(0, job);
            self.write(&disk.settings, &disk.jobs)?;
        }
        Ok(())
    }

    // Only import completions not previously seen by this desktop. A known ID
    // absent from the UI was intentionally deleted and must never be restored.
    fn merge(&self, jobs: &mut Vec<Job>) -> std::io::Result<bool> {
        let mut ids = self.seen.clone();
        ids.extend(jobs.iter().map(|j| j.id));
        let added: Vec<_> = self
            .read_current()?
            .jobs
            .into_iter()
            .filter(|j| {
                j.phase == Phase::Completed
                    && ids.insert(j.id)
                    && valid_source(j)
                    && !j.file_path.is_empty()
                    && Path::new(&j.directory).is_absolute()
            })
            .collect();
        if added.is_empty() {
            return Ok(false);
        }
        jobs.splice(0..0, added);
        Ok(true)
    }

    pub fn refresh(&mut self, jobs: &mut Vec<Job>) -> std::io::Result<bool> {
        if self.revision() == self.last_change {
            return Ok(std::mem::take(&mut self.pending_refresh));
        }
        let _lock = self.write_lock()?;
        let changed = self.merge(jobs)?;
        self.seen.extend(jobs.iter().map(|j| j.id));
        self.last_change = self.revision();
        Ok(std::mem::take(&mut self.pending_refresh) || changed)
    }

    pub fn save_snapshot(
        &mut self,
        settings: &Preferences,
        jobs: &mut Vec<Job>,
    ) -> std::io::Result<()> {
        let _lock = self.write_lock()?;
        self.pending_refresh |= self.merge(jobs)?;
        self.write(settings, jobs)?;
        self.remember(jobs);
        Ok(())
    }

    pub fn save(&mut self, settings: &Preferences, jobs: &[Job]) -> std::io::Result<()> {
        self.save_snapshot(settings, &mut jobs.to_vec())
    }
}

// Prevent a desktop launched mid-download from reclaiming a CLI work directory.
pub fn work_guard(dir: &Path, cleanup: bool) -> std::io::Result<fs::File> {
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("workers.lock"))?;
    if cleanup {
        file.try_lock()?;
    } else {
        file.lock_shared()?;
    }
    Ok(file)
}

pub fn valid_source(job: &Job) -> bool {
    if job.source.is_magnet() {
        !job.source.from_page
            && job.source.item.is_none()
            && job.quality.selector == "magnet"
            && job
                .magnet
                .as_ref()
                .is_some_and(|m| !m.indices.is_empty() && m.indices.len() <= 10000)
    } else {
        job.magnet.is_none() && check_http_url(&job.source.url).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn racing_appends_keep_settings_and_never_revive_deleted_rows() {
        let dir = std::env::temp_dir().join(format!("history-{}", Uuid::new_v4()));
        let mut desktop = StateStore::new(&dir);
        let mut snapshot = desktop.load(&dir.to_string_lossy());
        let mut job: Job = serde_json::from_value(serde_json::json!({
            "Title":"manual","Source":{"Url":"https://example.com/a.zip"},"Directory":dir,
            "Quality":{"Selector":"direct","Kind":"File"},"Phase":"Downloading"
        }))
        .unwrap();
        snapshot.jobs.push(job.clone());
        snapshot.settings.concurrency = 4;
        desktop
            .save_snapshot(&snapshot.settings, &mut snapshot.jobs)
            .unwrap();
        job.phase = Phase::Completed;
        job.file_path = dir.join("a.zip").to_string_lossy().into_owned();
        let threads: Vec<_> = (0..12)
            .map(|_| {
                let mut j = job.clone();
                j.id = Uuid::new_v4();
                let dir = dir.clone();
                std::thread::spawn(move || StateStore::new(dir).append_completed(j).unwrap())
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let disk = desktop.read_current().unwrap();
        assert_eq!(disk.settings.concurrency, 4);
        assert_eq!(disk.jobs.len(), 13);
        assert_eq!(disk.jobs[12].phase, Phase::Downloading);
        snapshot.settings.concurrency = 2;
        desktop
            .save_snapshot(&snapshot.settings, &mut snapshot.jobs)
            .unwrap();
        assert!(desktop.refresh(&mut snapshot.jobs).unwrap());
        assert_eq!(snapshot.jobs.len(), 13);
        snapshot.jobs.retain(|j| j.phase != Phase::Completed);
        job.id = Uuid::new_v4();
        StateStore::new(&dir).append_completed(job.clone()).unwrap();
        desktop
            .save_snapshot(&snapshot.settings, &mut snapshot.jobs)
            .unwrap();
        let disk = desktop.read_current().unwrap();
        assert_eq!(disk.jobs.len(), 2);
        assert_eq!(disk.jobs[0].id, job.id);
        assert_eq!(disk.settings.concurrency, 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
