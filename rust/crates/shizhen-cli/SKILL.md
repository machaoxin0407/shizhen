---
name: shizhen-downloader
description: Download videos, pure audio (MP3/FLAC/original), galleries/albums, podcasts, direct files, and BitTorrent/magnet files from supported sites (Bilibili, YouTube, Douyin, Xiaohongshu, Kuaishou, WeChat, Weibo, Xiaoyuzhou, Ximalaya, etc.) using Shizhen CLI or its built-in Stdio MCP Server.
---

# 拾帧 (Shizhen) Agent CLI & MCP Skill

Use `shizhen-cli.exe` (built next to `shizhen.exe` with the local script, with `SHIZHEN_ENGINE_DIR` pointing to your engine directory) for headless media extraction, downloading, clipping, subtitle/danmaku capture, and local media probing — without launching the GUI.

Portable users: run `shizhen-cli.exe setup-engines` once in the extracted directory, or use the desktop setup button.

## Quick Decision: CLI vs Built-in MCP

- **Shell-capable agents** (Antigravity, Claude Code, Codex, scripts): invoke `shizhen-cli.exe <subcommand> --json` directly.
- **MCP clients** (Claude Desktop, Cursor, Cherry Studio, Antigravity MCP): register `shizhen-cli.exe mcp` as a stdio MCP server (see config below).

## Core CLI Commands (Always pass `--json` for structured output)

```bash
# 1. Verify engine readiness (yt-dlp + QuickJS-NG + ffmpeg)
shizhen-cli.exe doctor --json

# 2. Extract real URLs & platform names from messy share copy (Douyin/XHS/Bilibili/etc.)
shizhen-cli.exe parse "复制打开抖音 https://v.douyin.com/abc123/" --json

# 3. Inspect qualities (4K/1080p/MP3/FLAC), playlist entries, gallery images, or .torrent files
shizhen-cli.exe inspect "https://www.bilibili.com/video/BV..." --json

# 4. Download video / pure audio / clip / subtitles / cover / Bilibili danmaku
shizhen-cli.exe download "https://www.bilibili.com/video/BV..." \
  -o "D:\Media" -q 1080p --clip 00:15-01:30 --subtitles external --cover --danmaku --json

# Extract pure MP3 or FLAC audio
shizhen-cli.exe download "https://www.youtube.com/watch?v=..." -q mp3 --json

# Stream real-time NDJSON progress events + final "done" object
shizhen-cli.exe download "https://example.com/archive.zip" -o "D:\Files" --ndjson

# Download only video files from a magnet or .torrent
shizhen-cli.exe download "magnet:?xt=urn:btih:..." --videos-only --json

# 5. Probe a local video/audio file without ffprobe (pure Rust)
shizhen-cli.exe probe "D:\Media\clip.mp4" --json

# 6. Search completed download history shared with Shizhen desktop
shizhen-cli.exe history --kind Video --query "旅行" --limit 10 --json
```

## Output & Exit Code Contract

- `--json`: `stdout` contains **strictly one JSON line** (`{"ok":true,...}` or `{"ok":false,"code":"...","exitCode":N,"error":"..."}`). Progress output is silenced.
- `--ndjson`: `stdout` emits `{"event":"progress",...}` lines followed by `{"event":"done","result":{...}}`.
- **Exit codes**:
  - `0` — Success
  - `2` — `invalid_args`: Invalid flag, bad clip range, or playlist missing `--item <n>`
  - `3` — `unsupported_or_auth`: Site unsupported, paid content, or login required (respect access restrictions and never request secrets in chat)
  - `4` — `network_or_engine`: Transient network/proxy/timeout/engine failure (safe to retry or pass `--proxy`)
  - `5` — `drm_protected`: Media is DRM-protected (do not retry)
  - `6` — `io_error`: Missing local file or output directory permission error

## Built-in Stdio MCP Server Configuration

Use a stable installation folder. Replace the example command with the absolute path of the CLI next to the current desktop executable. Restart the client’s stdio session after an upgrade.

```json
{
  "mcpServers": {
    "shizhen": {
      "command": "C:\\Path\\To\\Shizhen\\shizhen-cli.exe",
      "args": ["mcp"]
    }
  }
}
```

Exposed MCP tools:
1. `shizhen_doctor` — Check engine readiness, versions, and network defaults
2. `shizhen_parse_links` — Extract links & platforms from share text
3. `shizhen_inspect_media` — Preview qualities, playlist items, gallery photos, or torrent files
4. `shizhen_download_media` — Download media/files with quality, clip, subtitle/cover/danmaku, proxy, and limit controls
5. `shizhen_probe_local_media` — Probe local video/audio files in pure Rust (zero ffprobe)
6. `shizhen_list_history` — Search completed downloads

7. `shizhen_queue_status` — List unfinished MCP jobs or pass `jobId` for one job, including completed results
8. `shizhen_control_job` — Pass `jobId` and `action` (`pause`, `resume`, `cancel`). Cancel removes partial data only. Manual desktop jobs cannot be controlled.

### Desktop queue on Windows

Open Shizhen using the same data directory. Send `shizhen_download_media` with `{"target":"https://example.org/video.mp4","waitForCompletion":false}`. After inspection the desktop accepts the task and returns `jobId`. Call `shizhen_queue_status` with `{"jobId":"<id>"}` and read `jobs[0]` for phase, bytes, speedBps, etaSec and final filePath. Use `shizhen_control_job` with `{"jobId":"<id>","action":"pause"}`. Wait for Paused before resuming. If a connection drops, check the queue before retrying.

With the default `waitForCompletion:true`, the call waits for the saved file. If the desktop is closed when the request starts, the download runs independently. Async submission and live controls require the desktop. Desktop jobs use shared concurrency, bandwidth, proxy, cookies and thread settings. Remove per-request network overrides when using the queue. `syncHistory:false` keeps a desktop task in memory only, with the result available by ID for 90 seconds after completion. Such tasks cannot resume after app exit.
