//! 拾帧 (Shizhen) Agent-Native CLI & Built-in Stdio MCP Server.
//!
//! Designed for zero-friction invocation by both humans and AI Agents:
//! - Pure JSON output on stdout (`--json`) or streaming progress NDJSON (`--ndjson`)
//! - Strict stdout/stderr separation when structured output is enabled
//! - Semantic exit codes (0=ok, 2=invalid_args, 3=unsupported_or_auth, 4=network, 5=drm, 6=io)
//! - Built-in standard MCP Server (`shizhen-cli mcp`) over stdio

mod mcp;
mod ops;

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::json;
use shizhen_model::{Transfer, display};

use crate::ops::{
    APP_VERSION, CliError, CliResult, DownloadParams, EnvOverrides, RuntimeEnv, op_doctor,
    op_download, op_history, op_inspect, op_parse, op_probe, op_sites, parse_i32_list,
    parse_usize_list,
};

#[derive(Debug, Default)]
struct GlobalOpts {
    json: bool,
    ndjson: bool,
    quiet: bool,
    env: EnvOverrides,
}

#[tokio::main]
async fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args == ["setup-engines"] {
        let Some(dir) = shizhen_engine::setup::portable_dir() else {
            eprintln!("请使用完整的 Windows 便携包。");
            return ExitCode::from(2);
        };
        return match shizhen_engine::setup::install(&dir, None, |msg| eprintln!("{msg}")).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => { eprintln!("{e}"); ExitCode::from(4) }
        };
    }
    if raw_args.is_empty() || matches!(raw_args[0].as_str(), "-h" | "--help" | "help") {
        print_help();
        return ExitCode::SUCCESS;
    }
    if matches!(raw_args[0].as_str(), "-V" | "--version" | "version") {
        println!("shizhen-cli {APP_VERSION}");
        return ExitCode::SUCCESS;
    }

    let (global, subcmd, sub_args) = match extract_global_and_subcmd(&raw_args) {
        Ok(v) => v,
        Err(err) => return emit_error(err, false),
    };

    if subcmd == "mcp" {
        let code = mcp::run_stdio_server(global.env).await;
        return ExitCode::from(code as u8);
    }

    let json_mode = global.json || global.ndjson;
    let res = dispatch(&subcmd, &sub_args, &global).await;
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => emit_error(err, json_mode),
    }
}

fn emit_error(err: CliError, json_mode: bool) -> ExitCode {
    let code = err.kind.exit_code();
    if json_mode {
        let payload = json!({
            "ok": false,
            "code": err.kind.code_str(),
            "exitCode": code,
            "error": err.message,
        });
        println!("{}", serde_json::to_string(&payload).unwrap_or_default());
    } else {
        eprintln!("错误 [{}]: {}", err.kind.code_str(), err.message);
    }
    ExitCode::from(code as u8)
}

fn take_opt_value(args: &[String], i: &mut usize, inline: Option<&str>, flag: &str) -> CliResult<String> {
    if let Some(v) = inline {
        return Ok(v.to_string());
    }
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| CliError::invalid(format!("参数 {flag} 缺少取值。")))
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    // Positional URLs and magnets contain '=' in their query strings.
    if arg.starts_with('-') && let Some((k, v)) = arg.split_once('=') {
        (k, Some(v))
    } else {
        (arg, None)
    }
}

