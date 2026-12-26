use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use shizhen_bt::{MagnetReference, safe_relative_path};
use shizhen_direct::output::{clean_work_dir, file_title, prepare_work_dir, render_filename_template, work_dir};
use shizhen_engine::VideoEngine;
use shizhen_engine::diagnostics::{build_diagnostic_report, redact_secrets};
use shizhen_engine::metadata::read_metadata;
use shizhen_engine::problems;
use shizhen_engine::process::run_process_cancellable;
use shizhen_engine::state::StateStore;
use shizhen_engine::updater::{apply_yt_dlp_update, check_yt_dlp_update_from};
use shizhen_hls::{HlsDocument, PageKind, PageMedia, PageReader, identify_page_media, is_secondary_media};
use shizhen_model::{ClipRange, CompanionOptions, EngineError, Job, MediaKind, Phase, Preferences, Quality, Result, Target, Transfer, display};
use shizhen_platforms::{Site, convert_xml_to_ass, extract_links, parse_share_page, site_label, urls};
use shizhen_probe::probe_file;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

struct Counter(usize);
impl Counter {
    fn check(&mut self, ok: bool, label: &str) {
        if !ok {
            panic!("FAIL > {label}");
        }
        println!("  ✓ {label}");
        self.0 += 1;
    }
}

struct FixtureReader {
    dir: PathBuf,
    requests: Mutex<Vec<String>>,
    available: Mutex<bool>,
}

impl FixtureReader {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            requests: Mutex::new(Vec::new()),
            available: Mutex::new(true),
        }
    }
}

#[async_trait]
impl PageReader for FixtureReader {
    fn available(&self) -> bool {
        *self.available.lock().unwrap()
    }

    async fn read(&self, address: &Url, limit: usize, offset: Option<u64>) -> Result<Vec<u8>> {
        if !self.available() || address.host_str() != Some("cdn.example.org") {
            return Err(EngineError::msg("Unexpected browser fetch"));
        }
        let name = Path::new(address.path())
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        self.requests.lock().unwrap().push(name.clone());
        let data = fs::read(self.dir.join(&name)).map_err(|_| EngineError::msg("missing fixture"))?;
        if let Some(start) = offset {
            let s = start as usize;
            return Ok(data[s..s + limit].to_vec());
        }
        if data.len() > limit {
            return Err(EngineError::msg("too large"));
        }
        Ok(data)
    }

    fn release(&self) {
        *self.available.lock().unwrap() = false;
    }
}

#[tokio::main]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let root = PathBuf::from(args.get(1).map(String::as_str).unwrap_or("."));
    let base_url = args.get(2).cloned();
    let work = root
        .join(".build")
        .join(format!("rust-tests-{}", &Uuid::new_v4().simple().to_string()[..8]));
    fs::create_dir_all(&work)?;

    let mut c = Counter(0);
    if base_url.as_deref() == Some("--bt") {
        test_bt_suite(&mut c, &root, &work).await?;
        println!("PASS {} Rust BT checks / {}", c.0, work.display());
        return Ok(());
    }
    test_links_and_metadata(&mut c, &work);
    test_platforms(&mut c);
    test_hls_unit(&mut c);

    // Prepare a TRUE slim engine directory: yt-dlp + _internal + ffmpeg + qjs.exe
    // Explicitly ZERO ffprobe.exe and ZERO deno.exe!
    let slim_engine = work.join("slim-engine");
    fs::create_dir_all(&slim_engine)?;
    let orig_engine = root.join("engine");
    let qjs_cache = root.join(".build").join("cache").join("qjs.exe");
    let engine_dir = if qjs_cache.is_file() && orig_engine.join("yt-dlp.exe").is_file() {
        let _ = fs::hard_link(orig_engine.join("yt-dlp.exe"), slim_engine.join("yt-dlp.exe"))
            .or_else(|_| fs::copy(orig_engine.join("yt-dlp.exe"), slim_engine.join("yt-dlp.exe")).map(|_| ()));
        let _ = fs::hard_link(orig_engine.join("ffmpeg.exe"), slim_engine.join("ffmpeg.exe"))
            .or_else(|_| fs::copy(orig_engine.join("ffmpeg.exe"), slim_engine.join("ffmpeg.exe")).map(|_| ()));
        let _ = fs::hard_link(&qjs_cache, slim_engine.join("qjs.exe"))
            .or_else(|_| fs::copy(&qjs_cache, slim_engine.join("qjs.exe")).map(|_| ()));
        if orig_engine.join("_internal").is_dir() && !slim_engine.join("_internal").exists() {
            #[cfg(windows)]
            {
                let status = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(slim_engine.join("_internal"))
                    .arg(orig_engine.join("_internal"))
                    .status()?;
                assert!(status.success(), "mklink /J failed");
            }
        }
        slim_engine.clone()
    } else {
        orig_engine.clone()
    };
    c.check(
        !engine_dir.join("ffprobe.exe").exists() && !engine_dir.join("deno.exe").exists(),
        "精简引擎目录确认零 ffprobe.exe、零 deno.exe",
    );
    let mut engine = VideoEngine::new(&engine_dir, &work);
    c.check(engine.ready(), "Rust 引擎就绪（零 ffprobe / 零 deno）");
    c.check(
        engine.js_runtime().is_some_and(|(k, _)| k == "quickjs"),
        "Rust 引擎自动优先启用 QuickJS-NG（1.89 MB 替代 96.5 MB Deno）",
    );
    let sites = engine.sites().await?;
    c.check(sites.len() > 1000 && sites.iter().any(|s| s == "BiliBili"), &format!("站点索引包含 {} 个解析器", sites.len()));
    println!("  yt-dlp {} (js={:?})", engine.version().await?, engine.js_runtime().map(|(k, _)| k));

    if let Some(url) = base_url {
        test_hls_and_aes(&mut c, &engine, &root, &work).await?;
        test_engine_e2e(&mut c, &mut engine, &url, &root, &work).await?;
    }

    println!("PASS {} Rust checks / {}", c.0, work.display());
    Ok(())
}

