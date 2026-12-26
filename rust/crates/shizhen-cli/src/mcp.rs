//! Built-in Stdio MCP (Model Context Protocol) Server for Shizhen (`shizhen-cli mcp`).
//!
//! Speaks standard newline-delimited JSON-RPC 2.0 over stdin/stdout (compatible with
//! MCP 2024-11-05 and 2025-03-26). Zero stdout logging pollution; all errors surface as
//! structured JSON-RPC errors or MCP tool results with `isError: true`.

use std::io::{BufRead, Write};

use serde_json::{Value, json};
use shizhen_engine::queue::{self, Request};
use uuid::Uuid;

use crate::ops::{
    APP_VERSION, DownloadParams, EnvOverrides, RuntimeEnv, mcp_download, op_doctor, op_history,
    op_inspect, op_parse, op_probe,
};

pub async fn run_stdio_server(base_overrides: EnvOverrides) -> i32 {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut downloads = tokio::task::JoinSet::new();
    while let Some(raw_line) = rx.recv().await {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(err) => {
                write_json(&json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                }));
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        // JSON-RPC notifications have no `id` and MUST NOT produce a response.
        let Some(req_id) = id else {
            continue;
        };

        while downloads.try_join_next().is_some() {}
        if method == "tools/call" && params["name"] == "shizhen_download_media" {
            if downloads.len() >= 32 {
                write_json(
                    &json!({"jsonrpc":"2.0","id":req_id,"error":{"code":-32000,"message":"Too many pending downloads"}}),
                );
                continue;
            }
            let ov = base_overrides.clone();
            downloads.spawn(async move {
                write_json(&handle_tool_call(&req_id, &params, &ov).await);
            });
            continue;
        }
        let resp = match method {
            "initialize" => handle_initialize(&req_id, &params),
            "ping" => json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "tools": tool_definitions() }
            }),
            "tools/call" => handle_tool_call(&req_id, &params, &base_overrides).await,
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };
        write_json(&resp);
    }
    while downloads.join_next().await.is_some() {}
    0
}

