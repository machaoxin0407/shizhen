"""Run real Tauri 2 + Windows WebView2 InPrivate sniffer E2E verification against fixtures.py."""
from __future__ import annotations
from http.server import ThreadingHTTPServer
from pathlib import Path
import glob
import os
import shutil
import subprocess
import sys
import tempfile
import threading

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(ROOT / "tests"))
import fixtures  # noqa: E402


def find_webview2_loader(target_dir: Path, profile: str) -> Path:
    direct = target_dir / profile / "WebView2Loader.dll"
    if direct.is_file():
        return direct
    for pattern in (
        str(target_dir / profile / "build" / "webview2-com-sys" / "*" / "out" / "x64" / "WebView2Loader.dll"),
        str(target_dir / profile / "build" / "webview2-com-sys-*" / "out" / "x64" / "WebView2Loader.dll"),
    ):
        matches = glob.glob(pattern)
        if matches:
            return Path(matches[0])
    raise FileNotFoundError(f"WebView2Loader.dll not found under {target_dir / profile}")


def main():
    fixtures.generate()
    os.chdir(fixtures.DATA)
    server = ThreadingHTTPServer(("127.0.0.1", 0), fixtures.Handler)
    server.resumed = False
    base = f"http://127.0.0.1:{server.server_port}"
    threading.Thread(target=server.serve_forever, daemon=True).start()

    target_dir = Path(os.environ.get("CARGO_TARGET_DIR") or (Path(os.environ["LOCALAPPDATA"]) / "shizhen-public-target"))
    profile = "release" if "--release" in sys.argv else "debug"
    exe = target_dir / profile / "shizhen.exe"
    loader = find_webview2_loader(target_dir, profile)
    dest_loader = exe.parent / "WebView2Loader.dll"
    if loader.resolve() != dest_loader.resolve():
        shutil.copy2(loader, dest_loader)

    # Build a true slim engine directory (yt-dlp + _internal + ffmpeg + qjs.exe, ZERO ffprobe / ZERO deno)
    with tempfile.TemporaryDirectory(prefix="shizhen-sniffer-", ignore_cleanup_errors=True) as tmp:
        tmp_path = Path(tmp)
        slim = tmp_path / "slim-engine"
        slim.mkdir()
        orig = ROOT / "engine"
        for name in ("yt-dlp.exe", "ffmpeg.exe"):
            shutil.copy2(orig / name, slim / name)
        shutil.copy2(ROOT / "engine" / "qjs.exe", slim / "qjs.exe")
        subprocess.run(["cmd", "/C", "mklink", "/J", str(slim / "_internal"), str(orig / "_internal")], check=True, stdout=subprocess.DEVNULL)

        assert not (slim / "ffprobe.exe").exists()
        assert not (slim / "deno.exe").exists()

        cases = [
            ("player.html", "动态 MediaSource 播放器 (fMP4 HLS + 过滤广告预览)"),
            ("protected-player.html", "HttpOnly 会话 Cookie + AES-128 加密 HLS 隐私隔离"),
        ]
        try:
            for slug, desc in cases:
                out_dir = tmp_path / f"out-{slug}"
                home_dir = tmp_path / f"home-{slug}"
                out_dir.mkdir()
                home_dir.mkdir()
                env = os.environ.copy()
                env["SHIZHEN_TEST_HOME"] = str(home_dir)
                env["SHIZHEN_ENGINE_DIR"] = str(slim)
                url = f"{base}/{slug}"
                print(f"Testing WebView2 InPrivate sniffer: {desc} ({url})", flush=True)
                res = subprocess.run(
                    [str(exe), "--verify-sniffer", url, str(out_dir)],
                    cwd=ROOT,
                    env=env,
                    timeout=90,
                )
                result_file = out_dir / "verify_result.txt"
                msg = result_file.read_text(encoding="utf-8").strip() if result_file.exists() else "(no output)"
                print(f"  -> exit={res.returncode} | {msg}", flush=True)
                assert res.returncode == 0 and msg.startswith("PASS:"), f"Failed {slug}: {msg}"
        finally:
            server.shutdown()
    print("PASS Real Tauri 2 + Windows WebView2 InPrivate Sniffer (player.html + protected-player.html + zero leak)!", flush=True)


if __name__ == "__main__":
    main()