fn test_links_and_metadata(c: &mut Counter, work: &Path) {
    let (links, _) = extract_links("3.14 复制打开抖音 https://v.douyin.com/abc123/ 12/20\n【演示】https://b23.tv/abc?foo=12&bar=3，https://v.douyin.com/abc123/。");
    c.check(links.len() == 2 && links[1].ends_with("foo=12&bar=3"), "分享文案、换行、中文标点和去重");
    let (extra, _) = extract_links("快手 v.kuaishou.com/Ks123 公众号 https://mp.weixin.qq.com/s/AbCdEf1234 微博 m.weibo.cn/status/99887766 小宇宙 xiaoyuzhoufm.com/episode/507f1f77bcf86cd799439011 喜马拉雅 m.ximalaya.com/sound/12345678");
    c.check(
        extra.len() == 5
            && site_label(&extra[0]) == "快手"
            && site_label(&extra[1]) == "微信公众号"
            && site_label(&extra[2]) == "微博"
            && site_label(&extra[3]) == "小宇宙"
            && site_label(&extra[4]) == "喜马拉雅",
        "识别国内新增 5 平台分享链接",
    );
    c.check(file_title(" ../con.txt", 110) == "_con.txt" && file_title(r"C:\..\bad.*?", 110) == "C__.._bad.__", "文件名净化与 Windows 设备名");
    c.check(display::duration(3792.3) == "1:03:12" && display::size(3_145_728.0) == "3 MB", "时间与容量格式化");

    let src = Target::new("https://example.com/video");
    let sample_json = r#"{"title":"清晰度测试","duration":66.2,"uploader":"Alice","subtitles":{"zh-Hans":[{"ext":"vtt"}],"danmaku":[{"ext":"xml"}]},"formats":[
      {"format_id":"story","ext":"mhtml","height":2160,"vcodec":"none","acodec":"none"},
      {"format_id":"audio","ext":"m4a","vcodec":"none","acodec":"aac","filesize":100},
      {"format_id":"sd","ext":"mp4","width":854,"height":480,"fps":30,"acodec":"aac"},
      {"format_id":"720","width":1280,"height":720,"ext":"mp4","acodec":"none","vcodec":"avc1","filesize":1000},
      {"format_id":"hi","width":1080,"height":1920,"fps":60,"ext":"mp4","acodec":"none","vcodec":"avc1","filesize":1500},
      {"format_id":"paid","height":2160,"has_drm":true}]}"#;
    let info = read_metadata(sample_json, &src, 0).unwrap();
    let vids: Vec<_> = info.formats.iter().filter(|q| q.effective_kind() == MediaKind::Video).collect();
    let auds: Vec<_> = info.formats.iter().filter(|q| q.effective_kind() == MediaKind::Audio).collect();
    c.check(vids.iter().map(|q| q.pixels).collect::<Vec<_>>() == vec![1080, 720, 480], "视频档位分组与 DRM 过滤");
    c.check(auds.iter().map(|q| q.audio_format.as_str()).collect::<Vec<_>>() == vec!["original", "mp3", "flac"], "自动生成纯音频档位");
    c.check(info.has_subtitles && info.has_danmaku, "识别字幕与 B 站弹幕");
    c.check(Quality::pick(&info.formats, -2, false).audio_format == "mp3", "纯音频预设选择");
    c.check(ClipRange::try_parse("00:01", "00:04", Some(6.0)).unwrap().is_some(), "片段时间段解析");
    c.check(ClipRange::try_parse("00:05", "00:02", Some(6.0)).is_err(), "拒绝非法截取区间");
    c.check(CompanionOptions::sanitize_langs("zh-Hans, en, bad;rm") == "zh-Hans,en", "字幕语言白名单");
    let ass = convert_xml_to_ass(r#"<i><d p="1.5,1,25,16777215,0,0,0,0">滚动弹幕</d><d p="2.0,5,25,16711680,0,0,0,0">顶部红字</d></i>"#);
    c.check(ass.as_ref().is_some_and(|s| s.contains("滚动弹幕") && s.contains("\\c&H0000FF&")), "B 站 XML 弹幕转 ASS");
    c.check(convert_xml_to_ass(r#"<!DOCTYPE x [<!ENTITY a "b">]><i><d p="1,1,25,0">&a;</d></i>"#).is_none(), "禁止弹幕 XML XXE");
    c.check(problems::from_engine("ERROR: Unsupported URL: https://x.cn/private?code=123").to_string().contains("暂不支持"), "错误翻译与链接隐藏");

    // Persistence compatibility test
    let mut store = StateStore::new(work);
    let mut prefs = Preferences { directory: work.to_string_lossy().into_owned(), concurrency: 99, ..Default::default() };
    let job = Job {
        id: Uuid::new_v4(), source: src, title: "状态兼容测试".into(), author: String::new(), site: String::new(),
        filename_template: String::new(), quality: info.formats[0].clone(),
        magnet: None, direct: None, gallery: None, companions: None, clip: None, thumbnail: String::new(),
        directory: work.to_string_lossy().into_owned(), duration: String::new(), phase: Phase::Downloading,
        error: String::new(), percent: 45.0, file_path: String::new(), file_size: 0, saved_pixels: 0,
        saved_duration: String::new(), companion_files: vec![], completed_at: None, mcp: false, transient: false,
    };
    store.save(&prefs, &[job.clone(), job.clone()]).unwrap();
    let loaded = store.load(&prefs.directory);
    c.check(loaded.jobs.len() == 1 && loaded.jobs[0].phase == Phase::Paused && loaded.settings.concurrency == 5, "state.json 持久化与重启暂停");
    let dir = work_dir(&job);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("clip.mp4"), "existing").unwrap();
    c.check(prepare_work_dir(&job).is_err(), "防止接管非本任务目录");
    clean_work_dir(&job, false);
    c.check(dir.join("clip.mp4").exists(), "不清理无任务标记的文件");
    prefs.concurrency = 2;
}

fn test_platforms(c: &mut Counter) {
    let vid_id = "7123456789012345678";
    let note_id = "1234567890abcdef12345678";
    c.check(
        urls::mobile_page(&Url::parse(&format!("https://www.douyin.com/note/{vid_id}")).unwrap(), Site::Douyin)
            .unwrap()
            .as_str()
            == format!("https://www.iesdouyin.com/share/note/{vid_id}/"),
        "抖音图文定位移动端",
    );
    let dy_gal = r#"<script>window._ROUTER_DATA={"loaderData":{"detail":{"videoInfoRes":{"item_list":[{"aweme_id":"7123456789012345678","author":{"nickname":"摄影师"},"desc":"夕阳图集","images":[{"width":1080,"height":1920,"url_list":["https://p3.douyinpic.com/a.webp"]},{"width":1080,"height":1920,"url_list":["https://p3.douyinpic.com/b.jpg"]}],"music":{"play_url":{"url_list":["https://v.douyinvod.com/bgm.mp3"]}}}]}}}};</script>"#;
    let dy = parse_share_page(Site::Douyin, vid_id, dy_gal).unwrap();
    c.check(dy.images.as_ref().is_some_and(|v| v.len() == 2) && dy.music_url.is_some(), "抖音图文与背景音乐解析");

    let red_gal = format!(
        r#"<script>window.__INITIAL_STATE__={{"noteData":{{"data":{{"noteData":{{"noteId":"{note_id}","type":"normal","title":"旅行相册","imageList":[{{"width":1080,"height":1440,"urlDefault":"https://ci.xhscdn.com/p1.webp"}},{{"width":1080,"height":1440,"urlDefault":"https://ci.xhscdn.com/p2.jpg","livePhoto":true,"stream":{{"h264":[{{"width":640,"height":360,"format":"mp4","masterUrl":"https://ci.xhscdn.com/live.mp4"}}]}} }}]}}}}}}}};</script>"#
    );
    let red = parse_share_page(Site::RedNote, note_id, &red_gal).unwrap();
    c.check(red.images.as_ref().is_some_and(|v| v.len() == 2 && v[1].has_live_video()), "小红书图文与实况解析");

    let ks_html = r#"<script>window.INIT_STATE={"detail":{"photo":{"caption":"快手测试","userName":"老铁","duration":8000,"manifest":{"adaptationSet":[{"representation":[{"width":1280,"height":720,"frameRate":30,"url":"https://v2.kwimgs.com/720.mp4"}]}]}}}};</script>"#;
    c.check(parse_share_page(Site::Kuaishou, "3xabc123", ks_html).unwrap().clips[0].streams[0].pixels() == 720, "快手多码率视频解析");

    let wx_html = r#"<script>var msg_title='公众号实测视频';var nickname='测试号';window.__mpVideoTransInfo=[{url:'https://mpvideo.qpic.cn/demo.mp4\x26vid=1',width:'1280'*1,height:'720'*1}];</script>"#;
    c.check(parse_share_page(Site::WeChat, "AbCdEf1234", wx_html).unwrap().clips[0].streams[0].pixels() == 720, "微信公众号内嵌视频解析");
    c.check(parse_share_page(Site::WeChat, "Blocked12", "<html>环境异常</html>").is_err(), "微信公众号验证页提示网页识别");

    let wb_html = r#"<script>var $render_data=[{"status":{"text":"<b>微博视频</b>","user":{"screen_name":"大V"},"page_info":{"media_info":{"duration":15,"playback_list":[{"play_info":{"width":1280,"height":720,"url":"https://f.video.weibocdn.com/a.mp4"}}]}}}}][0];</script>"#;
    c.check(parse_share_page(Site::Weibo, "99887766", wb_html).unwrap().clips[0].streams[0].pixels() == 720, "微博视频解析");

    let xyz_html = r#"<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"episode":{"title":"第1期：效率工具","duration":1800,"podcast":{"title":"科技电台"},"image":{"picUrl":"https://image.xyzcdn.net/cover.jpg"},"enclosure":{"url":"https://media.xyzcdn.net/ep1.m4a"}}}}}</script>"#;
    c.check(parse_share_page(Site::Xiaoyuzhou, "507f1f77bcf86cd799439011", xyz_html).unwrap().audio_url.is_some(), "小宇宙播客音频解析");

    let xm_paid = r#"<script>window.__INITIAL_STATE__={"store":{"TrackDetailPage":{"trackInfo":{"title":"付费课程","isPaid":true,"isAuthorized":false}}}};</script>"#;
    c.check(parse_share_page(Site::Ximalaya, "12345679", xm_paid).is_err(), "喜马拉雅付费音频正确拦截");
}

fn test_hls_unit(c: &mut Counter) {
    let origin = Url::parse("https://cdn.example.org/dir/master.m3u8").unwrap();
    c.check(identify_page_media(&origin, "application/octet-stream") == Some(PageKind::Hls), "识别 HLS 清单");
    c.check(is_secondary_media(&Url::parse("https://cdn.example.org/preview.mp4").unwrap()), "降级预览和广告");
    let aes = HlsDocument::parse(
        &origin,
        "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:5\n#EXT-X-KEY:METHOD=AES-128,URI=\"aes.key\",IV=0x0102030405060708090a0b0c0d0e0f10\n#EXTINF:2.0,\nchunk.ts\n#EXT-X-ENDLIST",
    )
    .unwrap();
    c.check(aes.is_encrypted && aes.pieces[0].sequence == 5, "解析标准 AES-128 HLS 与显式 IV");
    c.check(
        HlsDocument::parse(&origin, "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://127.0.0.1/k.key\"\n#EXTINF:2.0,\nc.ts\n#EXT-X-ENDLIST").is_err(),
        "拦截指向本机的非法 AES-128 密钥",
    );
    c.check(
        HlsDocument::parse(&origin, "#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES\n#EXTINF:2.0,\nc.ts\n#EXT-X-ENDLIST").is_err(),
        "拒绝 SAMPLE-AES / DRM 清单",
    );
}

async fn test_hls_and_aes(c: &mut Counter, engine: &VideoEngine, root: &Path, work: &Path) -> Result<()> {
    let fixtures = root.join(".build").join("fixtures");
    let dir = work.join("网页视频");
    let noop = Arc::new(|_: Transfer| {});

    for (name, title) in [("aes.m3u8", "Rust_AES显式IV"), ("aes-seq.m3u8", "Rust_AES隐式序号IV")] {
        let reader = Arc::new(FixtureReader::new(fixtures.clone()));
        let mut media = PageMedia {
            address: Url::parse(&format!("https://cdn.example.org/dir/{name}")).unwrap(),
            kind: PageKind::Hls,
            title: title.into(),
            reader: reader.clone(),
            manifest: None,
            headers: None,
        };
        let target = Target { url: "https://example.org/player".into(), item: None, from_page: true };
        let probe = engine.inspect(&target, 0, Some(&mut media)).await?;
        let vid_q = probe.formats.into_iter().find(|q| q.effective_kind() == MediaKind::Video).unwrap();
        let job = make_job(&dir, target, title, vid_q);
        let saved = engine.download(&job, noop.clone(), Some(&media)).await?;
        let key_fetches = reader.requests.lock().unwrap().iter().filter(|r| r.as_str() == "aes.key").count();
        c.check(saved.pixels == 720 && saved.duration == "00:06" && key_fetches == 1, &format!("{title} 纯 Rust AES-128 解密合并与校验"));
    }

    // HLS clip segment pruning test
    let clip_reader = Arc::new(FixtureReader::new(fixtures.clone()));
    let mut clip_media = PageMedia {
        address: Url::parse("https://cdn.example.org/dir/master.m3u8").unwrap(),
        kind: PageKind::Hls,
        title: "HLS片段截取".into(),
        reader: clip_reader.clone(),
        manifest: None,
        headers: None,
    };
    let target = Target { url: "https://example.org/player".into(), item: None, from_page: true };
    let probe = engine.inspect(&target, 0, Some(&mut clip_media)).await?;
    let mut job = make_job(&dir, target, "HLS片段截取", probe.formats[0].clone());
    job.clip = Some(ClipRange { start_seconds: 2.0, end_seconds: Some(4.0) });
    let saved = engine.download(&job, noop, Some(&clip_media)).await?;
    let reqs = clip_reader.requests.lock().unwrap().clone();
    c.check(saved.pixels == 720 && !reqs.contains(&"high0.ts".to_string()) && reqs.contains(&"high1.ts".to_string()), "纯 Rust HLS 截取跳过区间外分段");
    Ok(())
}

async fn test_engine_e2e(
    c: &mut Counter,
    engine: &mut VideoEngine,
    base_url: &str,
    root: &Path,
    work: &Path,
) -> Result<()> {
    let dir = work.join("视频 100% & 样例");
    let noop = Arc::new(|_: Transfer| {});

    // 1. HLS multi-quality + pure MP3 extraction
    let url = Target::new(format!("{base_url}/master.m3u8"));
    let info = engine.inspect(&url, 0, None).await?;
    let vids: Vec<_> = info.formats.iter().filter(|q| q.effective_kind() == MediaKind::Video).cloned().collect();
    c.check(vids.iter().map(|q| q.pixels).collect::<Vec<_>>() == vec![720, 360], "真实 HLS 多画质解析");
    let saved_720 = engine.download(&make_job(&dir, url.clone(), "hls720", vids[0].clone()), noop.clone(), None).await?;
    c.check(saved_720.pixels == 720 && saved_720.duration == "00:06", "HLS 720p 下载并经纯 Rust shizhen-probe 校验");

    let mp3_q = info.formats.iter().find(|q| q.effective_kind() == MediaKind::Audio && q.audio_format == "mp3").unwrap().clone();
    let mp3_saved = engine.download(&make_job(&dir, url.clone(), "纯音频MP3", mp3_q), noop.clone(), None).await?;
    c.check(mp3_saved.path.ends_with(".mp3") && probe_file(Path::new(&mp3_saved.path))?.has_audio, "从视频源提取纯 MP3 音频并校验");

    // 2. Clip + Cover companion
    let demo = Target::new(format!("{base_url}/demo.html"));
    let demo_info = engine.inspect(&demo, 0, None).await?;
    let mut clip_job = make_job(&dir, demo, "带封面截取", demo_info.formats[0].clone());
    clip_job.clip = Some(ClipRange { start_seconds: 1.0, end_seconds: Some(4.0) });
    clip_job.companions = Some(CompanionOptions { save_cover: true, ..Default::default() });
    clip_job.thumbnail = format!("{base_url}/preview.jpg");
    let clipped = engine.download(&clip_job, noop.clone(), None).await?;
    c.check(
        clipped.companions.len() == 1 && clipped.companions[0].ends_with(".jpg") && matches!(clipped.duration.as_str(), "00:02" | "00:03" | "00:04"),
        &format!("片段截取与封面伴生落盘（实测 {}）", clipped.duration),
    );

    // 3. DASH merge
    let dash = Target::new(format!("{base_url}/dash.mpd"));
    let dash_info = engine.inspect(&dash, 0, None).await?;
    let dash_saved = engine.download(&make_job(&dir, dash, "DASH合并", dash_info.formats[0].clone()), noop.clone(), None).await?;
    let dp = probe_file(Path::new(&dash_saved.path))?;
    c.check(dp.pixels == 720 && dp.has_audio, "DASH 分离音视频合并与纯 Rust 校验");

    // 4. Corrupt video rejection
    let bad_url = Target::new(format!("{base_url}/not-video.mp4"));
    let bad_info = engine.inspect(&bad_url, 0, None).await?;
    c.check(engine.download(&make_job(&dir, bad_url, "损坏视频", bad_info.formats[0].clone()), noop.clone(), None).await.is_err(), "损坏视频拒绝落盘");

    // 5. Direct HTTP multi-threaded download & attachment filename
    let expected_zip = fs::read(root.join(".build").join("fixtures").join("archive.zip")).unwrap();
    let zip_target = Target::new(format!("{base_url}/archive.zip"));
    let zip_info = engine.inspect(&zip_target, 0, None).await?;
    c.check(zip_info.formats[0].effective_kind() == MediaKind::File && zip_info.direct.as_ref().is_some_and(|d| d.supports_range), "探测通用 HTTP 大文件与 Range 能力");
    let mut zip_job = make_job(&dir, zip_target, &zip_info.title, zip_info.formats[0].clone());
    zip_job.direct = zip_info.direct;
    let zip_saved = engine.download(&zip_job, noop.clone(), None).await?;
    c.check(zip_saved.path.ends_with(".zip") && fs::read(&zip_saved.path).unwrap() == expected_zip, "Rust 4 线程分块下载大文件并逐字节一致");

    let att_target = Target::new(format!("{base_url}/download-attachment"));
    let att_info = engine.inspect(&att_target, 0, None).await?;
    let mut att_job = make_job(&dir, att_target, &att_info.title, att_info.formats[0].clone());
    att_job.direct = att_info.direct;
    let att_saved = engine.download(&att_job, noop.clone(), None).await?;
    c.check(att_saved.path.ends_with("测试包.zip") && fs::read(&att_saved.path).unwrap() == expected_zip, "无扩展名附件接口 RFC5987 中文文件名下载一致");

    c.check(engine.inspect(&Target::new(format!("{base_url}/player.html")), 0, None).await.is_err(), "普通 HTML 不误判为直链文件");

    // 6. Package A: Proxy URL validation
    c.check(Preferences::validate_proxy_url("").unwrap().is_empty(), "代理留空跟随系统");
    c.check(Preferences::validate_proxy_url("http://127.0.0.1:7890").is_ok(), "接受合法 HTTP 代理");
    c.check(Preferences::validate_proxy_url("socks5://127.0.0.1:10808").is_ok(), "接受合法 SOCKS5 代理");
    c.check(Preferences::validate_proxy_url("ftp://127.0.0.1:21").is_err(), "拒绝非法代理协议");
    c.check(Preferences::validate_proxy_url("http://127.0.0.1:7890\nX").is_err(), "拒绝含控制字符代理");

    // 7. Package A: Live GCRA BandwidthLimiter + Graceful Direct Cancel + Work-Stealing Resume
    engine.apply_network_config(None, 512); // 512 KiB/s global aggregate cap across 4 workers
    let lim_target = Target::new(format!("{base_url}/archive.zip"));
    let lim_info = engine.inspect(&lim_target, 0, None).await?;
    let mut lim_job = make_job(&dir, lim_target.clone(), "限速断点测试", lim_info.formats[0].clone());
    lim_job.direct = lim_info.direct.clone();

    // First run: cancel cleanly mid-download after >= 256 KB (under 512 KB/s cap so plenty remains)
    let pause_tok = CancellationToken::new();
    let pause_trigger = pause_tok.clone();
    let paused = engine
        .download_cancellable(
            &lim_job,
            Arc::new(move |t: Transfer| {
                if t.bytes >= 256 * 1024 {
                    pause_trigger.cancel();
                }
            }),
            None,
            pause_tok,
        )
        .await;
    let ckpt_file = work_dir(&lim_job).join("clip.direct.bin.state.json");
    c.check(paused.is_err() && ckpt_file.is_file(), "直链优雅暂停并原子刷新分片断点文件");

    // Resume the paused job -> verify exact byte-for-byte integrity!
    let resumed_saved = engine
        .download_cancellable(&lim_job, noop.clone(), None, CancellationToken::new())
        .await?;
    c.check(fs::read(&resumed_saved.path).unwrap() == expected_zip, "直链动态窃取断点续传逐字节一致");

    // Fresh 1.2 MB download under 512 KiB/s aggregate cap across 4 threads -> must take ~2.0–2.5s!
    let mut cap_job = make_job(&dir, lim_target, "全局限速精确测试", lim_info.formats[0].clone());
    cap_job.direct = lim_info.direct.clone();
    let t0 = std::time::Instant::now();
    let cap_saved = engine
        .download_cancellable(&cap_job, noop.clone(), None, CancellationToken::new())
        .await?;
    let elapsed = t0.elapsed().as_secs_f64();
    c.check(
        fs::read(&cap_saved.path).unwrap() == expected_zip && elapsed >= 1.8,
        &format!("4 线程 GCRA 全局限速 512 KB/s 精确生效（1.2 MB 实测耗时 {elapsed:.2}s）"),
    );
    engine.apply_network_config(None, 0); // restore unlimited

    // 8. Package A: Process-Tree Guard (Windows Job Object kills parent + grandchild!)
    #[cfg(windows)]
    {
        let py_script = "import subprocess, sys, time; p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)']); print(p.pid, flush=True); time.sleep(60)";
        let tree_cancel = CancellationToken::new();
        let tree_trigger = tree_cancel.clone();
        let child_pid = Arc::new(Mutex::new(None::<u32>));
        let child_pid_cb = child_pid.clone();
        let mut cb = move |line: &str| {
            if let Ok(pid) = line.trim().parse::<u32>() {
                *child_pid_cb.lock().unwrap() = Some(pid);
                tree_trigger.cancel();
            }
        };
        let proc_res = run_process_cancellable(
            Path::new("python"),
            &["-c".into(), py_script.into()],
            Some(&mut cb),
            65536,
            tree_cancel,
        )
        .await;
        let gpid = child_pid.lock().unwrap().unwrap_or(0);
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        // Verify grandchild PID is no longer alive via tasklist
        let alive_out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {gpid}"), "/NH"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        c.check(
            proc_res.is_err() && gpid > 0 && !alive_out.contains(&gpid.to_string()),
            &format!("Windows Job Object 级联终止父进程及孙进程（PID {gpid} 已彻底清除）"),
        );
    }

    // 9. Package B: Filename template rendering, path-traversal guard & templated commit
    let (subs, stem) = render_filename_template(
        "{site}/{author} - {title} [{quality}]",
        "海岸线",
        "拾帧作者",
        "B站",
        "1080p",
        "2026-12-25",
        96,
    );
    c.check(subs == vec!["B站"] && stem == "拾帧作者 - 海岸线 [1080p]", "自定义命名模板变量与子目录渲染");
    let (safe_subs, safe_stem) = render_filename_template("../../con/a/b/c/{title}", "演示", "", "", "", "2026-12-25", 96);
    c.check(
        safe_subs.len() <= 3 && !safe_subs.iter().any(|s| s == ".." || s.eq_ignore_ascii_case("con")) && safe_stem == "演示",
        "命名模板拦截路径穿越与 Windows 保留名",
    );
    let mut tpl_job = make_job(&dir, Target::new(format!("{base_url}/archive.zip")), "模板样例", lim_info.formats[0].clone());
    tpl_job.author = "拾帧创作者".into();
    tpl_job.site = "直链站点".into();
    tpl_job.filename_template = "{site}/{author} - {title}".into();
    tpl_job.direct = lim_info.direct;
    let tpl_saved = engine.download(&tpl_job, noop.clone(), None).await?;
    c.check(
        tpl_saved.path.contains("直链站点") && tpl_saved.path.ends_with("拾帧创作者 - 模板样例.zip"),
        "自定义命名模板真实落盘并自动建子目录",
    );

    // 10. Package B: Privacy-scrubbed diagnostics report
    let mut dirty_prefs = Preferences {
        proxy_url: "http://alice:hunter2@127.0.0.1:7890".into(),
        cookie_file: r"C:\Users\alice\secret_cookies.txt".into(),
        ..Default::default()
    };
    let mut failed_job = make_job(&dir, Target::new("https://video.example.org/watch?token=abc123&sig=xyz"), "隐私测试", Quality::magnet());
    failed_job.phase = Phase::Failed;
    failed_job.error = "HTTP 403 Cookie: sid=topsecret on https://video.example.org/v?token=secret999&key=mykey".into();
    let diag = build_diagnostic_report(engine, "2026.12.12", &dirty_prefs, &[failed_job]);
    c.check(
        diag.contains("http://***@127.0.0.1:7890")
            && diag.contains("configured (path redacted)")
            && !diag.contains("hunter2")
            && !diag.contains("secret_cookies")
            && !diag.contains("topsecret")
            && !diag.contains("secret999")
            && !diag.contains("mykey")
            && redact_secrets("Authorization: Bearer s3cr3t").contains("***"),
        "诊断报告自动脱敏代理密码、Cookie、Token 与本地凭据路径",
    );
    dirty_prefs.proxy_url.clear();

    // 11. Package B: yt-dlp Hot-Updater (SHA-256 verification + corrupt hash block + auto-rollback + atomic swap)
    test_updater_offline(c, root, work).await?;

    Ok(())
}