fn extract_global_and_subcmd(args: &[String]) -> CliResult<(GlobalOpts, String, Vec<String>)> {
    let mut g = GlobalOpts::default();
    let mut subcmd: Option<String> = None;
    let mut rest = Vec::new();
    let mut i = 0;

    while i < args.len() {
        let raw = &args[i];
        let (flag, inline) = split_flag(raw);
        match flag {
            "--json" => g.json = true,
            "--ndjson" => g.ndjson = true,
            "-q" | "--quiet" if subcmd.as_deref() != Some("download") => g.quiet = true,
            "--engine-dir" => {
                g.env.engine_dir = Some(PathBuf::from(take_opt_value(args, &mut i, inline, flag)?));
            }
            "--data-dir" => {
                g.env.data_dir = Some(PathBuf::from(take_opt_value(args, &mut i, inline, flag)?));
            }
            "--proxy" => {
                g.env.proxy_url = Some(take_opt_value(args, &mut i, inline, flag)?);
            }
            "--limit-kbps" => {
                let v = take_opt_value(args, &mut i, inline, flag)?;
                g.env.speed_limit_kbps = Some(
                    v.parse::<u64>()
                        .map_err(|_| CliError::invalid(format!("无效的限速值：{v}")))?,
                );
            }
            "--threads" => {
                let v = take_opt_value(args, &mut i, inline, flag)?;
                g.env.direct_threads = Some(
                    v.parse::<usize>()
                        .map_err(|_| CliError::invalid(format!("无效的线程数：{v}")))?,
                );
            }
            "--cookie-file" => {
                g.env.cookie_file = Some(take_opt_value(args, &mut i, inline, flag)?);
            }
            _ => {
                if subcmd.is_none() && !raw.starts_with('-') {
                    subcmd = Some(raw.clone());
                } else {
                    rest.push(raw.clone());
                }
            }
        }
        i += 1;
    }

    let cmd = subcmd.ok_or_else(|| {
        CliError::invalid("缺少子命令。运行 `shizhen-cli --help` 查看所有可用子命令。")
    })?;
    Ok((g, cmd, rest))
}

