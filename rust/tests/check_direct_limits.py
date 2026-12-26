"""Exercise both sides of the parallel Range fallback threshold on the packaged CLI."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import json
import os
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
CLI = ROOT / "dist" / "拾帧-rust-v2.1.0" / "shizhen-cli.exe"
MIB = 1024 * 1024
DATA = bytes(range(256)) * (6 * MIB // 256)


def exercise(status, high):
    sent = threading.Event()
    done = threading.Event()
    single = threading.Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_HEAD(self):
            self.send_response(200)
            self.send_header("Content-Type", "application/zip")
            self.send_header("Content-Length", str(len(DATA)))
            self.send_header("Accept-Ranges", "bytes")
            self.end_headers()

        def do_GET(self):
            byte_range = self.headers.get("Range")
            if not byte_range:
                single.set()
                self.do_HEAD()
                self.wfile.write(DATA)
            elif high and byte_range.startswith("bytes=0-"):
                self.send_response(206)
                self.send_header("Content-Range", f"bytes 0-{3*MIB-1}/{len(DATA)}")
                self.send_header("Content-Length", str(3 * MIB))
                self.end_headers()
                self.wfile.write(DATA[:2*MIB])
                time.sleep(0.3)
                self.wfile.write(DATA[2*MIB:2*MIB+65536])
                sent.set()
                done.wait(5)
            else:
                if high:
                    sent.wait(5)
                    time.sleep(0.2)
                self.send_error(status)

    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}/test.zip"
        try:
            run = subprocess.run([CLI, "download", url, "--dir", tmp, "--threads", "2",
                                  "--no-history", "--json"], capture_output=True, timeout=15,
                                 env=dict(os.environ, SHIZHEN_TEST_HOME=tmp))
        finally:
            done.set()
            server.shutdown()
        if high:
            assert sent.is_set() and run.returncode != 0 and not single.is_set()
            marker, = Path(tmp).glob(".shizhen-*/clip.direct.bin.state.json")
            chunks = json.loads(marker.read_text(encoding="utf-8"))["chunks"]
            assert sum(c["written"] for c in chunks) >= 2 * MIB
            assert (marker.parent / "clip.direct.bin").read_bytes()[:2*MIB] == DATA[:2*MIB]
            print("PASS", status, "retained ranges and partial payload")
        else:
            assert single.is_set() and run.returncode == 0
            assert Path(json.loads(run.stdout)["filePath"]).read_bytes() == DATA
            print("PASS", status, "early single-stream fallback")


if __name__ == "__main__":
    for code in (429, 503):
        exercise(code, False)
        exercise(code, True)
