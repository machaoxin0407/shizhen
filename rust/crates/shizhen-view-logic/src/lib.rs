//! Pure presentation & view-model logic for Shizhen (inspired by Argus's `argus-view-logic`).
//!
//! Deliberately has ZERO UI framework or OS bindings so all formatting, rolling throughput
//! telemetry, filtering, quality grouping, and inspector view models are fast, deterministic,
//! and 100% reusable across Tauri, GPUI, or CLI frontends.

use std::collections::VecDeque;

use serde::Serialize;
use shizhen_model::{Job, MediaKind, Phase, Quality, Transfer, display};

/// Fixed-capacity rolling speed buffer driving Argus-style continuous waveform graphs.
#[derive(Debug, Clone)]
pub struct SpeedRingBuffer {
    cap: usize,
    samples: VecDeque<f64>,
}

impl SpeedRingBuffer {
    pub fn new(cap: usize) -> Self {
        let cap = cap.max(8);
        let mut samples = VecDeque::with_capacity(cap);
        for _ in 0..cap {
            samples.push_back(0.0);
        }
        Self { cap, samples }
    }

    pub fn push(&mut self, bytes_per_sec: f64) {
        let clean = if bytes_per_sec.is_finite() && bytes_per_sec > 0.0 {
            bytes_per_sec
        } else {
            0.0
        };
        if self.samples.len() >= self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(clean);
    }

    pub fn samples(&self) -> Vec<f64> {
        self.samples.iter().copied().collect()
    }

    pub fn current(&self) -> f64 {
        self.samples.back().copied().unwrap_or(0.0)
    }

    pub fn peak(&self) -> f64 {
        self.samples
            .iter()
            .copied()
            .fold(0.0_f64, |a, b| a.max(b))
    }

    pub fn average_active(&self) -> f64 {
        let mut sum = 0.0;
        let mut n = 0usize;
        for &v in &self.samples {
            if v > 1.0 {
                sum += v;
                n += 1;
            }
        }
        if n == 0 { 0.0 } else { sum / n as f64 }
    }

    /// Clean human-friendly upper axis ceiling (like Argus performance charts).
    pub fn scale_ceiling(&self) -> f64 {
        let peak = self.peak();
        let target = (peak * 1.18).max(128.0 * 1024.0);
        const STEPS_KB: &[f64] = &[
            128.0, 256.0, 512.0, 1024.0, 2048.0, 5120.0, 10240.0, 20480.0, 51200.0, 102400.0,
            204800.0, 512000.0, 1048576.0,
        ];
        for &kb in STEPS_KB {
            let bps = kb * 1024.0;
            if bps >= target {
                return bps;
            }
        }
        target
    }
}

/// Split numeric value & unit so display numbers stay crisp with muted baseline units.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeedMetricVm {
    pub value: String,
    pub unit: String,
    pub raw_bps: f64,
}

pub fn format_speed_split(bps: f64) -> SpeedMetricVm {
    if !(bps.is_finite() && bps > 1.0) {
        return SpeedMetricVm {
            value: "0".into(),
            unit: "KB/s".into(),
            raw_bps: 0.0,
        };
    }
    const UNITS: [&str; 4] = ["B/s", "KB/s", "MB/s", "GB/s"];
    let mut v = bps;
    let mut idx = 0usize;
    while v >= 1024.0 && idx < UNITS.len() - 1 {
        v /= 1024.0;
        idx += 1;
    }
    let value = if idx == 0 || v >= 100.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    SpeedMetricVm {
        value,
        unit: UNITS[idx].into(),
        raw_bps: bps,
    }
}

pub fn format_eta(sec: u64) -> String {
    if sec == 0 {
        return String::new();
    }
    let h = sec / 3600;
    let m = (sec % 3600) / 60;
    let s = sec % 60;
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}分 {s}秒")
    } else {
        format!("{s}秒")
    }
}

pub fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "等待中",
        Phase::Downloading => "下载中",
        Phase::Processing => "整理合并",
        Phase::Pausing => "暂停中",
        Phase::Paused => "已暂停",
        Phase::Failed => "下载失败",
        Phase::Completed => "已完成",
    }
}