async fn dispatch(cmd: &str, args: &[String], global: &GlobalOpts) -> CliResult<()> {
    let json_mode = global.json || global.ndjson;

    match cmd {
        "doctor" => {
            let env = RuntimeEnv::init(&global.env)?;
            let out = op_doctor(&env).await?;
            if json_mode {
                println!("{}", serde_json::to_string(&out).unwrap());
            } else {
                println!("拾帧 CLI v{}", out.version);
                println!(
                    "  引擎状态 : {} (yt-dlp {}, js={})",
                    if out.engine_ready { "就绪" } else { "缺失" },
                    out.engine_version,
                    out.js_runtime
                );
                println!("  引擎目录 : {}", out.engine_dir);
                println!("  默认保存 : {}", out.default_dir);
                println!(
                    "  网络配置 : proxy={} | limit={} KB/s | threads={}",
                    if out.proxy_url.is_empty() { "system" } else { &out.proxy_url },
                    out.speed_limit_kbps,
                    out.direct_threads
                );
            }
            Ok(())
        }

        "parse" => {
            let text = if args.is_empty() || (args.len() == 1 && args[0] == "-") {
                let mut buf = String::new();
                io::stdin()
                    .read_to_string(&mut buf)
                    .map_err(|_| CliError::io("读取标准输入失败。"))?;
                buf
            } else {
                args.join(" ")
            };
            let out = op_parse(&text);
            if json_mode {
                println!("{}", serde_json::to_string(&out).unwrap());
            } else if out.links.is_empty() {
                println!("未识别到有效链接（无效磁力 {} 条）。", out.invalid_magnets);
            } else {
                for l in &out.links {
                    println!("[{}] {}", l.site, l.url);
                }
            }
            Ok(())
        }

        "sites" => {
            let mut search: Option<String> = None;
            let mut limit = 50usize;
            let mut i = 0;
            while i < args.len() {
                let (flag, inline) = split_flag(&args[i]);
                match flag {
                    "-s" | "--search" => {
                        search = Some(take_opt_value(args, &mut i, inline, flag)?);
                    }
                    "-n" | "--limit" => {
                        let v = take_opt_value(args, &mut i, inline, flag)?;
                        limit = v
                            .parse()
                            .map_err(|_| CliError::invalid(format!("无效的 limit：{v}")))?;
                    }
                    other => return Err(CliError::invalid(format!("未知参数：{other}"))),
                }
                i += 1;
            }
            let env = RuntimeEnv::init(&global.env)?;
            let out = op_sites(&env, search.as_deref(), limit).await?;
            if json_mode {
                println!("{}", serde_json::to_string(&out).unwrap());
            } else {
                println!("支持站点总计 {} 个，当前匹配 {} 个：", out.total, out.matched);
                for s in &out.sites {
                    println!("  - {s}");
                }
            }
            Ok(())
        }

        "probe" => {
            let path = args
                .first()
                .ok_or_else(|| CliError::invalid("用法：shizhen-cli probe <本地文件路径> [--json]"))?;
            let out = op_probe(path)?;
            if json_mode {
                println!("{}", serde_json::to_string(&out).unwrap());
            } else {
                println!("文件     : {}", out.path);
                println!("容器/大小: {} · {}", out.container, out.size_label);
                println!(
                    "分辨率   : {}×{} ({}p) | 时长 {}",
                    out.width, out.height, out.pixels, out.duration
                );
                println!(
                    "轨道     : video={} | audio={} ({})",
                    out.has_video, out.has_audio, out.audio_codec
                );
            }
            Ok(())
        }

        "inspect" => {
            let mut target = String::new();
            let mut item: Option<i32> = None;
            let mut page = 0usize;
            let mut i = 0;
            while i < args.len() {
                let (flag, inline) = split_flag(&args[i]);
                match flag {
                    "--item" => {
                        let v = take_opt_value(args, &mut i, inline, flag)?;
                        item = Some(
                            v.parse()
                                .map_err(|_| CliError::invalid(format!("无效的分集序号：{v}")))?,
                        );
                    }
                    "--page" => {
                        let v = take_opt_value(args, &mut i, inline, flag)?;
                        page = v
                            .parse()
                            .map_err(|_| CliError::invalid(format!("无效的页码：{v}")))?;
                    }
                    other if other.starts_with('-') => {
                        return Err(CliError::invalid(format!("未知参数：{other}")));
                    }
                    pos => {
                        if !target.is_empty() {
                            target.push(' ');
                        }
                        target.push_str(pos);
                    }
                }
                i += 1;
            }
            if target.is_empty() {
                return Err(CliError::invalid(
                    "用法：shizhen-cli inspect <网址|磁力|.torrent> [--json]",
                ));
            }
            let env = RuntimeEnv::init(&global.env)?;
            let out = op_inspect(&env, &target, item, page).await?;
            if json_mode {
                println!("{}", serde_json::to_string(&out).unwrap());
            } else {
                println!("[{} / {}] {}", out.kind, out.site, out.title);
                if !out.author.is_empty() || !out.duration.is_empty() {
                    println!("  作者: {} | 时长: {}", out.author, out.duration);
                }
                if let Some(q) = &out.qualities {
                    for c in q.videos.iter().chain(q.audios.iter()).chain(q.others.iter()) {
                        println!(
                            "  [index:{}] {} ({}){}",
                            c.index,
                            c.label,
                            c.sub,
                            if c.recommended { " *推荐" } else { "" }
                        );
                    }
                }
                if let Some(mag) = &out.magnet {
                    println!("  种子文件 ({} 个, {})：", mag.files.len(), mag.total_size);
                    for f in &mag.files {
                        println!("    [{}] {} ({})", f.index, f.path, f.size);
                    }
                }
                if !out.entries.is_empty() {
                    println!("  合集分集 ({} 集)：", out.entries.len());
                    for e in out.entries.iter().take(20) {
                        println!("    [{}] {} ({})", e.index, e.title, e.duration);
                    }
                }
                if let Some(gal) = &out.gallery_items {
                    println!("  图文相册：共 {} 张图片", gal.len());
                }
            }
            Ok(())
        }

        "download" | "dl" => {
            let mut p = DownloadParams {
                include_live: true,
                include_music: true,
                sync_history: true,
                ..Default::default()
            };
            let mut i = 0;
            while i < args.len() {
                let (flag, inline) = split_flag(&args[i]);
                match flag {
                    "-o" | "--dir" | "--output" => {
                        p.directory = Some(take_opt_value(args, &mut i, inline, flag)?);
                    }
                    "-q" | "--quality" => {
                        p.quality = take_opt_value(args, &mut i, inline, flag)?;
                    }
                    "--item" => {
                        let v = take_opt_value(args, &mut i, inline, flag)?;
                        p.item = Some(
                            v.parse()
                                .map_err(|_| CliError::invalid(format!("无效的分集序号：{v}")))?,
                        );
                    }
                    "--clip" => {
                        p.clip = Some(take_opt_value(args, &mut i, inline, flag)?);
                    }
                    "--subtitles" => {
                        p.subtitles = take_opt_value(args, &mut i, inline, flag)?;
                    }
                    "--langs" | "--subtitle-langs" => {
                        p.subtitle_langs = Some(take_opt_value(args, &mut i, inline, flag)?);
                    }
                    "--auto-subs" => p.include_auto_subs = true,
                    "--cover" => p.save_cover = true,
                    "--danmaku" => p.save_danmaku = true,
                    "--files" => {
                        let v = take_opt_value(args, &mut i, inline, flag)?;
                        p.file_indices = Some(parse_usize_list(&v)?);
                    }
                    "--videos-only" => p.videos_only = true,
                    "--images" => {
                        let v = take_opt_value(args, &mut i, inline, flag)?;
                        p.image_indices = Some(parse_i32_list(&v)?);
                    }
                    "--no-live" => p.include_live = false,
                    "--no-music" => p.include_music = false,
                    "--webp-to-jpg" => p.convert_webp_to_jpg = Some(true),
                    "--template" => {
                        p.filename_template = Some(take_opt_value(args, &mut i, inline, flag)?);
                    }
                    "--no-history" => p.sync_history = false,
                    other if other.starts_with('-') => {
                        return Err(CliError::invalid(format!("未知参数：{other}")));
                    }
                    pos => {
                        if !p.target.is_empty() {
                            p.target.push(' ');
                        }
                        p.target.push_str(pos);
                    }
                }
                i += 1;
            }
            if p.target.is_empty() {
                return Err(CliError::invalid(
                    "用法：shizhen-cli download <网址|磁力|.torrent> [选项] [--json]",
                ));
            }

            let env = RuntimeEnv::init(&global.env)?;
            let ndjson = global.ndjson;
            let quiet = global.quiet || (global.json && !ndjson);
            let last_tick = Arc::new(Mutex::new(Instant::now() - std::time::Duration::from_secs(1)));

            let progress_cb: Arc<dyn Fn(Transfer) + Send + Sync> = Arc::new(move |t: Transfer| {
                if quiet {
                    return;
                }
                let mut prev = last_tick.lock().unwrap();
                let now = Instant::now();
                if now.duration_since(*prev).as_millis() < 250 && t.percent < 99.9 {
                    return;
                }
                *prev = now;
                if ndjson {
                    let ev = json!({
                        "event": "progress",
                        "percent": (t.percent * 10.0).round() / 10.0,
                        "bytes": t.bytes,
                        "total": t.total,
                        "totalEstimated": t.total_estimated,
                        "speedBps": t.speed.round() as u64,
                        "etaSec": t.eta,
                        "step": t.step,
                        "peers": t.peers,
                    });
                    println!("{}", serde_json::to_string(&ev).unwrap_or_default());
                } else {
                    let spd = if t.speed > 1.0 {
                        format!("{}/s", display::size(t.speed))
                    } else {
                        String::new()
                    };
                    eprint!("\r  [{:5.1}%] {} {}    ", t.percent, t.step, spd);
                    let _ = io::stderr().flush();
                }
            });

            let out = op_download(&env, p, progress_cb).await?;
            if ndjson {
                println!("{}", serde_json::to_string(&json!({ "event": "done", "result": out })).unwrap());
            } else if global.json {
                println!("{}", serde_json::to_string(&out).unwrap());
            } else {
                if !quiet {
                    eprintln!();
                }
                println!("下载完成：{}", out.file_path);
                println!(
                    "  规格: {} | 大小: {} | 时长: {}",
                    out.quality,
                    out.size_label,
                    if out.duration.is_empty() { "-" } else { &out.duration }
                );
                if !out.companions.is_empty() {
                    println!("  伴生文件 ({})：", out.companions.len());
                    for c in &out.companions {
                        println!("    - {c}");
                    }
                }
            }
            Ok(())
        }

        "history" => {
            let mut kind = "all".to_string();
            let mut query = String::new();
            let mut limit = 20usize;
            let mut i = 0;
            while i < args.len() {
                let (flag, inline) = split_flag(&args[i]);
                match flag {
                    "--kind" => kind = take_opt_value(args, &mut i, inline, flag)?,
                    "--query" | "-s" => query = take_opt_value(args, &mut i, inline, flag)?,
                    "-n" | "--limit" => {
                        let v = take_opt_value(args, &mut i, inline, flag)?;
                        limit = v
                            .parse()
                            .map_err(|_| CliError::invalid(format!("无效的 limit：{v}")))?;
                    }
                    other => return Err(CliError::invalid(format!("未知参数：{other}"))),
                }
                i += 1;
            }
            let env = RuntimeEnv::init(&global.env)?;
            let out = op_history(&env, &kind, &query, limit);
            if json_mode {
                println!("{}", serde_json::to_string(&out).unwrap());
            } else {
                println!(
                    "已完成 {} 条（队列进行中 {} 条）：",
                    out.counts.all, out.active_queue_count
                );
                for it in &out.items {
                    println!(
                        "  [{}] {} ({}, {}) -> {}",
                        it.quality_badge, it.title, it.file_size_label, it.completed_label, it.file_path
                    );
                }
            }
            Ok(())
        }

        other => Err(CliError::invalid(format!(
            "未知子命令 '{other}'。运行 `shizhen-cli --help` 查看帮助。"
        ))),
    }
}