fn write_json(val: &Value) {
    let mut out = std::io::stdout().lock();
    if let Ok(line) = serde_json::to_string(val) {
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

fn handle_initialize(id: &Value, params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("2025-03-26");
    let negotiated = match requested {
        "2024-11-05" | "2025-03-26" | "2025-06-18" => requested,
        _ => "2025-03-26",
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": negotiated,
            "capabilities": {
                "tools": { "listChanged": false }
            },
            "serverInfo": {
                "name": "shizhen",
                "title": "拾帧 · 全能下载器",
                "version": APP_VERSION
            },
            "instructions": "Use shizhen_parse_links to extract URLs from messy share text, shizhen_inspect_media to preview qualities/files, shizhen_download_media to download video/audio/gallery/direct/torrent media to disk, shizhen_probe_local_media to inspect local files without ffprobe, and shizhen_list_history to check completed downloads. With the desktop running, use waitForCompletion=false to enqueue, shizhen_queue_status to monitor and shizhen_control_job to pause, resume or cancel."
        }
    })
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "shizhen_doctor",
            "description": "Check Shizhen download engine readiness, yt-dlp version, QuickJS runtime, default download directory, and active network settings.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "shizhen_parse_links",
            "description": "Extract deduplicated video, podcast, gallery, direct, and magnet URLs plus detected platform names from raw share text (Douyin, Xiaohongshu, Bilibili, Kuaishou, WeChat, Weibo, Xiaoyuzhou, YouTube, etc.).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "Raw text or share copy containing one or more links or magnets." }
                },
                "required": ["text"],
                "additionalProperties": false
            }
        },
        {
            "name": "shizhen_inspect_media",
            "description": "Inspect a media URL, share text, magnet link, or local .torrent file without downloading. Returns title, author, duration, grouped video/audio qualities (4K/1080p/MP3/FLAC), playlist entries, gallery items, or torrent files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "HTTP/HTTPS URL, share snippet, magnet:? URI, or absolute path to a .torrent file." },
                    "item": { "type": "integer", "description": "Optional 1-based playlist item index to inspect." },
                    "page": { "type": "integer", "description": "Optional 0-based playlist page number." }
                },
                "required": ["target"],
                "additionalProperties": false
            }
        },
        {
            "name": "shizhen_download_media",
            "description": "Download video, pure audio (original/MP3/FLAC), gallery album, multi-threaded direct file, or magnet/.torrent to disk and return the exact saved file path(s) and metadata.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "HTTP/HTTPS URL, share snippet, magnet:? URI, or local .torrent path." },
                    "directory": { "type": "string", "description": "Output directory path. Omit to use Shizhen default download directory." },
                    "quality": { "type": "string", "description": "Preferred quality: auto, best, 4k, 1080p, 720p, 480p, audio, mp3, flac, or index:<n>." },
                    "item": { "type": "integer", "description": "Optional 1-based playlist episode index." },
                    "clip": { "type": "string", "description": "Optional time range to trim, e.g. '00:15-01:30' or '01:00-'." },
                    "subtitles": { "type": "string", "enum": ["none", "external", "embed"], "description": "Subtitle download mode." },
                    "subtitleLangs": { "type": "string", "description": "Comma-separated preferred subtitle language codes (default zh-Hans,zh-Hant,zh,en)." },
                    "saveCover": { "type": "boolean", "description": "Also save HD cover image next to the video." },
                    "saveDanmaku": { "type": "boolean", "description": "Also save Bilibili danmaku as external ASS subtitle." },
                    "videosOnly": { "type": "boolean", "description": "For magnet/.torrent: only download video files." },
                    "fileIndices": { "type": "array", "items": { "type": "integer" }, "description": "For magnet/.torrent: specific file indices from inspect output." },
                    "imageIndices": { "type": "array", "items": { "type": "integer" }, "description": "For galleries: specific 1-based image indices." },
                    "convertWebpToJpg": { "type": "boolean", "description": "For galleries: convert WebP images to JPG (default preserves original format)." },
                    "filenameTemplate": { "type": "string", "description": "Optional filename template using {title}, {author}, {site}, {quality}, {date}." },
                    "proxy": { "type": "string", "description": "Standalone only. Desktop queue uses the shared proxy." },
                    "speedLimitKbps": { "type": "integer", "description": "Standalone only, KB/s (0 = unlimited). Desktop queue uses its shared limit." },
                    "waitForCompletion": { "type": "boolean", "description": "Default true returns the saved file. False returns a jobId immediately after the running Windows desktop accepts the job. Use shizhen_queue_status and shizhen_control_job." },
                    "syncHistory": { "type": "boolean", "description": "Record completed download in Shizhen desktop history (default true)." }
                },
                "required": ["target"],
                "additionalProperties": false
            }
        },
        {
            "name": "shizhen_queue_status",
            "description": "List active MCP downloads in the running desktop queue or query a specific MCP job including completion, bytes, speed, progress and ETA.",
            "inputSchema":{"type":"object","properties":{"jobId":{"type":"string","format":"uuid"}},"additionalProperties":false}
        },
        {
            "name": "shizhen_control_job",
            "description": "Pause, resume or cancel an active MCP desktop download by ID. Cancel removes partial data. Never deletes completed files or controls manual tasks.",
            "inputSchema":{"type":"object","properties":{"jobId":{"type":"string","format":"uuid"},"action":{"type":"string","enum":["pause","resume","cancel"]}},"required":["jobId","action"],"additionalProperties":false}
        },
        {
            "name": "shizhen_probe_local_media",
            "description": "Probe a local video or audio file (resolution, duration, container, video/audio streams, size) using Shizhen's pure-Rust probe without ffprobe.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Absolute path to a local video or audio file." }
                },
                "required": ["path"],
                "additionalProperties": false
            }
        },
        {
            "name": "shizhen_list_history",
            "description": "List and search completed downloads stored in Shizhen history, filterable by media kind and keyword.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["all", "Video", "Audio", "Gallery", "File", "Magnet"], "description": "Filter by media category (default all)." },
                    "query": { "type": "string", "description": "Optional keyword matching title, author, or site." },
                    "limit": { "type": "integer", "description": "Maximum number of entries to return (default 20)." }
                },
                "additionalProperties": false
            }
        }
    ])
}