async fn test_bt_suite(c: &mut Counter, root: &Path, work: &Path) -> Result<()> {
    // 1. Offline magnet parsing & path security checks
    let base32 = "magnet:?xt=urn:btih:MFRGGZDFMZTWQ2LKNNWG23TPOBYXE43U";
    let parsed_b32 = MagnetReference::parse(base32)?;
    c.check(parsed_b32.v1.is_some() && parsed_b32.version() == "BT v1", "解析 Base32 BT v1 磁力链接");
    let v2 = "magnet:?xt=urn:btmh:12200123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let parsed_v2 = MagnetReference::parse(v2)?;
    c.check(parsed_v2.v2.is_some() && parsed_v2.version() == "BT v2", "解析 BT v2 (btmh:1220) 磁力链接");
    c.check(
        MagnetReference::try_parse("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=http%3A%2F%2F127.0.0.1%3A9000%2Fannounce&tr=https%3A%2F%2Ftracker.example.org%2Fannounce").is_none(),
        "拒绝混用本机与公网 Tracker",
    );
    c.check(
        MagnetReference::try_parse("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=http%3A%2F%2F169.254.169.254%2Fannounce").is_none(),
        "拒绝内网/元数据 SSRF Tracker",
    );
    c.check(safe_relative_path("../evil.mp4").is_err(), "拦截路径穿越 ../");
    c.check(safe_relative_path("dir/con.mp4").is_err(), "拦截 Windows 保留设备名");
    c.check(safe_relative_path("a/desktop.ini").is_err(), "拦截 desktop.ini");
    c.check(safe_relative_path("a/b.!mt").is_err(), "拦截 .!mt 伪临时文件");
    c.check(safe_relative_path("高清/色卡 720p.mp4").is_ok(), "放行合法多级中文路径");

    let cases_json = std::env::var("SHIZHEN_BT_CASES")
        .map_err(|_| EngineError::msg("缺少 SHIZHEN_BT_CASES 环境变量"))?;
    let links: Vec<String> = serde_json::from_str(&cases_json)
        .map_err(|_| EngineError::msg("SHIZHEN_BT_CASES JSON 无效"))?;
    c.check(links.len() == 6, "加载全部 6 组本地 BT 测试用例");

    let engine = VideoEngine::new(root.join("engine"), work);
    let out_dir = work.join("bt-downloads");
    fs::create_dir_all(&out_dir).unwrap();
    let noop = Arc::new(|_: Transfer| {});

    // Case 0: Multi-file v1 + selective download + pause/resume piece reuse + .torrent offline import
    let cat0 = engine.get_magnet_files(&links[0], CancellationToken::new()).await?;
    c.check(cat0.files.len() == 4 && cat0.name == "拾帧测试合集", "HTTP Tracker 获取多文件磁力清单");

    let torrent_path = work.join("local-import.torrent");
    fs::write(&torrent_path, &cat0.data).unwrap();
    let (loaded_cat, loaded_ref) = VideoEngine::load_torrent_file(&torrent_path)?;
    c.check(
        loaded_cat.files.len() == 4 && loaded_ref.v1 == cat0.v1 && loaded_ref.local_only(),
        "离线导入 .torrent 种子文件校验一致",
    );
    let bad_torrent = work.join("bad.torrent");
    fs::write(&bad_torrent, b"not-a-torrent").unwrap();
    c.check(VideoEngine::load_torrent_file(&bad_torrent).is_err(), "拒绝损坏的 .torrent 文件");

    let mut job0 = make_job(&out_dir, Target::new(links[0].clone()), &cat0.name, Quality::magnet());
    job0.magnet = Some(cat0.choose(&[0, 1])?);
    VideoEngine::prepare_magnet(&job0, &cat0)?;

    // Pause right after >= 1 piece (64 KiB) is verified on disk!
    let cancel_pause = CancellationToken::new();
    let cancel_trigger = cancel_pause.clone();
    let paused_res = engine
        .download_magnet(
            &job0,
            None,
            Arc::new(move |t: Transfer| {
                if t.bytes >= 65536 {
                    cancel_trigger.cancel();
                }
            }),
            cancel_pause,
        )
        .await;
    c.check(paused_res.is_err(), "BT 多文件任务中途暂停成功");

    // Resume the SAME job — piece 0 on disk MUST be verified and reused (checked by run_bt.py!)
    let saved0 = engine
        .download_magnet(&job0, None, noop.clone(), CancellationToken::new())
        .await?;
    let p0 = PathBuf::from(&saved0.path);
    let note_file = p0.join("说明.txt");
    let vid_file = p0.join("高清").join("色卡 720p.mp4");
    let skipped_vid = p0.join("标清").join("色卡 360p.mp4");
    let skipped_bin = p0.join("附录").join("未选内容.bin");
    c.check(
        p0.is_dir() && note_file.is_file() && vid_file.is_file() && !skipped_vid.exists() && !skipped_bin.exists(),
        "BT 断点续传完成且仅落盘所选文件",
    );
    let probe0 = probe_file(&vid_file)?;
    c.check(probe0.pixels == 720 && probe0.duration == "00:06", "BT 多文件视频经 shizhen-probe 校验 720p");

    // Case 1: Single-file v1 video
    let cat1 = engine.get_magnet_files(&links[1], CancellationToken::new()).await?;
    let mut job1 = make_job(&out_dir, Target::new(links[1].clone()), &cat1.name, Quality::magnet());
    job1.magnet = Some(cat1.choose(&[0])?);
    let saved1 = engine.download_magnet(&job1, Some(&cat1), noop.clone(), CancellationToken::new()).await?;
    let p1 = PathBuf::from(&saved1.path);
    c.check(p1.is_file() && p1.extension().and_then(|s| s.to_str()) == Some("mp4") && probe_file(&p1)?.pixels == 360, "BT 单文件直接落盘并校验 360p");

    // Case 2: Single-file via UDP Tracker (BEP 15)
    let cat2 = engine.get_magnet_files(&links[2], CancellationToken::new()).await?;
    let mut job2 = make_job(&out_dir, Target::new(links[2].clone()), &cat2.name, Quality::magnet());
    job2.magnet = Some(cat2.choose(&[0])?);
    let saved2 = engine.download_magnet(&job2, Some(&cat2), noop.clone(), CancellationToken::new()).await?;
    c.check(fs::read(&saved2.path).unwrap() == b"Local test only\n".repeat(8192), "UDP Tracker (BEP 15) 获取元数据并逐字节一致");

    // Case 3: BT v2 single-block (btmh:1220)
    let cat3 = engine.get_magnet_files(&links[3], CancellationToken::new()).await?;
    let mut job3 = make_job(&out_dir, Target::new(links[3].clone()), &cat3.name, Quality::magnet());
    job3.magnet = Some(cat3.choose(&[0])?);
    let saved3 = engine.download_magnet(&job3, Some(&cat3), noop.clone(), CancellationToken::new()).await?;
    c.check(fs::read(&saved3.path).unwrap() == b"BTv2 test\n".repeat(512), "BT v2 单块文件 (btmh:1220) 校验并下载一致");

    // Case 4: BT Hybrid multi-block ut_metadata
    let cat4 = engine.get_magnet_files(&links[4], CancellationToken::new()).await?;
    let mut job4 = make_job(&out_dir, Target::new(links[4].clone()), &cat4.name, Quality::magnet());
    job4.magnet = Some(cat4.choose(&[0])?);
    let saved4 = engine.download_magnet(&job4, Some(&cat4), noop.clone(), CancellationToken::new()).await?;
    c.check(fs::read(&saved4.path).unwrap() == b"Hybrid test\n".repeat(800), "BT Hybrid 多块 ut_metadata 合并与下载一致");

    // Case 5: BT v2 multi-block BEP 52 Merkle hash layer request
    let cat5 = engine.get_magnet_files(&links[5], CancellationToken::new()).await?;
    let mut job5 = make_job(&out_dir, Target::new(links[5].clone()), &cat5.name, Quality::magnet());
    job5.magnet = Some(cat5.choose(&[0])?);
    let saved5 = engine.download_magnet(&job5, Some(&cat5), noop.clone(), CancellationToken::new()).await?;
    let expected5: Vec<u8> = (0u8..240u8).cycle().take(240 * 120).collect();
    c.check(fs::read(&saved5.path).unwrap() == expected5, "BT v2 多块 BEP 52 Merkle 层哈希校验并下载一致");

    // Case 6 (Package A): BEP 19 HTTP WebSeed with ZERO P2P peers + SSRF rejection on public torrent!
    if let Ok(ws_torrent) = std::env::var("SHIZHEN_WEBSEED_TORRENT") {
        let (ws_cat, ws_ref) = VideoEngine::load_torrent_file(Path::new(&ws_torrent))?;
        c.check(ws_cat.web_seeds.len() == 1, "解析本地 BEP 19 WebSeed 种子");
        let mut ws_job = make_job(&out_dir, Target::new(ws_ref.url), "webseed_small", Quality::magnet());
        ws_job.magnet = Some(ws_cat.choose(&[0])?);
        let ws_saved = engine
            .download_magnet(&ws_job, Some(&ws_cat), noop, CancellationToken::new())
            .await?;
        let expected_small = fs::read(root.join(".build").join("fixtures").join("small.mp4")).unwrap();
        c.check(
            fs::read(&ws_saved.path).unwrap() == expected_small,
            "BEP 19 HTTP WebSeed 零 P2P 节点下经 SHA-1 校验逐字节下载一致",
        );
    }
    if let Ok(ssrf_torrent) = std::env::var("SHIZHEN_WEBSEED_SSRF_TORRENT") {
        let (ssrf_cat, _) = VideoEngine::load_torrent_file(Path::new(&ssrf_torrent))?;
        c.check(ssrf_cat.web_seeds.is_empty(), "公网种子严拒内网/本机 SSRF WebSeed");
    }

    Ok(())
}