fn print_help() {
    println!(
        r#"拾帧 shizhen-cli v{APP_VERSION} — Agent 原生全能下载 CLI & 内置 MCP Server

用法:
  shizhen-cli <子命令> [参数] [全局选项]

子命令:
  setup-engines                   下载并校验便携版引擎（可使用 engine-cache）
  doctor                          检查引擎、QuickJS 运行时与网络配置状态
  parse <文本|->                  从分享口令/文案中提取链接并识别平台
  inspect <目标>                  探测视频/音频/合集/图集/直链/磁力/.torrent 信息
  download <目标> [选项]          无头高速下载并输出本地文件路径（别名: dl）
  probe <本地文件>                纯 Rust 音视频探测（零 ffprobe）
  sites [--search <词>]           查询支持的 1600+ 站点列表
  history [--kind <类型>]         查看/搜索已完成下载历史
  mcp                             启动标准 Stdio MCP Server（JSON-RPC 2.0）

download 常用选项:
  -o, --dir <目录>                输出目录（默认沿用拾帧配置）
  -q, --quality <规格>            auto|best|4k|1080p|720p|480p|audio|mp3|flac|index:<n>
  --clip <起-止>                  片段截取，例如 00:15-01:30 或 01:00-
  --subtitles <模式>              none|external|embed
  --langs <语言>                  字幕语言列表，例如 zh-Hans,en
  --cover / --danmaku             同时保存高清封面 / B 站外挂 ASS 弹幕
  --item <序号>                   合集/播放列表中的指定分集序号
  --files <0,2> / --videos-only   磁力/.torrent 按序号或仅视频下载
  --images <1,2> / --webp-to-jpg  图文相册选图 / WebP 转 JPG（默认保留原图）
  --template <模板>               自定义命名模板，如 "{{site}}/{{author}} - {{title}}"
  --no-history                    不写入桌面端已完成历史

全局选项（适用于所有子命令与 mcp）:
  --json                          stdout 输出纯净单行 JSON（进度静默，专为 Agent 设计）
  --ndjson                        stdout 输出逐行 NDJSON 进度事件 + done 结果
  --proxy <URL>                   HTTP/SOCKS5 代理地址
  --limit-kbps <KB/s>             下载限速（0=不限速）
  --threads <1-8>                 直链多线程并发数
  --cookie-file <路径>            可选 Netscape cookies.txt 文件
  --engine-dir / --data-dir       覆盖引擎目录或配置数据目录

退出码规范:
  0 = 成功 | 2 = 参数无效 | 3 = 链接不支持或需网页登录 | 4 = 网络/引擎错误 | 5 = DRM 受保护 | 6 = 文件 I/O 错误"#
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_flags_split_on_equals() {
        for url in ["magnet:?xt=urn:btih:example&tr=local", "https://example.org/v?token=a&exp=1"] {
            assert_eq!(split_flag(url), (url, None));
        }
        assert_eq!(split_flag("--threads=4"), ("--threads", Some("4")));
    }
}
