"""Verify a public portable ZIP in a fresh profile and exercise the installed binaries."""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
import fixtures
import verify_release


def sha(data):
    return hashlib.sha256(data).hexdigest()


def main():
    if not __debug__:
        raise SystemExit("Run without Python optimization")
    ap = argparse.ArgumentParser()
    ap.add_argument("zip", type=Path)
    ap.add_argument("--cache", type=Path, required=True)
    args = ap.parse_args()
    bundle = args.zip.resolve()
    cache = args.cache.resolve()
    assert sha(bundle.read_bytes()) == Path(str(bundle) + ".sha256").read_text().split()[0]
    manifest = json.loads((bundle.parent / "update.json").read_text("utf8"))
    version = tomllib.loads((ROOT / "rust/Cargo.toml").read_text("utf8"))["workspace"]["package"]["version"]
    assert manifest["tag_name"] == "v" + version and manifest["body"].strip()
    assert not manifest["draft"] and not manifest["prerelease"]
    assert json.loads((ROOT / "rust/apps/shizhen-desktop/tauri.conf.json").read_text("utf8"))["version"] == version
    assert manifest["assets"] == [{"name": f"shizhen-v{version}-windows-x64.zip",
                                   "size": bundle.stat().st_size, "digest": "sha256:" + sha(bundle.read_bytes())}]
    with tempfile.TemporaryDirectory(prefix="shizhen-portable-", ignore_cleanup_errors=True) as t:
        lab = Path(t)
        with zipfile.ZipFile(bundle) as z:
            assert z.testzip() is None
            assert all(x.startswith(bundle.stem + "/") and ".." not in x.split("/") for x in z.namelist())
            z.extractall(lab)
        app = lab / bundle.stem
        assert not (app / "engine").exists()
        assert {p.name for p in app.rglob("*.exe")} == {"拾帧.exe", "shizhen-cli.exe"}
        for line in (app / "SHA256SUMS.txt").read_text("utf8").splitlines():
            digest, name = line.split("  ", 1)
            assert sha((app / name).read_bytes()) == digest, name
        records = json.loads((app / "licenses/components.json").read_text("utf8"))
        lock = tomllib.loads((ROOT / "rust/Cargo.lock").read_text("utf8"))
        pinned = {(x["name"], x["version"]): x["checksum"] for x in lock["package"] if "checksum" in x}
        texts = (app / "licenses/Rust-dependencies.txt").read_text("utf8")
        for item in records:
            assert item["sha256"] == pinned[item["name"], item["version"]]
            assert item["notices"] and all(k in texts for k in item["notices"])
            if "MPL-2.0" in item["license"]:
                assert sha((app / item["included_source"]).read_bytes()) == item["sha256"]
        print("PASS ZIP integrity, notices and covered sources", len(records), flush=True)
        os.environ.pop("SHIZHEN_ENGINE_DIR", None)
        os.environ["SHIZHEN_TEST_HOME"] = str(lab / "profile")
        os.environ["WEBVIEW2_USER_DATA_FOLDER"] = str(lab / "browser")
        assets = json.loads((app / "engines.json").read_text())
        stored = app / "engine-cache"
        stored.mkdir()
        cli = app / "shizhen-cli.exe"

        def setup():
            return subprocess.run([cli, "setup-engines"], cwd=app, capture_output=True, timeout=100)

        bad = stored / assets[0]["name"]
        with bad.open("wb") as f:
            f.truncate(assets[0]["size"])
        failure = setup()
        assert failure.returncode == 4 and b"SHA-256" in failure.stderr
        assert not (app / "engine").exists() and not list(app.glob(".setup-*"))
        for a in assets:
            shutil.copyfile(cache / a["name"], stored / a["name"])
        assert setup().returncode == 0
        assert setup().returncode == 4
        assert (app / "engine/ffmpeg-LICENSE.txt").is_file()
        assert (app / "engine/_internal/THIRD_PARTY_LICENSES.txt").is_file()
        assert json.loads(subprocess.check_output([cli, "doctor", "--json"], cwd=app))["ok"]
        print("PASS damaged cache rejected, offline installation, overwrite protection, doctor", flush=True)
        fixtures.FF = app / "engine/ffmpeg.exe"
        # FFmpeg writes 8-byte sizes for padding and TrackEntry in these files.
        for ext in ("mkv", "webm"):
            sample = lab / ("4k." + ext)
            subprocess.run([fixtures.FF, "-nostdin", "-v", "error",
                            "-f", "lavfi", "-i", "color=size=3840x2160:rate=60:duration=0.1",
                            "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo", "-t", "0.1",
                            "-c:v", "libvpx-vp9", "-speed", "8", "-deadline", "realtime",
                            "-threads", "4", "-c:a", "libopus", sample], check=True, timeout=30)
            info = json.loads(subprocess.check_output([cli, "probe", sample, "--json"], timeout=15))
            assert info["hasVideo"] and info["hasAudio"] and info["audioCodec"] == "opus"
            assert (info["width"], info["height"], info["pixels"]) == (3840, 2160, 2160)
        print("PASS 4K60 VP9 + Opus in MKV and WebM", flush=True)
        fixtures.DATA = lab / "fixtures"
        fixtures.DATA.mkdir()
        try:
            verify_release.check_browser(app / "拾帧.exe", app)
        finally:
            os.chdir(ROOT)


if __name__ == "__main__":
    main()
