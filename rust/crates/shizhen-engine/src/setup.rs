//! The portable download excludes third-party media runtimes. Only an explicit
//! user action may fetch the three pinned artifacts, without browser cookies.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fs, io, path::{Path, PathBuf}, time::Duration};
use uuid::Uuid;

#[derive(Deserialize)]
struct Asset {
    name: String,
    url: String,
    sha256: String,
    size: u64,
}

pub fn portable_dir() -> Option<PathBuf> {
    let root = std::env::current_exe().ok()?.parent()?.to_path_buf();
    root.join("ENGINE-SETUP.txt").is_file().then(|| root.join("engine"))
}

async fn obtain(asset: &Asset, file: &Path, cache: &Path, client: &reqwest::Client,
                status: &impl Fn(String)) -> Result<(), String> {
    let local = cache.join(&asset.name);
    let err = || format!("无法获取 {}。请检查网络或使用 engine-cache 离线配置。", asset.name);
    let mut out = fs::File::create_new(file).map_err(|_| "无法创建临时文件，请检查目录写入权限。")?;
    let mut hash = Sha256::new();
    let mut bytes = 0u64;
    let mut step = 0;
    let mut write = |chunk: &[u8]| -> Result<(), String> {
        use io::Write;
        bytes += chunk.len() as u64;
        if bytes > asset.size { return Err(format!("{} 文件大小不符。",asset.name)); }
        hash.update(chunk);
        out.write_all(chunk).map_err(|_| "写入失败，请检查剩余磁盘空间。")?;
        let pct = bytes * 100 / asset.size;
        if pct >= step {
            status(format!("正在准备 {} · {}%", asset.name, pct));
            step = pct + 2;
        }
        Ok(())
    };
    status(format!("正在获取 {}…",asset.name));
    if local.try_exists().map_err(|_| err())? {
        use io::Read;
        let mut f = fs::File::open(local).map_err(|_| err())?;
        let mut buf = vec![0; 65536];
        loop {
            let n = f.read(&mut buf).map_err(|_| err())?;
            if n == 0 { break; }
            write(&buf[..n])?;
        }
    } else {
        let mut resp = client.get(&asset.url).send().await
            .and_then(|r| r.error_for_status()).map_err(|_| err())?;
        while let Some(chunk) = resp.chunk().await.map_err(|_| err())? {
            write(&chunk)?;
        }
    }
    if bytes != asset.size || hex::encode(hash.finalize()) != asset.sha256 {
        return Err(format!("{} 的 SHA-256 或长度不符，已停止安装。请检查离线缓存。",asset.name));
    }
    Ok(())
}

fn unpack(file: &Path, out: &Path, name: &str) -> io::Result<()> {
    if name == "qjs.exe" { return fs::rename(file,out.join("qjs.exe")); }
    let mut archive = zip::ZipArchive::new(fs::File::open(file)?)?;
    for n in 0..archive.len() {
        let mut entry = archive.by_index(n)?;
        if entry.is_dir() { continue; }
        let path = entry.enclosed_name().ok_or(io::ErrorKind::InvalidData)?;
        let dst = if name == "yt-dlp_win.zip" {
            if !path.starts_with("_internal") && path != Path::new("yt-dlp.exe") { continue; }
            out.join(path)
        } else {
            match entry.name() {
                "ffmpeg-9.1-essentials_build/bin/ffmpeg.exe" => out.join("ffmpeg.exe"),
                "ffmpeg-9.1-essentials_build/LICENSE" => out.join("ffmpeg-LICENSE.txt"),
                "ffmpeg-9.1-essentials_build/README.txt" => out.join("ffmpeg-README.txt"),
                _ => continue,
            }
        };
        fs::create_dir_all(dst.parent().unwrap())?;
        io::copy(&mut entry, &mut fs::File::create_new(dst)?)?;
    }
    fs::remove_file(file)
}

pub async fn install(folder: &Path, proxy: Option<&str>, status: impl Fn(String)) -> Result<(), String> {
    let dest = portable_dir().ok_or("请在完整解压的便携版目录内运行。")?;
    if dest != folder { return Err("请先取消自定义引擎路径。".into()); }
    if dest.exists() { return Err("已存在 engine 目录。为保护现有文件，请在新的空目录中解压便携版后重试。".into()); }
    let mut builder = reqwest::Client::builder().https_only(true)
        .connect_timeout(Duration::from_secs(25)).timeout(Duration::from_secs(900))
        .user_agent(concat!("Shizhen/",env!("CARGO_PKG_VERSION")));
    if let Some(p) = proxy.filter(|v| !v.trim().is_empty()) {
        builder = builder.proxy(reqwest::Proxy::all(p).map_err(|_| "代理地址无效。")?);
    }
    let client = builder.build().map_err(|_| "无法初始化 HTTPS。")?;
    let assets: Vec<Asset> = serde_json::from_str(include_str!("../engines.json")).map_err(|_| "引擎清单无效。")?;
    let root = dest.parent().unwrap();
    let tmp = root.join(format!(".setup-{}",Uuid::new_v4().simple()));
    fs::create_dir(&tmp).map_err(|_| "请将便携版解压到有写入权限的文件夹。")?;
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    let _cleanup = Cleanup(tmp.clone());
    let out = tmp.join("engine");
    fs::create_dir(&out).map_err(|_| "无法创建临时引擎目录。")?;
    for asset in assets {
        let file = tmp.join("asset");
        obtain(&asset,&file,&root.join("engine-cache"),&client,&status).await?;
        status(format!("校验通过，正在展开 {}…",asset.name));
        let (target,name) = (out.clone(),asset.name);
        tokio::task::spawn_blocking(move || unpack(&file,&target,&name)).await
            .map_err(|_| "解包任务异常。")?.map_err(|_| "无法解包，请检查磁盘空间和权限。")?;
    }
    if !["yt-dlp.exe","_internal/THIRD_PARTY_LICENSES.txt","ffmpeg.exe","qjs.exe"].iter().all(|p| out.join(p).is_file()) {
        return Err("引擎文件不完整。".into());
    }
    fs::rename(&out,&dest).map_err(|_| "引擎目录已存在或无法写入。".to_string())
}
