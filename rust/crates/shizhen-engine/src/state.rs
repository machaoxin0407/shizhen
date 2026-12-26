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
}

impl StateStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            recovered: false,
        }
    }

    fn path_name(&self) -> PathBuf {
        self.directory.join("state.json")
    }

    pub fn load(&mut self, default_directory: &str) -> LocalState {
        let mut state = LocalState::default();
        let path = self.path_name();
        if path.exists() {
            match fs::read(&path).ok().and_then(|b| serde_json::from_slice::<LocalState>(&b).ok()) {
                Some(s) => state = s,
                None => {
                    let backup = self
                        .directory
                        .join(format!("state-invalid-{}.json", Utc::now().format("%Y%m%d%H%M%S%3f")));
                    let _ = fs::rename(&path, backup);
                    self.recovered = true;
                }
            }
        }
        let s = &mut state.settings;
        if s.directory.is_empty() || !Path::new(&s.directory).is_absolute() {
            s.directory = default_directory.to_string();
        }
        s.concurrency = s.concurrency.clamp(1, 5);
        s.direct_threads = s.direct_threads.clamp(1, 8);
        if !matches!(s.preferred_pixels, 0 | 2160 | 1440 | 1080 | 720 | 480 | 360 | -1 | -2 | -3) {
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

    pub fn save(&self, settings: &Preferences, jobs: &[Job]) -> std::io::Result<()> {
        fs::create_dir_all(&self.directory)?;
        let path = self.path_name();
        let tmp = self.directory.join("state.json.tmp");
        let payload = LocalState {
            settings: settings.clone(),
            jobs: jobs.to_vec(),
        };
        let bytes = serde_json::to_vec(&payload)?;
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }
}

fn valid_source(job: &Job) -> bool {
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