pub fn quality_main_label(q: &Quality) -> String {
    match q.effective_kind() {
        MediaKind::Magnet => "磁力 / 种子".into(),
        MediaKind::File => "直链文件".into(),
        MediaKind::Gallery => "图文相册".into(),
        MediaKind::Audio => match q.audio_format.as_str() {
            "mp3" => "MP3 音频".into(),
            "flac" => "FLAC 无损".into(),
            _ => "原始音轨".into(),
        },
        MediaKind::Video => {
            if q.convert_from > 0 {
                format!("{}p 转码", q.pixels)
            } else if q.pixels >= 2160 {
                "4K (2160p)".into()
            } else if q.pixels >= 1440 {
                "2K (1440p)".into()
            } else if q.pixels > 0 {
                format!("{}p", q.pixels)
            } else if q.kbps > 0 {
                format!("{} kbps", q.kbps)
            } else {
                "原始画质".into()
            }
        }
    }
}

pub fn quality_badge(q: &Quality) -> String {
    match q.effective_kind() {
        MediaKind::Audio => format!("纯音频 · {}", quality_main_label(q)),
        MediaKind::Video if q.pixels > 0 => {
            let base = if q.pixels >= 2160 {
                "4K".to_string()
            } else {
                format!("{}p", q.pixels)
            };
            let mut label = base;
            if q.fps >= 50 {
                label.push_str(&format!(" {}fps", q.fps));
            }
            if !q.codec.trim().is_empty() {
                label.push_str(" · ");
                label.push_str(q.codec.trim());
            }
            label
        }
        _ => quality_main_label(q),
    }
}

