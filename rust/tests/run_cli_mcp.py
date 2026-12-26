"""End-to-end verification for Agent-native shizhen-cli (--json / --ndjson / exit codes) and built-in Stdio MCP Server."""
from __future__ import annotations
from http.server import ThreadingHTTPServer
from pathlib import Path
import json
import os
import subprocess
import sys
import tempfile
import threading

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(ROOT / "tests"))
import fixtures  # noqa: E402


def run_json(cli: Path, args: list[str], env: dict[str, str], expect_code: int = 0) -> dict:
    p = subprocess.run(
        [str(cli), *args],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=90,
    )
    assert p.returncode == expect_code, (
        f"Expected exit {expect_code}, got {p.returncode} for {args}\nstdout={p.stdout}\nstderr={p.stderr}"
    )
    raw = p.stdout.strip()
    assert raw, f"Expected JSON on stdout for {args}, stderr={p.stderr}"
    return json.loads(raw)


def main():
    pkg_dir = ROOT / "dist" / "\u62fe\u5e27-rust-v2.3.0"
    cli = pkg_dir / "shizhen-cli.exe"
    assert cli.is_file(), f"Missing packaged CLI: {cli}"
    assert (pkg_dir / "SKILL.md").is_file(), "Missing SKILL.md in release package"

    fixtures.generate()
    os.chdir(fixtures.DATA)
    server = ThreadingHTTPServer(("127.0.0.1", 0), fixtures.Handler)
    server.resumed = False
    base = f"http://127.0.0.1:{server.server_port}"
    threading.Thread(target=server.serve_forever, daemon=True).start()

    try:
        with tempfile.TemporaryDirectory(prefix="shizhen-cli-e2e-") as tmp_str:
            tmp = Path(tmp_str)
            data_dir = tmp / "data"
            out_dir = tmp / "out"
            env = dict(os.environ, SHIZHEN_TEST_HOME=str(data_dir))

            # 1. doctor --json
            doc = run_json(cli, ["doctor", "--json"], env)
            assert doc["ok"] and doc["engineReady"] and doc["jsRuntime"] == "quickjs", doc
            print(f"  ✓ CLI doctor --json (yt-dlp={doc['engineVersion']}, js={doc['jsRuntime']})")

            # 2. parse --json (messy Chinese share copy)
            parsed = run_json(
                cli,
                ["parse", "复制打开抖音 https://v.douyin.com/abc123/ 和 B站 https://b23.tv/xyz999，去重 https://v.douyin.com/abc123/", "--json"],
                env,
            )
            assert parsed["ok"] and parsed["count"] == 2 and parsed["links"][0]["site"] == "抖音", parsed
            print("  ✓ CLI parse --json (share text extraction & deduplication)")

            # 3. sites --search --json
            sites = run_json(cli, ["sites", "--search", "BiliBili", "--json"], env)
            assert sites["ok"] and sites["total"] > 1000 and "BiliBili" in sites["sites"], sites
            print(f"  ✓ CLI sites --search --json ({sites['total']} extractors)")

            # 4. inspect local HLS fixture --json
            ins = run_json(cli, ["inspect", f"{base}/master.m3u8", "--json"], env)
            assert ins["ok"] and ins["kind"] == "video" and len(ins["qualities"]["videos"]) == 2, ins
            assert len(ins["qualities"]["audios"]) == 3, ins
            print("  ✓ CLI inspect --json (HLS grouped videos + pure audio formats)")

            # 5. download MP3 + clip + cover via --json
            dl_mp3 = run_json(
                cli,
                [
                    "download", f"{base}/demo.html",
                    "-o", str(out_dir),
                    "-q", "mp3",
                    "--clip", "00:01-00:04",
                    "--cover",
                    "--json",
                ],
                env,
            )
            assert dl_mp3["ok"] and dl_mp3["filePath"].endswith(".mp3") and Path(dl_mp3["filePath"]).is_file(), dl_mp3
            print(f"  ✓ CLI download -q mp3 --clip --json -> {Path(dl_mp3['filePath']).name}")

            # 6. probe local file --json (pure Rust, zero ffprobe)
            pr = run_json(cli, ["probe", dl_mp3["filePath"], "--json"], env)
            assert pr["ok"] and pr["hasAudio"] and pr["bytes"] > 0, pr
            print(f"  ✓ CLI probe --json (pure Rust, duration={pr['duration']}, audio={pr['audioCodec']})")

            # 7. download direct archive.zip via --ndjson (verify streaming progress + done event + byte identity)
            p_nd = subprocess.run(
                [str(cli), "download", f"{base}/archive.zip", "-o", str(out_dir), "--threads", "4", "--ndjson"],
                cwd=ROOT,
                env=env,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=90,
            )
            assert p_nd.returncode == 0, p_nd.stderr
            events = [json.loads(line) for line in p_nd.stdout.splitlines() if line.strip()]
            assert events[-1]["event"] == "done", events
            saved_zip = Path(events[-1]["result"]["filePath"])
            assert saved_zip.read_bytes() == (fixtures.DATA / "archive.zip").read_bytes(), "NDJSON ZIP bytes mismatch"
            print(f"  ✓ CLI download --ndjson ({len(events)} NDJSON events, exact byte match)")

            # 8. history --json (verifies CLI syncs into Shizhen StateStore!)
            hist = run_json(cli, ["history", "--json"], env)
            assert hist["ok"] and hist["counts"]["all"] == 2, hist
            print(f"  ✓ CLI history --json ({hist['counts']['all']} completed entries synced)")

            # 9. Semantic exit codes
            bad_arg = run_json(cli, ["download", f"{base}/master.m3u8", "-q", "invalid_q", "--json"], env, expect_code=2)
            assert not bad_arg["ok"] and bad_arg["code"] == "invalid_args", bad_arg
            bad_url = run_json(cli, ["inspect", f"{base}/player.html", "--json"], env, expect_code=3)
            assert not bad_url["ok"] and bad_url["code"] == "unsupported_or_auth", bad_url
            print("  ✓ CLI semantic exit codes (2=invalid_args, 3=unsupported_or_auth)")

            # 10. Built-in Stdio MCP Server full live JSON-RPC 2.0 session!
            mcp_proc = subprocess.Popen(
                [str(cli), "mcp"],
                cwd=ROOT,
                env=env,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                encoding="utf-8",
            )
            assert mcp_proc.stdin and mcp_proc.stdout

            def mcp_rpc(msg: dict) -> dict | None:
                mcp_proc.stdin.write(json.dumps(msg, ensure_ascii=False) + "\n")
                mcp_proc.stdin.flush()
                if "id" not in msg:
                    return None
                line = mcp_proc.stdout.readline()
                assert line, f"MCP server closed unexpectedly; stderr={mcp_proc.stderr.read()}"
                return json.loads(line)

            try:
                init_r = mcp_rpc({
                    "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "1.0"}},
                })
                assert init_r["result"]["serverInfo"]["name"] == "shizhen", init_r
                mcp_rpc({"jsonrpc": "2.0", "method": "notifications/initialized"})

                tools_r = mcp_rpc({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
                tool_names = [t["name"] for t in tools_r["result"]["tools"]]
                assert set(tool_names) == {
                    "shizhen_doctor", "shizhen_parse_links", "shizhen_inspect_media",
                    "shizhen_queue_status", "shizhen_control_job",
                    "shizhen_download_media", "shizhen_probe_local_media", "shizhen_list_history",
                }, tool_names

                doc_r = mcp_rpc({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "shizhen_doctor", "arguments": {}}})
                assert not doc_r["result"]["isError"] and doc_r["result"]["structuredContent"]["engineReady"], doc_r

                parse_r = mcp_rpc({
                    "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                    "params": {"name": "shizhen_parse_links", "arguments": {"text": "快手 v.kuaishou.com/Ks123 小宇宙 xiaoyuzhoufm.com/episode/507f1f77bcf86cd799439011"}},
                })
                assert parse_r["result"]["structuredContent"]["count"] == 2, parse_r

                dl_r = mcp_rpc({
                    "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                    "params": {
                        "name": "shizhen_download_media",
                        "arguments": {"target": f"{base}/master.m3u8", "directory": str(out_dir / "mcp"), "quality": "720p"},
                    },
                })
                dl_sc = dl_r["result"]["structuredContent"]
                assert not dl_r["result"]["isError"] and dl_sc["pixels"] == 720 and Path(dl_sc["filePath"]).is_file(), dl_r

                probe_r = mcp_rpc({
                    "jsonrpc": "2.0", "id": 6, "method": "tools/call",
                    "params": {"name": "shizhen_probe_local_media", "arguments": {"path": dl_sc["filePath"]}},
                })
                assert probe_r["result"]["structuredContent"]["pixels"] == 720, probe_r

                hist_r = mcp_rpc({
                    "jsonrpc": "2.0", "id": 7, "method": "tools/call",
                    "params": {"name": "shizhen_list_history", "arguments": {"kind": "Video", "limit": 10}},
                })
                assert hist_r["result"]["structuredContent"]["counts"]["all"] == 3, hist_r
                print(f"  ✓ Built-in Stdio MCP Server verified ({len(tool_names)} tools, live download + probe + history)")
            finally:
                mcp_proc.stdin.close()
                mcp_proc.wait(timeout=10)
    finally:
        server.shutdown()
        # Clean up generated fixtures inside .build/fixtures if desired? Keep tests self-contained.

    print("PASS Agent-native shizhen-cli + Built-in Stdio MCP Server fully verified!")


if __name__ == "__main__":
    main()