async fn handle_tool_call(id: &Value, params: &Value, base_ov: &EnvOverrides) -> Value {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let result: Result<Value, (String, String)> = match name {
        "shizhen_doctor" => match RuntimeEnv::init(base_ov) {
            Ok(env) => op_doctor(&env)
                .await
                .map(|v| serde_json::to_value(v).unwrap())
                .map_err(|e| (e.kind.code_str().into(), e.message)),
            Err(e) => Err((e.kind.code_str().into(), e.message)),
        },
        "shizhen_parse_links" => {
            let text = args.get("text").and_then(Value::as_str).unwrap_or("");
            Ok(serde_json::to_value(op_parse(text)).unwrap())
        }
        "shizhen_inspect_media" => {
            let target = args.get("target").and_then(Value::as_str).unwrap_or("");
            let item = args.get("item").and_then(Value::as_i64).map(|n| n as i32);
            let page = args
                .get("page")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(0);
            match RuntimeEnv::init(base_ov) {
                Ok(env) => op_inspect(&env, target, item, page)
                    .await
                    .map(|v| serde_json::to_value(v).unwrap())
                    .map_err(|e| (e.kind.code_str().into(), e.message)),
                Err(e) => Err((e.kind.code_str().into(), e.message)),
            }
        }
        "shizhen_download_media" => {
            let mut ov = base_ov.clone();
            if let Some(p) = args.get("proxy").and_then(Value::as_str) {
                ov.proxy_url = Some(p.to_string());
            }
            if let Some(l) = args.get("speedLimitKbps").and_then(Value::as_u64) {
                ov.speed_limit_kbps = Some(l);
            }
            let dp = DownloadParams {
                target: args
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                directory: args
                    .get("directory")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                quality: args
                    .get("quality")
                    .and_then(Value::as_str)
                    .unwrap_or("auto")
                    .to_string(),
                item: args.get("item").and_then(Value::as_i64).map(|n| n as i32),
                clip: args
                    .get("clip")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                subtitles: args
                    .get("subtitles")
                    .and_then(Value::as_str)
                    .unwrap_or("none")
                    .to_string(),
                subtitle_langs: args
                    .get("subtitleLangs")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                include_auto_subs: false,
                save_cover: args
                    .get("saveCover")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                save_danmaku: args
                    .get("saveDanmaku")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                file_indices: args
                    .get("fileIndices")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_u64)
                            .map(|n| n as usize)
                            .collect()
                    }),
                videos_only: args
                    .get("videosOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                image_indices: args
                    .get("imageIndices")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_i64)
                            .map(|n| n as i32)
                            .collect()
                    }),
                include_live: true,
                include_music: true,
                convert_webp_to_jpg: args.get("convertWebpToJpg").and_then(Value::as_bool),
                filename_template: args
                    .get("filenameTemplate")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                sync_history: args
                    .get("syncHistory")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
            };
            match RuntimeEnv::init(&ov) {
                Ok(env) => {
                    let wait = args
                        .get("waitForCompletion")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let overrides = ov.proxy_url.is_some()
                        || ov.speed_limit_kbps.is_some()
                        || ov.direct_threads.is_some()
                        || ov.cookie_file.is_some();
                    mcp_download(&env, dp, wait, overrides)
                        .await
                        .map_err(|e| (e.kind.code_str().into(), e.message))
                }
                Err(e) => Err((e.kind.code_str().into(), e.message)),
            }
        }
        "shizhen_probe_local_media" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("");
            op_probe(path)
                .map(|v| serde_json::to_value(v).unwrap())
                .map_err(|e| (e.kind.code_str().into(), e.message))
        }
        "shizhen_queue_status" | "shizhen_control_job" => queue_tool(name, &args, base_ov)
            .await
            .map_err(|msg| ("queue_error".into(), msg)),
        "shizhen_list_history" => {
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("all");
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(20);
            match RuntimeEnv::init(base_ov) {
                Ok(env) => Ok(serde_json::to_value(op_history(&env, kind, query, limit)).unwrap()),
                Err(e) => Err((e.kind.code_str().into(), e.message)),
            }
        }
        _ => {
            return json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32602, "message": format!("Unknown tool: {name}") }
            });
        }
    };

    match result {
        Ok(val) => {
            let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into());
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": val,
                    "isError": false
                }
            })
        }
        Err((code, msg)) => {
            let err_obj = json!({ "ok": false, "code": code, "error": msg });
            let text = serde_json::to_string(&err_obj).unwrap_or_else(|_| msg.clone());
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": text }],
                    "structuredContent": err_obj,
                    "isError": true
                }
            })
        }
    }
}

async fn queue_tool(name: &str, args: &Value, ov: &EnvOverrides) -> Result<Value, String> {
    let id = args
        .get("jobId")
        .map(|v| Uuid::parse_str(v.as_str().unwrap_or_default()).map_err(|_| "无效的任务 ID"))
        .transpose()?;
    let control = name == "shizhen_control_job";
    let req = if control {
        let action = serde_json::from_value(args["action"].clone())
            .map_err(|_| "操作应为 pause、resume 或 cancel")?;
        Request::Control(id.ok_or("请提供任务 ID")?, action)
    } else if let Some(id) = id {
        Request::Status(id)
    } else {
        Request::List
    };
    let dir = ov
        .data_dir
        .clone()
        .unwrap_or_else(crate::ops::resolve_data_dir);
    let rows = queue::call(&dir, req)
        .await?
        .ok_or("请先打开同一数据目录的拾帧桌面端")?;
    if control && rows.is_empty() {
        return Ok(json!({"ok":true,"jobId":id,"phase":"Cancelled"}));
    }
    Ok(json!({"ok":true,"jobs":rows}))
}
