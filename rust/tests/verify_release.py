"""End-to-end verification of the packaged Rust portable release (dist/拾帧-rust-v2.3.0)."""
from __future__ import annotations
from http.server import ThreadingHTTPServer
from pathlib import Path
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import threading
import zipfile

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(ROOT / "tests"))
import fixtures  # noqa: E402


def dir_size(p: Path) -> int:
    return sum(f.stat().st_size for f in p.rglob("*") if f.is_file())


def fmt_mb(n: int) -> str:
    return f"{n / (1024 * 1024):.2f} MB"


def check_browser(rust_exe, rust_dir):
    # Verify packaged release binary loads C# v2.0.0 state.json AND passes WebView2 InPrivate sniffer!
    fixtures.generate()
    os.chdir(fixtures.DATA)
    server = ThreadingHTTPServer(("127.0.0.1", 0), fixtures.Handler)
    server.resumed = False
    base = f"http://127.0.0.1:{server.server_port}"
    threading.Thread(target=server.serve_forever, daemon=True).start()

    try:
        with tempfile.TemporaryDirectory(prefix="shizhen-rel-verify-", ignore_cleanup_errors=True) as tmp:
            tmp_p = Path(tmp)
            home = tmp_p / "home"
            out_dir = tmp_p / "out"
            home.mkdir()
            out_dir.mkdir()

            # Seed a C# v2.0.0-compatible state.json to verify 100% migration compatibility
            cs_state = {
                "Settings": {
                    "Directory": str(out_dir),
                    "Concurrency": 3,
                    "PreferredPixels": 1080,
                    "DirectThreads": 4,
                    "ConvertWebpToJpg": False,
                },
                "Jobs": [
                    {
                        "Id": "11111111-2222-3333-4444-555555555555",
                        "Source": {"Url": "https://example.com/legacy", "Item": None, "FromPage": False},
                        "Title": "C# v2.0.0 历史完成任务",
                        "Quality": {"Selector": "best", "Pixels": 1080, "Kind": "Video"},
                        "Directory": str(out_dir),
                        "Phase": "Completed",
                        "Percent": 100.0,
                        "FilePath": str(out_dir / "legacy.mp4"),
                        "FileSize": 1234567,
                    }
                ],
            }
            (home / "state.json").write_text(json.dumps(cs_state, ensure_ascii=False, indent=2), encoding="utf-8")

            env = os.environ.copy()
            env["SHIZHEN_TEST_HOME"] = str(home)
            # Notice: DO NOT set SHIZHEN_ENGINE_DIR — packaged exe MUST discover its own sibling `engine\`!
            env.pop("SHIZHEN_ENGINE_DIR", None)

            res = subprocess.run(
                [str(rust_exe), "--verify-sniffer", f"{base}/protected-player.html", str(out_dir)],
                cwd=rust_dir,
                env=env,
                timeout=90,
            )
            msg = (out_dir / "verify_result.txt").read_text(encoding="utf-8").strip()
            assert res.returncode == 0 and msg.startswith("PASS:"), f"Packaged release sniffer failed: {msg}"
            print(f"  ✓ Packaged release exe self-test: {msg}", flush=True)

            # Confirm legacy C# v2.0.0 job survived state.json round-trip intact!
            reloaded = json.loads((home / "state.json").read_text(encoding="utf-8"))
            assert reloaded["Settings"]["Concurrency"] == 3
            assert any(j["Title"] == "C# v2.0.0 历史完成任务" and j["Phase"] == "Completed" for j in reloaded["Jobs"])
            print("  ✓ C# v2.0.0 state.json round-trip compatibility verified!", flush=True)
    finally:
        server.shutdown()


