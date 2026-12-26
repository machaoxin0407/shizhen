"""Run Rust BT E2E suite against tests/bt_fixture.py LocalSwarm + BEP 19 HTTP WebSeed."""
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

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(ROOT / "tests"))
import bt_fixture  # noqa: E402
import fixtures  # noqa: E402


def make_webseed_torrent(data: bytes, name: str, tracker: str, url_list: list[str]) -> bytes:
    chunk = 64 * 1024
    pieces = b"".join(hashlib.sha1(data[i:i + chunk]).digest() for i in range(0, len(data), chunk))
    info = {
        "piece length": chunk,
        "name": name,
        "length": len(data),
        "pieces": pieces,
    }
    outer = {
        "announce": tracker,
        "info": info,
        "url-list": url_list,
    }
    return bt_fixture.bencode(outer)


def main():
    target_dir = Path(os.environ.get("CARGO_TARGET_DIR") or (Path(os.environ["LOCALAPPDATA"]) / "shizhen-public-target"))
    cli = target_dir / "debug" / "shizhen-selftest.exe"
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    env["PATH"] = f"{Path.home() / '.cargo' / 'bin'};{ROOT / '.build' / 'mingw' / 'mingw64' / 'bin'};{env.get('PATH', '')}"

    cargo = str(Path.home() / ".cargo" / "bin" / "cargo.exe")
    subprocess.run(
        [cargo, "build", "--manifest-path", str(ROOT / "rust" / "Cargo.toml"), "-p", "shizhen-cli", "--bin", "shizhen-selftest"],
        cwd=ROOT,
        env=env,
        check=True,
    )

    fixtures.generate()
    os.chdir(fixtures.DATA)
    web_server = ThreadingHTTPServer(("127.0.0.1", 0), fixtures.Handler)
    web_server.resumed = False
    threading.Thread(target=web_server.serve_forever, daemon=True).start()
    small_bytes = (fixtures.DATA / "small.mp4").read_bytes()

    with tempfile.TemporaryDirectory(prefix="shizhen-ws-") as tmp:
        ws_path = Path(tmp) / "webseed.torrent"
        ssrf_path = Path(tmp) / "ssrf_webseed.torrent"
        ws_url = f"http://127.0.0.1:{web_server.server_port}/small.mp4"
        # Dummy local tracker with NO peers -> proves download completes 100% via BEP 19 WebSeed!
        ws_path.write_bytes(make_webseed_torrent(small_bytes, "small.mp4", "http://127.0.0.1:19999/announce", [ws_url]))
        ssrf_path.write_bytes(
            make_webseed_torrent(
                small_bytes,
                "small.mp4",
                "https://tracker.example.org/announce",
                ["http://127.0.0.1:8080/secret.mp4", "http://169.254.169.254/latest/meta-data"],
            )
        )

        try:
            with bt_fixture.LocalSwarm(delay=0.010, extended=True) as swarm:
                run_env = dict(
                    env,
                    SHIZHEN_BT_CASES=json.dumps(swarm.links),
                    SHIZHEN_WEBSEED_TORRENT=str(ws_path),
                    SHIZHEN_WEBSEED_SSRF_TORRENT=str(ssrf_path),
                )
                subprocess.run(
                    [str(cli), str(ROOT), "--bt"],
                    cwd=ROOT,
                    env=run_env,
                    check=True,
                    timeout=120,
                )
                print(
                    "Local HTTP and UDP tracker requests:",
                    swarm.tracker.announce_count,
                    swarm.udp.announce_count,
                    "data requests:",
                    [len(a.requests) for a in swarm.assets],
                    flush=True,
                )
                assert swarm.tracker.announce_count > 0, "Expected HTTP tracker announce"
                assert swarm.udp.announce_count > 0, "Expected UDP tracker announce"
                assert all(a.requests for a in swarm.assets), f"Expected all 6 BT bundles to transfer: {[len(a.requests) for a in swarm.assets]}"
                assert swarm.assets[4].metadata_blocks == {0, 1}, f"Expected multi-block metadata: {swarm.assets[4].metadata_blocks}"
                assert swarm.assets[5].layer_requests > 0, "Expected BT v2 BEP 52 layer hash request"
                assert swarm.assets[0].requests.count((0, 0)) == 1, f"First verified piece must be reused on resume, got {swarm.assets[0].requests.count((0, 0))}"
                print("PASS Rust BT v1 + BT v2 + Hybrid + UDP + HTTP + Resume + BEP 19 WebSeed + SSRF Guard!", flush=True)
        finally:
            web_server.shutdown()


if __name__ == "__main__":
    main()
