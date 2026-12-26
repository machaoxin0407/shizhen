//! Resolve the final saved item, never the configured default or process directory.
use std::path::Path;

#[derive(Debug, PartialEq)]
enum Destination<'a> {
    Open(&'a Path),
    Select(&'a Path),
}

fn destination(path: &Path, reveal: bool) -> Result<Destination<'_>, String> {
    if !path.is_absolute() {
        return Err("保存路径无效，无法定位。".into());
    }
    let meta = path.metadata().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "文件或文件夹已被移动或删除。",
        std::io::ErrorKind::PermissionDenied => "没有权限访问该文件或文件夹。",
        _ => "无法访问保存位置，请检查磁盘或网络连接。",
    })?;
    if meta.is_dir() {
        // Multi-file torrents and galleries return the output directory itself.
        Ok(Destination::Open(path))
    } else if !meta.is_file() {
        Err("保存路径不是文件或文件夹。".into())
    } else if reveal {
        Ok(Destination::Select(path))
    } else {
        Ok(Destination::Open(path))
    }
}

fn open(path: &Path) -> Result<(), String> {
    tauri_plugin_opener::open_path(path, None::<&str>)
        .map_err(|_| "无法打开目标，请检查访问权限和默认应用。".into())
}

pub(super) fn show(path: &Path, reveal: bool) -> Result<(), String> {
    match destination(path, reveal)? {
        Destination::Open(p) => open(p),
        Destination::Select(file) => {
            // The Windows plugin uses SHOpenFolderAndSelectItems, keeping paths
            // with spaces or commas out of Explorer's command-line parser.
            tauri_plugin_opener::reveal_item_in_dir(file).or_else(|_| {
                let parent = file
                    .parent()
                    .filter(|p| p.is_dir())
                    .ok_or("无法定位保存位置。")?;
                open(parent)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_exact_file_or_enter_result_directory() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("专题 A, B").join("第 [2] 集");
        std::fs::create_dir_all(&nested).unwrap();
        let file = nested.join("拾帧 4K, 60fps & VP9 (2).mkv");
        std::fs::write(&file, b"test").unwrap();
        assert_eq!(
            destination(&file, true).unwrap(),
            Destination::Select(&file)
        );
        assert_eq!(destination(&file, false).unwrap(), Destination::Open(&file));
        assert_eq!(
            destination(&nested, true).unwrap(),
            Destination::Open(&nested)
        );
        assert!(destination(Path::new("."), true).is_err());
        assert!(destination(Path::new(""), true).is_err());
        std::fs::remove_file(&file).unwrap();
        assert!(destination(&file, true).is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "interactive Explorer check with an isolated sample"]
    fn reveal_in_explorer() {
        let dir = std::path::PathBuf::from(std::env::var_os("SHIZHEN_TEST_HOME").unwrap())
            .join("拾帧定位测试 A, B [3]");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("测试 4K, 60fps & VP9 (2).mkv");
        std::fs::write(&file, b"fixture").unwrap();
        std::fs::write(dir.join("000-对照文件.txt"), b"separate comparison").unwrap();
        show(&file, true).unwrap();
    }
}
