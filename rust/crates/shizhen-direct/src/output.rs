use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Local;
use regex::Regex;
use shizhen_model::{EngineError, Job, MediaKind, Result, SavedFile, display};

const MARKER: &str = ".shizhen-task";

const VIDEO_EXTS: &[&str] = &[
    ".mp4", ".mkv", ".webm", ".mov", ".flv", ".avi", ".wmv", ".ts", ".m2ts", ".mpg", ".mpeg",
    ".ogv", ".3gp", ".3g2", ".m4v", ".asf", ".mts", ".f4v", ".mxf", ".vob",
];
const AUDIO_EXTS: &[&str] = &[
    ".mp3", ".m4a", ".flac", ".opus", ".ogg", ".oga", ".wav", ".aac", ".mka", ".weba",
];
const IMAGE_EXTS: &[&str] = &[".jpg", ".jpeg", ".png", ".webp", ".gif", ".bmp", ".avif", ".heic"];
const COMPANION_EXTS: &[&str] = &[".srt", ".ass", ".vtt", ".xml", ".jpg", ".jpeg", ".png", ".webp"];

fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default()
}

pub fn is_video(path: &Path) -> bool {
    VIDEO_EXTS.contains(&ext_lower(path).as_str())
}
pub fn is_audio(path: &Path) -> bool {
    AUDIO_EXTS.contains(&ext_lower(path).as_str())
}
pub fn is_image(path: &Path) -> bool {
    IMAGE_EXTS.contains(&ext_lower(path).as_str())
}
pub fn is_playable(path: &Path) -> bool {
    is_video(path) || is_audio(path)
}

pub fn is_reserved_name(name: &str) -> bool {
    let re = Regex::new(r"(?i)^(?:CON|PRN|AUX|NUL|CLOCK\$|COM[\d¹²³]|LPT[\d¹²³])(?:\s*\.|$)").unwrap();
    re.is_match(name)
}

