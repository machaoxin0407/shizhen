use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use shizhen_direct::output::{clean_work_dir, is_symlink, mark_internet_zone};
use shizhen_model::{EngineError, Job, Result, SavedFile};

use crate::catalog::{MAX_METADATA, MagnetCatalog, MagnetFile, safe_relative_path};
use crate::reference::MagnetReference;

const METADATA_FILE: &str = "clip.bt.torrent";
const PAYLOAD_DIR: &str = "bt-payload";

fn conflict() -> EngineError {
    EngineError::msg("磁力任务临时目录中有未知文件或链接。为保护文件，已停止操作。")
}

pub fn payload_path(work: &Path) -> PathBuf {
    work.join(PAYLOAD_DIR)
}

fn check_not_link(path: &Path) -> Result<()> {
    if is_symlink(path) {
        return Err(conflict());
    }
    Ok(())
}

pub fn save_catalog(work: &Path, catalog: &MagnetCatalog) -> Result<()> {
    let path = work.join(METADATA_FILE);
    let temp = work.join(format!("{METADATA_FILE}.tmp"));
    check_not_link(&path)?;
    check_not_link(&temp)?;
    if temp.exists() {
        let _ = fs::remove_file(&temp);
    }
    fs::write(&temp, &catalog.data)
        .map_err(|_| EngineError::msg("无法保存磁力任务元数据。"))?;
    let _ = fs::remove_file(&path);
    fs::rename(&temp, &path)
        .map_err(|_| EngineError::msg("无法保存磁力任务元数据。"))?;
    Ok(())
}

pub fn read_catalog(work: &Path, source: &MagnetReference) -> Result<Option<MagnetCatalog>> {
    let path = work.join(METADATA_FILE);
    check_not_link(&path)?;
    if !path.is_file() {
        return Ok(None);
    }
    let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if len as usize > MAX_METADATA {
        return Err(conflict());
    }
    let raw = fs::read(&path).map_err(|_| conflict())?;
    Ok(Some(MagnetCatalog::from_metadata(source, &raw)?))
}

/// Reject unknown files, aliases, and directory junctions inside `bt-payload`.
fn inventory(root: &Path, catalog: &MagnetCatalog) -> Result<Vec<PathBuf>> {
    check_not_link(root)?;
    let mut allowed_files = HashSet::new();
    let mut allowed_dirs = HashSet::new();
    for f in &catalog.all_files {
        let rel = safe_relative_path(&f.path)?;
        allowed_files.insert(rel.to_ascii_lowercase());
        let mut cur = Path::new(&rel).parent();
        while let Some(d) = cur {
            let s = d.to_string_lossy();
            if s.is_empty() {
                break;
            }
            allowed_dirs.insert(s.to_ascii_lowercase());
            cur = d.parent();
        }
    }
    let mut result = Vec::new();
    if root.exists() {
        scan_dir(root, root, &allowed_files, &allowed_dirs, &mut result)?;
    }
    Ok(result)
}

fn scan_dir(
    root: &Path,
    current: &Path,
    allowed_files: &HashSet<String>,
    allowed_dirs: &HashSet<String>,
    result: &mut Vec<PathBuf>,
) -> Result<()> {
    check_not_link(current)?;
    for entry in fs::read_dir(current).map_err(|_| conflict())? {
        let entry = entry.map_err(|_| conflict())?;
        let p = entry.path();
        check_not_link(&p)?;
        let rel = p
            .strip_prefix(root)
            .map_err(|_| conflict())?
            .to_string_lossy()
            .to_ascii_lowercase();
        if p.is_dir() {
            if !allowed_dirs.contains(&rel) {
                return Err(conflict());
            }
            scan_dir(root, &p, allowed_files, allowed_dirs, result)?;
        } else if !allowed_files.contains(&rel) {
            return Err(conflict());
        }
        result.push(p);
    }
    Ok(())
}

pub fn prepare_payload(work: &Path, catalog: &MagnetCatalog) -> Result<PathBuf> {
    let root = payload_path(work);
    let _ = inventory(&root, catalog)?;
    fs::create_dir_all(&root).map_err(|_| EngineError::msg("无法创建磁力临时目录。"))?;
    check_not_link(&root)?;
    Ok(root)
}

pub fn commit_magnet(
    job: &Job,
    work: &Path,
    catalog: &MagnetCatalog,
    chosen: &[MagnetFile],
) -> Result<SavedFile> {
    let root = payload_path(work);
    let entries = inventory(&root, catalog)?;
    let mut expected = HashSet::new();
    let mut expected_paths = Vec::with_capacity(chosen.len());
    let mut total: i64 = 0;

    for f in chosen {
        let p = root.join(&f.path);
        check_not_link(&p)?;
        let actual_len = fs::metadata(&p).map(|m| m.len() as i64).unwrap_or(-1);
        if !p.is_file() || actual_len != f.bytes {
            return Err(EngineError::msg("磁力下载的文件长度不符，已保留临时数据，请重试。"));
        }
        expected.insert(p.to_string_lossy().to_ascii_lowercase());
        expected_paths.push(p);
        total += f.bytes;
    }

    // Remove unselected adjacent files (which may have been partially materialized for piece boundaries)
    // and clean now-empty subdirectories.
    for entry in &entries {
        if entry.is_dir() {
            if fs::read_dir(entry).map(|mut it| it.next().is_none()).unwrap_or(false) {
                let _ = fs::remove_dir(entry);
            }
        } else if !expected.contains(&entry.to_string_lossy().to_ascii_lowercase()) {
            let _ = fs::remove_file(entry);
        }
    }
    // Second pass for nested directories that became empty after child removals.
    for entry in entries.iter().rev() {
        if entry.is_dir() && fs::read_dir(entry).map(|mut it| it.next().is_none()).unwrap_or(false) {
            let _ = fs::remove_dir(entry);
        }
    }

    for p in &expected_paths {
        mark_internet_zone(p);
    }

    let single = chosen.len() == 1;
    let name = if single {
        Path::new(&chosen[0].path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file")
            .to_string()
    } else {
        catalog.name.clone()
    };
    let (stem, ext) = if single {
        match name.rfind('.') {
            Some(dot) if dot > 0 => (&name[..dot], &name[dot..]),
            _ => (name.as_str(), ""),
        }
    } else {
        (name.as_str(), "")
    };

    let dest_dir = Path::new(&job.directory);
    for i in 1..=10_000 {
        let leaf = if i == 1 {
            name.clone()
        } else {
            format!("{stem} ({i}){ext}")
        };
        if leaf.len() > 255 {
            return Err(EngineError::msg("同名文件过多，无法生成新的文件名。请更换保存位置。"));
        }
        let target = dest_dir.join(&leaf);
        if target.exists() {
            continue;
        }
        let moved = if single {
            fs::rename(&expected_paths[0], &target)
        } else {
            fs::rename(&root, &target)
        };
        match moved {
            Ok(()) => {
                clean_work_dir(job, false);
                return Ok(SavedFile {
                    path: target.to_string_lossy().into_owned(),
                    bytes: total as u64,
                    pixels: 0,
                    duration: String::new(),
                    companions: vec![],
                });
            }
            Err(_) if target.exists() => continue,
            Err(_) => {
                return Err(EngineError::msg("无法移动磁力下载结果到目标目录，请检查目录权限。"));
            }
        }
    }
    Err(EngineError::msg("同名文件过多，无法生成新的文件名。请更换保存位置。"))
}