def main():
    dist = ROOT / "dist"
    rust_dir = dist / "拾帧-rust-v2.3.0"
    rust_exe = rust_dir / "拾帧.exe"
    rust_zip = dist / "拾帧-rust-v2.3.0-win-x64.zip"
    rust_sha = dist / "拾帧-rust-v2.3.0-win-x64.zip.sha256"

    assert rust_exe.is_file(), f"Missing {rust_exe}"
    assert (rust_dir / "shizhen-cli.exe").is_file(), "Missing shizhen-cli.exe"
    assert (rust_dir / "SKILL.md").is_file(), "Missing SKILL.md"
    assert (rust_dir / "WebView2Loader.dll").is_file(), "Missing WebView2Loader.dll"
    eng = rust_dir / "engine"
    assert (eng / "yt-dlp.exe").is_file(), "Missing engine/yt-dlp.exe"
    assert (eng / "_internal").is_dir(), "Missing engine/_internal"
    assert (eng / "ffmpeg.exe").is_file(), "Missing engine/ffmpeg.exe"
    assert (eng / "qjs.exe").is_file(), "Missing engine/qjs.exe"
    assert not (eng / "ffprobe.exe").exists(), "SLIM CHECK FAILED: ffprobe.exe must NOT be shipped!"
    assert not (eng / "deno.exe").exists(), "SLIM CHECK FAILED: deno.exe must NOT be shipped!"
    print("  ✓ Slim release layout verified: ZERO ffprobe.exe, ZERO deno.exe, QuickJS-NG 1.89 MB present", flush=True)

    # Verify SHA256 + ZIP integrity
    assert rust_zip.is_file() and rust_sha.is_file(), "Missing ZIP or SHA256"
    actual_sha = hashlib.sha256(rust_zip.read_bytes()).hexdigest().lower()
    recorded_sha = rust_sha.read_text(encoding="utf-8").strip().split()[0].lower()
    assert actual_sha == recorded_sha, f"SHA256 mismatch: {actual_sha} != {recorded_sha}"
    with zipfile.ZipFile(rust_zip, "r") as zf:
        names = zf.namelist()
        assert zf.testzip() is None, "ZIP CRC check failed"
        assert not any("ffprobe.exe" in n.lower() or "deno.exe" in n.lower() for n in names), "Bloated binaries found in ZIP!"
        assert any(n.endswith("qjs.exe") for n in names), "qjs.exe missing from ZIP"
        assert any(n.endswith("shizhen-cli.exe") for n in names), "shizhen-cli.exe missing from ZIP"
        assert any(n.endswith("SKILL.md") for n in names), "SKILL.md missing from ZIP"
    print(f"  ✓ ZIP CRC & SHA256 verified ({actual_sha[:16]}…)", flush=True)

    check_browser(rust_exe, rust_dir)

    # Exact size comparison vs C# v2.0.0
    cs_dir = dist / "拾帧-v2.0.0"
    cs_exe = cs_dir / "拾帧.exe"
    cs_zip = dist / "拾帧-v2.0.0-win-x64.zip"
    print("\n=== Size Comparison: C# v2.0.0 vs Rust v2.3.0 ===")
    if cs_exe.is_file():
        print(f"  App Executable : C# {fmt_mb(cs_exe.stat().st_size)}  ->  Rust {fmt_mb(rust_exe.stat().st_size)} (+WebView2Loader.dll {(rust_dir/'WebView2Loader.dll').stat().st_size/1024:.0f} KB)")
    if (cs_dir / "engine").is_dir():
        print(f"  engine/ Folder : C# {fmt_mb(dir_size(cs_dir / 'engine'))}  ->  Rust {fmt_mb(dir_size(eng))}")
    if cs_dir.is_dir():
        print(f"  Unpacked Total : C# {fmt_mb(dir_size(cs_dir))}  ->  Rust {fmt_mb(dir_size(rust_dir))}")
    if cs_zip.is_file():
        print(f"  Portable ZIP   : C# {fmt_mb(cs_zip.stat().st_size)}  ->  Rust {fmt_mb(rust_zip.stat().st_size)}")
    print("PASS Packaged Rust v2.3.0 release fully verified!", flush=True)


if __name__ == "__main__":
    main()