pub fn summarize_attachments(files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut tags = Vec::new();
    let has_img = files.iter().any(|f| {
        let low = f.to_ascii_lowercase();
        low.ends_with(".jpg")
            || low.ends_with(".jpeg")
            || low.ends_with(".png")
            || low.ends_with(".webp")
    });
    let has_danmaku = files.iter().any(|f| {
        let low = f.to_ascii_lowercase();
        low.contains("danmaku") && low.ends_with(".ass")
    });
    let has_sub = files.iter().any(|f| {
        let low = f.to_ascii_lowercase();
        low.ends_with(".srt") || low.ends_with(".vtt")
    });
    if has_img {
        tags.push("封面");
    }
    if has_danmaku {
        tags.push("弹幕");
    }
    if has_sub {
        tags.push("字幕");
    }
    if tags.is_empty() {
        format!("含 {} 个附件", files.len())
    } else {
        format!("含 {}", tags.join(" · "))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueDashboardVm {
    pub total_speed: SpeedMetricVm,
    pub peak_speed: SpeedMetricVm,
    pub avg_speed: SpeedMetricVm,
    pub scale_max_bps: f64,
    pub scale_label: String,
    pub samples: Vec<f64>,
    pub running: usize,
    pub queued: usize,
    pub paused: usize,
    pub failed: usize,
    pub completed: usize,
    pub active_total: usize,
    pub speed_limit_kbps: u64,
    pub speed_limit_label: String,
}

pub fn build_queue_dashboard(
    jobs: &[Job],
    ring: &SpeedRingBuffer,
    speed_limit_kbps: u64,
) -> QueueDashboardVm {
    let mut running = 0usize;
    let mut queued = 0usize;
    let mut paused = 0usize;
    let mut failed = 0usize;
    let mut completed = 0usize;
    for j in jobs {
        match j.phase {
            Phase::Downloading | Phase::Processing => running += 1,
            Phase::Queued => queued += 1,
            Phase::Paused | Phase::Pausing => paused += 1,
            Phase::Failed => failed += 1,
            Phase::Completed => completed += 1,
        }
    }
    let scale_max_bps = ring.scale_ceiling();
    let scale_split = format_speed_split(scale_max_bps);
    let speed_limit_label = if speed_limit_kbps > 0 {
        let s = format_speed_split((speed_limit_kbps as f64) * 1024.0);
        format!("{} {}", s.value, s.unit)
    } else {
        "不限速".into()
    };

    QueueDashboardVm {
        total_speed: format_speed_split(ring.current()),
        peak_speed: format_speed_split(ring.peak()),
        avg_speed: format_speed_split(ring.average_active()),
        scale_max_bps,
        scale_label: format!("{} {}", scale_split.value, scale_split.unit),
        samples: ring.samples(),
        running,
        queued,
        paused,
        failed,
        completed,
        active_total: running + queued + paused + failed,
        speed_limit_kbps,
        speed_limit_label,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityChipVm {
    pub index: usize,
    pub kind: MediaKind,
    pub label: String,
    pub sub: String,
    pub codec: String,
    pub fps_tag: String,
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QualityGroupsVm {
    pub recommended_idx: usize,
    pub videos: Vec<QualityChipVm>,
    pub audios: Vec<QualityChipVm>,
    pub others: Vec<QualityChipVm>,
}

pub fn pick_preferred_index(formats: &[Quality], preferred_pixels: i32) -> usize {
    if formats.is_empty() {
        return 0;
    }
    if preferred_pixels < 0 {
        let want = match preferred_pixels {
            -2 => "mp3",
            -3 => "flac",
            _ => "original",
        };
        if let Some(i) = formats
            .iter()
            .position(|q| q.effective_kind() == MediaKind::Audio && q.audio_format == want)
        {
            return i;
        }
    } else if preferred_pixels > 0
        && let Some(i) = formats.iter().position(|q| {
            q.effective_kind() == MediaKind::Video && q.pixels > 0 && q.pixels <= preferred_pixels
        })
    {
        return i;
    }
    0
}

pub fn group_qualities(formats: &[Quality], preferred_pixels: i32) -> QualityGroupsVm {
    let rec_idx = pick_preferred_index(formats, preferred_pixels);
    let mut videos = Vec::new();
    let mut audios = Vec::new();
    let mut others = Vec::new();

    for (idx, q) in formats.iter().enumerate() {
        let kind = q.effective_kind();
        let fps_tag = if kind == MediaKind::Video && q.fps >= 50 {
            format!("{}fps", q.fps)
        } else {
            String::new()
        };
        let mut sub_parts = Vec::new();
        if !q.container.trim().is_empty() {
            sub_parts.push(q.container.to_ascii_uppercase());
        }
        if q.bytes > 0 {
            let prefix = if q.estimated { "约 " } else { "" };
            sub_parts.push(format!("{prefix}{}", display::size(q.bytes as f64)));
        }
        let sub = if sub_parts.is_empty() {
            "自动封装".into()
        } else {
            sub_parts.join(" · ")
        };
        let chip = QualityChipVm {
            index: idx,
            kind,
            label: quality_main_label(q),
            sub,
            codec: q.codec.trim().to_owned(),
            fps_tag,
            recommended: idx == rec_idx && formats.len() > 1,
        };
        match kind {
            MediaKind::Video => videos.push(chip),
            MediaKind::Audio => audios.push(chip),
            _ => others.push(chip),
        }
    }
    QualityGroupsVm {
        recommended_idx: rec_idx,
        videos,
        audios,
        others,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryCountsVm {
    pub all: usize,
    pub video: usize,
    pub audio: usize,
    pub gallery: usize,
    pub file: usize,
    pub magnet: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletedItemVm {
    pub mcp: bool,
    pub id: String,
    pub title: String,
    pub author: String,
    pub site: String,
    pub kind: MediaKind,
    pub quality_badge: String,
    pub duration: String,
    pub file_size_label: String,
    pub completed_label: String,
    pub attachment_summary: String,
    pub file_path: String,
    pub thumbnail: String,
    pub companion_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletedViewVm {
    pub counts: CategoryCountsVm,
    pub items: Vec<CompletedItemVm>,
}

pub fn filter_completed(jobs: &[Job], kind_filter: &str, query: &str) -> CompletedViewVm {
    let mut counts = CategoryCountsVm {
        all: 0,
        video: 0,
        audio: 0,
        gallery: 0,
        file: 0,
        magnet: 0,
    };
    let q_low = query.trim().to_ascii_lowercase();
    let mut items = Vec::new();

    for j in jobs.iter().filter(|j| j.phase == Phase::Completed) {
        let kind = j.quality.effective_kind();
        counts.all += 1;
        match kind {
            MediaKind::Video => counts.video += 1,
            MediaKind::Audio => counts.audio += 1,
            MediaKind::Gallery => counts.gallery += 1,
            MediaKind::File => counts.file += 1,
            MediaKind::Magnet => counts.magnet += 1,
        }

        let match_kind = match kind_filter {
            "" | "all" => true,
            "Video" => kind == MediaKind::Video,
            "Audio" => kind == MediaKind::Audio,
            "Gallery" => kind == MediaKind::Gallery,
            "File" => kind == MediaKind::File,
            "Magnet" => kind == MediaKind::Magnet,
            _ => true,
        };
        let match_q = q_low.is_empty()
            || j.title.to_ascii_lowercase().contains(&q_low)
            || j.author.to_ascii_lowercase().contains(&q_low)
            || j.site.to_ascii_lowercase().contains(&q_low);

        if match_kind && match_q {
            let q_badge = if j.saved_pixels > 0 {
                if j.saved_pixels >= 2160 {
                    "4K".into()
                } else {
                    format!("{}p", j.saved_pixels)
                }
            } else {
                quality_badge(&j.quality)
            };
            let completed_label = j
                .completed_at
                .map(|dt| {
                    let local: chrono::DateTime<chrono::Local> = dt.into();
                    local.format("%m-%d %H:%M").to_string()
                })
                .unwrap_or_default();
            let duration = if !j.saved_duration.is_empty() {
                j.saved_duration.clone()
            } else {
                j.duration.clone()
            };
            items.push(CompletedItemVm {
                id: j.id.to_string(),
                title: j.title.clone(),
                author: j.author.clone(),
                site: j.site.clone(),
                mcp: j.mcp,
                kind,
                quality_badge: q_badge,
                duration,
                file_size_label: display::size(j.file_size as f64),
                completed_label,
                attachment_summary: summarize_attachments(&j.companion_files),
                file_path: j.file_path.clone(),
                thumbnail: j.thumbnail.clone(),
                companion_files: j.companion_files.clone(),
            });
        }
    }

    CompletedViewVm { counts, items }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInspectorVm {
    pub id: String,
    pub title: String,
    pub author: String,
    pub site: String,
    pub phase: Phase,
    pub phase_label: String,
    pub kind: MediaKind,
    pub quality_badge: String,
    pub percent: f64,
    pub speed: SpeedMetricVm,
    pub bytes_label: String,
    pub eta_label: String,
    pub peers: Option<usize>,
    pub step: String,
    pub directory: String,
    pub file_path: String,
    pub file_size_label: String,
    pub duration: String,
    pub completed_label: String,
    pub source_url: String,
    pub error: String,
    pub clip_label: String,
    pub companions_label: String,
    pub companion_files: Vec<String>,
    pub thumbnail: String,
    pub can_pause: bool,
    pub can_resume: bool,
    pub can_sniff: bool,
    pub can_open: bool,
    pub can_reveal: bool,
}

pub fn build_task_inspector(job: &Job, live: Option<&Transfer>) -> TaskInspectorVm {
    let kind = job.quality.effective_kind();
    let speed = format_speed_split(live.map(|t| t.speed).unwrap_or(0.0));
    let bytes_label = if let Some(t) = live
        && t.total > 0 && t.total >= t.bytes
    {
        format!(
            "{} / {}{}",
            if t.bytes > 0 { display::size(t.bytes as f64) } else { "0 B".into() },
            if t.total_estimated { "约 " } else { "" },
            display::size(t.total as f64)
        )
    } else if let Some(t) = live.filter(|t| t.bytes > 0) {
        display::size(t.bytes as f64)
    } else if job.file_size > 0 {
        display::size(job.file_size as f64)
    } else {
        String::new()
    };
    let eta_label = live.map(|t| format_eta(t.eta)).unwrap_or_default();
    let step = live
        .map(|t| t.step.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| phase_label(job.phase).to_string());

    let can_pause = matches!(
        job.phase,
        Phase::Queued | Phase::Downloading | Phase::Processing
    );
    let can_resume = matches!(job.phase, Phase::Paused | Phase::Failed);
    let can_sniff = (job.phase == Phase::Failed
        || (job.phase == Phase::Paused && job.source.from_page))
        && (job.source.url.starts_with("http://") || job.source.url.starts_with("https://"));
    let can_open = job.phase == Phase::Completed && !job.file_path.is_empty();
    let can_reveal = can_open;

    TaskInspectorVm {
        id: job.id.to_string(),
        title: job.title.clone(),
        author: job.author.clone(),
        site: job.site.clone(),
        phase: job.phase,
        phase_label: phase_label(job.phase).into(),
        kind,
        quality_badge: quality_badge(&job.quality),
        percent: job.percent.clamp(0.0, 100.0),
        speed,
        bytes_label,
        eta_label,
        peers: live.and_then(|t| t.peers),
        step,
        directory: job.directory.clone(),
        file_path: job.file_path.clone(),
        file_size_label: display::size(job.file_size as f64),
        duration: if !job.saved_duration.is_empty() {
            job.saved_duration.clone()
        } else {
            job.duration.clone()
        },
        completed_label: job
            .completed_at
            .map(|dt| {
                let local: chrono::DateTime<chrono::Local> = dt.into();
                local.format("%m-%d %H:%M").to_string()
            })
            .unwrap_or_default(),
        source_url: job.source.url.clone(),
        error: job.error.clone(),
        clip_label: job.clip.as_ref().map(|c| c.label()).unwrap_or_default(),
        companions_label: job
            .companions
            .as_ref()
            .map(|c| c.summary())
            .unwrap_or_default(),
        companion_files: job.companion_files.clone(),
        thumbnail: job.thumbnail.clone(),
        can_pause,
        can_resume,
        can_sniff,
        can_open,
        can_reveal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shizhen_model::Target;
    use uuid::Uuid;

    fn sample_job(phase: Phase, kind: MediaKind, title: &str) -> Job {
        Job {
            id: Uuid::new_v4(),
            source: Target::new("https://www.bilibili.com/video/BV1test"),
            title: title.into(),
            author: "创作者".into(),
            site: "B站".into(),
            filename_template: String::new(),
            quality: Quality {
                selector: "best".into(),
                pixels: if kind == MediaKind::Video { 2160 } else { 0 },
                resolution: String::new(),
                container: "mp4".into(),
                bytes: 120_000_000,
                estimated: false,
                fps: 60,
                separate_audio: false,
                codec: String::new(),
                share_key: String::new(),
                convert_from: 0,
                kbps: 0,
                kind,
                audio_format: if kind == MediaKind::Audio {
                    "mp3".into()
                } else {
                    String::new()
                },
            },
            magnet: None,
            direct: None,
            gallery: None,
            companions: None,
            clip: None,
            thumbnail: String::new(),
            directory: r"C:\Downloads".into(),
            duration: "08:30".into(),
            phase,
            error: if phase == Phase::Failed {
                "403 Forbidden".into()
            } else {
                String::new()
            },
            percent: if phase == Phase::Completed { 100.0 } else { 42.5 },
            file_path: if phase == Phase::Completed {
                r"C:\Downloads\demo.mp4".into()
            } else {
                String::new()
            },
            file_size: 120_000_000,
            saved_pixels: if phase == Phase::Completed && kind == MediaKind::Video {
                2160
            } else {
                0
            },
            saved_duration: "08:30".into(),
            companion_files: vec!["demo.jpg".into(), "demo.danmaku.ass".into()],
            completed_at: None, mcp: false, transient: false,
        }
    }

    #[test]
    fn speed_ring_buffer_tracks_peak_and_clean_ceiling() {
        let mut ring = SpeedRingBuffer::new(16);
        assert_eq!(ring.samples().len(), 16);
        assert_eq!(ring.current(), 0.0);
        ring.push(5.0 * 1024.0 * 1024.0);
        ring.push(14.2 * 1024.0 * 1024.0);
        ring.push(f64::NAN);
        assert_eq!(ring.current(), 0.0);
        assert!((ring.peak() - 14.2 * 1024.0 * 1024.0).abs() < 1.0);
        assert_eq!(ring.scale_ceiling(), 20.0 * 1024.0 * 1024.0);
    }

    #[test]
    fn speed_split_formats_clean_value_and_unit() {
        let z = format_speed_split(0.0);
        assert_eq!(z.value, "0");
        assert_eq!(z.unit, "KB/s");
        let mb = format_speed_split(18.4 * 1024.0 * 1024.0);
        assert_eq!(mb.value, "18.4");
        assert_eq!(mb.unit, "MB/s");
    }

    #[test]
    fn estimates_are_distinct_from_measured_sizes() {
        let mut job = sample_job(Phase::Downloading, MediaKind::Video, "Test");
        job.quality.estimated = true;
        let group = group_qualities(std::slice::from_ref(&job.quality), 0);
        assert!(group.videos[0].sub.contains("约 "));
        let mut t = Transfer { bytes: 1024, total: 2048, total_estimated: true, ..Default::default() };
        assert_eq!(build_task_inspector(&job, Some(&t)).bytes_label, "1 KB / 约 2 KB");
        t.total_estimated = false;
        assert_eq!(build_task_inspector(&job, Some(&t)).bytes_label, "1 KB / 2 KB");
        t.total = 512;
        assert_eq!(build_task_inspector(&job, Some(&t)).bytes_label, "1 KB");
    }

    #[test]
    fn inspector_shows_received_bytes_without_known_hls_size() {
        let mut job = sample_job(Phase::Downloading, MediaKind::Video, "HLS");
        job.quality.codec = "VP9".into();
        let t = Transfer { bytes: 2 * 1024 * 1024, ..Default::default() };
        let vm = build_task_inspector(&job, Some(&t));
        assert_eq!(vm.bytes_label, display::size(t.bytes as f64));
        assert!(vm.quality_badge.contains("VP9"));
    }

    #[test]
    fn group_qualities_separates_video_audio_and_picks_preferred() {
        let mut q4k = sample_job(Phase::Queued, MediaKind::Video, "v").quality;
        q4k.codec = "AV1".into();
        let mut q1080 = q4k.clone();
        q1080.pixels = 1080;
        q1080.codec = "H.264".into();
        let qa = sample_job(Phase::Queued, MediaKind::Audio, "a").quality;
        let groups = group_qualities(&[q4k, q1080, qa], 1080);
        assert_eq!(groups.recommended_idx, 1);
        assert_eq!(groups.videos.len(), 2);
        assert_eq!(groups.audios.len(), 1);
        assert_eq!(groups.videos[0].label, "4K (2160p)");
        assert_eq!(groups.videos[0].codec, "AV1");
        assert_eq!(groups.videos[1].codec, "H.264");
        assert_eq!(groups.videos[0].fps_tag, "60fps");
        assert_eq!(groups.audios[0].label, "MP3 音频");
    }

    #[test]
    fn filter_completed_counts_and_summarizes_attachments() {
        let jobs = vec![
            sample_job(Phase::Completed, MediaKind::Video, "海岸线航拍"),
            sample_job(Phase::Completed, MediaKind::Audio, "科技播客"),
            sample_job(Phase::Downloading, MediaKind::Video, "进行中"),
        ];
        let vm = filter_completed(&jobs, "Video", "海岸线");
        assert_eq!(vm.counts.all, 2);
        assert_eq!(vm.counts.video, 1);
        assert_eq!(vm.counts.audio, 1);
        assert_eq!(vm.items.len(), 1);
        assert_eq!(vm.items[0].quality_badge, "4K");
        assert_eq!(vm.items[0].attachment_summary, "含 封面 · 弹幕");
    }

    #[test]
    fn inspector_enables_sniffer_for_failed_http_job() {
        let j = sample_job(Phase::Failed, MediaKind::Video, "受限视频");
        let vm = build_task_inspector(&j, None);
        assert!(vm.can_sniff);
        assert!(vm.can_resume);
        assert!(!vm.can_pause);
        assert_eq!(vm.phase_label, "下载失败");
    }
}