pub fn file_title(title: &str, max_chars: usize) -> String {
    let clean = display::clean(title, max_chars);
    let safe: String = clean
        .chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = safe.trim_matches(|c| c == ' ' || c == '.');
    if trimmed.is_empty() {
        return "下载内容".to_string();
    }
    if is_reserved_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

pub fn work_dir(job: &Job) -> PathBuf {
    Path::new(&job.directory).join(format!(".shizhen-{}", job.id.simple()))
}

pub fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

pub fn mark_internet_zone(path: &Path) {
    #[cfg(windows)]
    {
        let mut s = path.as_os_str().to_os_string();
        s.push(":Zone.Identifier");
        let _ = fs::write(PathBuf::from(s), "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

pub fn prepare_work_dir(job: &Job) -> Result<PathBuf> {
    let dir = Path::new(&job.directory);
    if !dir.is_absolute() {
        return Err(EngineError::msg("请选择完整的保存路径。"));
    }
    fs::create_dir_all(dir).map_err(|_| EngineError::msg("无法创建保存目录，请检查写入权限。"))?;
    let path = work_dir(job);
    if path.exists() {
        if !owns_work_dir(job) {
            return Err(EngineError::msg("临时目录冲突。请移除此任务并重新添加。"));
        }
    } else {
        fs::create_dir_all(&path).map_err(|_| EngineError::msg("无法创建任务临时目录。"))?;
        if is_symlink(&path) {
            return Err(EngineError::msg("临时目录无效。"));
        }
        fs::write(path.join(MARKER), job.id.simple().to_string())
            .map_err(|_| EngineError::msg("无法写入任务标记。"))?;
    }
    Ok(path)
}

pub fn owns_work_dir(job: &Job) -> bool {
    let path = work_dir(job);
    let marker = path.join(MARKER);
    path.is_dir()
        && !is_symlink(&path)
        && marker.is_file()
        && !is_symlink(&marker)
        && fs::read_to_string(&marker).map(|s| s == job.id.simple().to_string()).unwrap_or(false)
}

/// Recursively remove a directory tree without ever following symlinks.
fn remove_tree_no_symlinks(dir: &Path) {
    if !dir.exists() || is_symlink(dir) {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            if is_symlink(&p) {
                // Remove symlink entry itself without recursing into its target
                if fs::remove_file(&p).is_err() {
                    let _ = fs::remove_dir(&p);
                }
            } else if p.is_dir() {
                remove_tree_no_symlinks(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
    let _ = fs::remove_dir(dir);
}

/// Keep the most recent rejected video out of the downloader's clip.* namespace.
/// Retry must not reuse an unverified output. A successful commit removes the work dir.
pub fn keep_unverified_video(job: &Job, file: &Path) -> bool {
    if !owns_work_dir(job) || !is_video(file) || validate_file(job, file, false).is_err() {
        return false;
    }
    let pending = work_dir(job).join("unverified-video.part");
    if is_symlink(&pending) || fs::rename(file, &pending).is_err() {
        return false;
    }
    clean_work_dir(job, true);
    true
}

pub fn clean_work_dir(job: &Job, restart: bool) {
    if !owns_work_dir(job) {
        return;
    }
    let path = work_dir(job);
    if !restart {
        remove_tree_no_symlinks(&path);
        return;
    }
    // Partial reset (restart == true): keep `.shizhen-task` and `.shizhen-<uuid>` dir intact
    let gallery = path.join("gallery");
    if gallery.is_dir() && !is_symlink(&gallery) {
        remove_tree_no_symlinks(&gallery);
    }
    if let Ok(entries) = fs::read_dir(&path) {
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("clip.") && p.is_file() && !is_symlink(&p) {
                let _ = fs::remove_file(p);
            }
        }
    }
}

/// Reclaim orphaned `.shizhen-<32hex>` work directories whose task ID is no longer in `active_ids`.
pub fn cleanup_orphan_work_dirs(dir: &Path, active_ids: &HashSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if !p.is_dir() || is_symlink(&p) {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(id_hex) = name.strip_prefix(".shizhen-") else {
            continue;
        };
        if id_hex.len() != 32 || !id_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if active_ids.contains(id_hex) {
            continue;
        }
        let marker = p.join(MARKER);
        if marker.is_file()
            && !is_symlink(&marker)
            && fs::read_to_string(&marker).map(|s| s.trim() == id_hex).unwrap_or(false)
        {
            remove_tree_no_symlinks(&p);
        }
    }
}

pub fn validate_file(job: &Job, file: &Path, allow_video_source: bool) -> Result<PathBuf> {
    let kind_ok = match job.quality.effective_kind() {
        MediaKind::Audio => is_audio(file) || (allow_video_source && is_video(file)),
        MediaKind::File => true,
        _ => is_video(file),
    };
    let expected_dir = work_dir(job);
    let same_dir = file.parent().is_some_and(|p| p == expected_dir);
    let starts_clip = file
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("clip."));
    let non_empty = fs::metadata(file).map(|m| m.len() > 0).unwrap_or(false);
    if !file.is_absolute() || !same_dir || !starts_clip || !kind_ok || is_symlink(file) || !non_empty {
        return Err(EngineError::msg(if job.quality.effective_kind() == MediaKind::Audio {
            "没有得到完整、可识别的音频文件。请检查链接并重试。"
        } else {
            "没有得到完整、可识别的媒体文件。请检查链接并重试。"
        }));
    }
    Ok(file.to_path_buf())
}

/// Render a user filename template (with optional up-to-3 nested subfolders via `/`).
/// Strictly sanitizes every path segment against traversal and Windows reserved names.
pub fn render_filename_template(
    template: &str,
    title: &str,
    author: &str,
    site: &str,
    quality: &str,
    date: &str,
    max_stem: usize,
) -> (Vec<String>, String) {
    let tpl = template.trim();
    if tpl.is_empty() {
        return (vec![], file_title(title, max_stem));
    }
    let clean_title = file_title(title, 96);
    let clean_author = if author.trim().is_empty() {
        "未知作者".to_string()
    } else {
        file_title(author, 48)
    };
    let clean_site = if site.trim().is_empty() {
        "通用站点".to_string()
    } else {
        file_title(site, 32)
    };
    let clean_quality = if quality.trim().is_empty() {
        "原画".to_string()
    } else {
        file_title(quality, 24)
    };
    let clean_date = file_title(date, 16);

    let expanded = tpl
        .replace("{title}", &clean_title)
        .replace("{author}", &clean_author)
        .replace("{site}", &clean_site)
        .replace("{quality}", &clean_quality)
        .replace("{date}", &clean_date);

    let raw_segs: Vec<&str> = expanded
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .collect();
    if raw_segs.is_empty() {
        return (vec![], file_title(title, max_stem));
    }
    let last_idx = raw_segs.len() - 1;
    let subdirs: Vec<String> = raw_segs[..last_idx]
        .iter()
        .take(3)
        .map(|s| file_title(s, 48))
        .filter(|s| !s.is_empty() && s != "." && s != "..")
        .collect();
    let stem = file_title(raw_segs[last_idx], max_stem);
    (subdirs, stem)
}

pub fn preview_filename_template(template: &str) -> String {
    let today = Local::now().format("%Y-%m-%d").to_string();
    let (subdirs, stem) = render_filename_template(
        template,
        "海岸线旅行日记",
        "拾帧创作者",
        "B站",
        "1080p",
        &today,
        96,
    );
    if subdirs.is_empty() {
        format!("{stem}.mp4")
    } else {
        format!("{}/{stem}.mp4", subdirs.join("/"))
    }
}

pub fn resolve_output_target(job: &Job) -> Result<(PathBuf, String)> {
    let base_dir = PathBuf::from(&job.directory);
    let dir_len = job.directory.chars().count();
    let max_title = 232usize.saturating_sub(dir_len).clamp(24, 110);
    if job.filename_template.trim().is_empty() {
        return Ok((base_dir, file_title(&job.title, max_title)));
    }
    let today = Local::now().format("%Y-%m-%d").to_string();
    let (subdirs, stem) = render_filename_template(
        &job.filename_template,
        &job.title,
        &job.author,
        &job.site,
        &job.quality.label(),
        &today,
        max_title,
    );
    let mut target_dir = base_dir;
    for sub in subdirs {
        target_dir = target_dir.join(sub);
    }
    if target_dir != Path::new(&job.directory) {
        fs::create_dir_all(&target_dir)
            .map_err(|_| EngineError::msg("无法按命名模板创建子文件夹，请检查目录权限。"))?;
    }
    Ok((target_dir, stem))
}

pub fn commit_file(
    job: &Job,
    file: &Path,
    companions: &[(PathBuf, String)],
    custom_extension: Option<&str>,
    mark_zone: bool,
) -> Result<SavedFile> {
    validate_file(job, file, false)?;
    let ext = custom_extension
        .filter(|e| !e.trim().is_empty())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_else(|| ext_lower(file));
    let (target_dir, title) = resolve_output_target(job)?;
    let bytes = fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    for i in 1..=10000 {
        let name = if i == 1 {
            title.clone()
        } else {
            format!("{title} ({i})")
        };
        let dest = target_dir.join(format!("{name}{ext}"));
        if dest.exists() {
            continue;
        }
        if mark_zone {
            mark_internet_zone(file);
        }
        if fs::rename(file, &dest).is_ok() {
            let saved_comp = commit_companions(job, &target_dir, &name, companions);
            clean_work_dir(job, false);
            return Ok(SavedFile {
                path: dest.to_string_lossy().into_owned(),
                bytes,
                pixels: 0,
                duration: String::new(),
                companions: saved_comp,
            });
        }
    }
    Err(EngineError::msg("同名文件过多，请更换保存位置。"))
}

fn commit_companions(
    job: &Job,
    target_dir: &Path,
    stem: &str,
    companions: &[(PathBuf, String)],
) -> Vec<String> {
    let mut saved = Vec::new();
    let expected_dir = work_dir(job);
    for (src, suffix) in companions {
        if !src.is_file() || is_symlink(src) || src.parent() != Some(expected_dir.as_path()) {
            continue;
        }
        let starts_clip = src
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.to_ascii_lowercase().starts_with("clip."));
        if !starts_clip || !COMPANION_EXTS.contains(&ext_lower(src).as_str()) {
            continue;
        }
        if fs::metadata(src).map(|m| m.len()).unwrap_or(0) == 0 {
            continue;
        }
        let safe_suffix: String = suffix
            .chars()
            .filter(|c| !("<>:\"/\\|?*".contains(*c) || c.is_control()))
            .collect();
        if !safe_suffix.starts_with('.') {
            continue;
        }
        let dest = target_dir.join(format!("{stem}{safe_suffix}"));
        if dest.exists() {
            continue;
        }
        if fs::rename(src, &dest).is_ok() {
            saved.push(dest.to_string_lossy().into_owned());
        }
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;
    use shizhen_model::{Phase, Quality, Target};
    use uuid::Uuid;

    fn sample_job(dir: &Path) -> Job {
        Job {
            id: Uuid::new_v4(),
            source: Target::new("https://example.org/v"),
            title: "test".into(),
            author: String::new(),
            site: String::new(),
            filename_template: String::new(),
            quality: Quality::magnet(),
            magnet: None,
            direct: None,
            gallery: None,
            companions: None,
            clip: None,
            thumbnail: String::new(),
            directory: dir.to_string_lossy().into_owned(),
            duration: String::new(),
            phase: Phase::Paused,
            error: String::new(),
            percent: 0.0,
            file_path: String::new(),
            file_size: 0,
            saved_pixels: 0,
            saved_duration: String::new(),
            companion_files: vec![],
            completed_at: None, mcp: false, transient: false,
        }
    }

    #[test]
    fn failed_verification_keeps_one_copy_outside_retry_inputs() {
        let base = std::env::temp_dir().join(format!("sz-verify-{}", Uuid::new_v4()));
        let mut job = sample_job(&base);
        job.quality.kind = MediaKind::Video;
        job.quality.selector = "best".into();
        let wd = prepare_work_dir(&job).unwrap();
        let clip = wd.join("clip.mkv");
        let other = wd.join("other.mkv");
        fs::write(&other, b"untouched").unwrap();
        assert!(!keep_unverified_video(&job, &other));
        for n in 1..=2 {
            fs::write(&clip, [n]).unwrap();
            assert!(keep_unverified_video(&job, &clip));
            assert!(!clip.exists());
            assert_eq!(fs::read(wd.join("unverified-video.part")).unwrap(), [n]);
        }
        assert!(other.is_file());
        clean_work_dir(&job, false);
        fs::remove_dir(base).unwrap();
    }

    #[test]
    fn clean_work_dir_false_removes_nested_bt_payload_and_work_folder() {
        let base = std::env::temp_dir().join(format!("sz-clean-test-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&base).unwrap();
        let job = sample_job(&base);
        let wd = prepare_work_dir(&job).unwrap();
        let nested = wd.join("bt-payload").join("Season1").join("ep01.mkv");
        fs::create_dir_all(nested.parent().unwrap()).unwrap();
        fs::write(&nested, vec![0xAB; 4096]).unwrap();
        fs::write(wd.join("catalog.json"), b"{}").unwrap();
        fs::write(wd.join("clip.mp4.part"), b"partial").unwrap();

        clean_work_dir(&job, false);
        assert!(!wd.exists(), "work dir including nested bt-payload must be fully removed");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cleanup_orphan_work_dirs_reclaims_only_removed_tasks() {
        let base = std::env::temp_dir().join(format!("sz-orphan-test-{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&base).unwrap();
        let keep_job = sample_job(&base);
        let orphan_job = sample_job(&base);
        let keep_wd = prepare_work_dir(&keep_job).unwrap();
        let orphan_wd = prepare_work_dir(&orphan_job).unwrap();
        fs::create_dir_all(orphan_wd.join("bt-payload")).unwrap();
        fs::write(orphan_wd.join("bt-payload").join("big.bin"), b"trash").unwrap();

        let mut active = HashSet::new();
        active.insert(keep_job.id.simple().to_string());
        cleanup_orphan_work_dirs(&base, &active);

        assert!(keep_wd.is_dir(), "active task work dir must be preserved");
        assert!(!orphan_wd.exists(), "orphan task work dir must be deleted");

        let _ = fs::remove_dir_all(&base);
    }
}