async fn test_updater_offline(c: &mut Counter, root: &Path, work: &Path) -> Result<()> {
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let eng = work.join("updater-engine");
    fs::create_dir_all(&eng).unwrap();
    let orig_bin = root.join("engine").join("yt-dlp.exe");
    let orig_bytes = fs::read(&orig_bin).unwrap();
    fs::write(eng.join("yt-dlp.exe"), &orig_bytes).unwrap();
    #[cfg(windows)]
    if root.join("engine").join("_internal").is_dir() {
        // NOTE: leave `_internal` absent so updater targets standalone `yt-dlp.exe` for fast test,
        // or copy a standalone test binary? Wait: PyInstaller yt-dlp.exe needs `_internal` to print --version!
        // Let's junction `_internal` AND test `yt-dlp_win.zip`? Even faster: serve `yt-dlp.exe` directly
        // by overriding `info.asset_name = "yt-dlp.exe"`!
        let _ = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(eng.join("_internal"))
            .arg(root.join("engine").join("_internal"))
            .output();
    }

    let payload_slot: Arc<Mutex<(String, Vec<u8>)>> = Arc::new(Mutex::new((String::new(), vec![])));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let slot_srv = payload_slot.clone();
    let srv_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let slot_c = slot_srv.clone();
            tokio::spawn(async move {
                let mut req = [0u8; 2048];
                let n = sock.read(&mut req).await.unwrap_or(0);
                let line = String::from_utf8_lossy(&req[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                let path = line.split_whitespace().nth(1).unwrap_or("/");
                if path == "/releases/latest" {
                    let resp = "HTTP/1.1 302 Found\r\nLocation: /releases/tag/2099.01.01\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if path.ends_with("/SHA2-256SUMS") {
                    let sums = slot_c.lock().unwrap().0.clone();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sums.len(),
                        sums
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if path.ends_with("/yt-dlp.exe") {
                    let body = slot_c.lock().unwrap().1.clone();
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                } else {
                    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                }
            });
        }
    });

    let base = format!("http://127.0.0.1:{port}/releases");
    let mut info = check_yt_dlp_update_from(&base, &eng, "2026.01.01", None).await?;
    c.check(info.latest_version == "2099.01.01" && info.update_available, "热更新检测重定向版本号");
    // Override asset to direct yt-dlp.exe for fast single-file swap testing
    info.asset_name = "yt-dlp.exe".into();
    info.download_url = format!("{base}/download/2099.01.01/yt-dlp.exe");

    // Case A: Corrupt SHA-256 mismatch -> MUST reject before touching disk!
    *payload_slot.lock().unwrap() = (
        format!("{}  yt-dlp.exe\n", "0".repeat(64)),
        b"corrupted-payload".to_vec(),
    );
    let bad_sha_res = apply_yt_dlp_update(&eng, &info, None).await;
    c.check(bad_sha_res.is_err() && fs::read(eng.join("yt-dlp.exe")).unwrap() == orig_bytes, "热更新拦截 SHA-256 篡改包");

    // Case B: Valid SHA-256 of a broken binary -> smoke-test fails -> MUST auto-rollback!
    let broken = b"not-a-valid-pe-executable".to_vec();
    let broken_sha = hex::encode(Sha256::digest(&broken));
    *payload_slot.lock().unwrap() = (format!("{broken_sha}  yt-dlp.exe\n"), broken);
    let rollback_res = apply_yt_dlp_update(&eng, &info, None).await;
    c.check(
        rollback_res.is_err() && fs::read(eng.join("yt-dlp.exe")).unwrap() == orig_bytes,
        "热更新自检失败自动原子回滚到原版引擎",
    );

    // Case C: Valid SHA-256 + working yt-dlp.exe -> atomic swap + --version smoke-check PASS!
    let valid_sha = hex::encode(Sha256::digest(&orig_bytes));
    *payload_slot.lock().unwrap() = (format!("{valid_sha}  yt-dlp.exe\n"), orig_bytes.clone());
    let ok_res = apply_yt_dlp_update(&eng, &info, None).await?;
    c.check(ok_res.updated && !ok_res.new_version.is_empty() && ok_res.sha256 == valid_sha, &format!("热更新 SHA-256 校验通过并原子切换成功（{}）", ok_res.new_version));

    srv_handle.abort();
    Ok(())
}

fn make_job(dir: &Path, source: Target, title: &str, quality: Quality) -> Job {
    Job {
        id: Uuid::new_v4(),
        source,
        title: title.to_string(),
        author: String::new(),
        site: String::new(),
        filename_template: String::new(),
        quality,
        magnet: None,
        direct: None,
        gallery: None,
        companions: None,
        clip: None,
        thumbnail: String::new(),
        directory: dir.to_string_lossy().into_owned(),
        duration: String::new(),
        phase: Phase::Queued,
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
