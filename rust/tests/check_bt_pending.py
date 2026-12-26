"""Regression for the 33rd metadata peer. Run after Stage-Local.ps1."""
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
import bt_fixture


def main():
    cli = ROOT / "dist" / "拾帧-rust-v2.1.0" / "shizhen-cli.exe"
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory())
        swarm = stack.enter_context(bt_fixture.LocalSwarm())
        listeners = []
        for _ in range(32):
            sock = stack.enter_context(socket.socket())
            sock.bind(("127.0.0.1", 0))
            sock.listen()
            sock.settimeout(6)
            listeners.append(sock)
        # Only the final address serves metadata. The earlier connections stay
        # open until all 32 handshakes have begun, then release the slots.
        ports = [sock.getsockname()[1] for sock in listeners] + [swarm.peer.server_address[1]]
        peers = b"".join(socket.inet_aton("127.0.0.1") + p.to_bytes(2, "big") for p in ports)

        class Tracker(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                body = bt_fixture.bencode({"interval": 60, "peers": peers})
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        tracker = stack.enter_context(ThreadingHTTPServer(("127.0.0.1", 0), Tracker))
        threading.Thread(target=tracker.serve_forever, daemon=True).start()
        stack.callback(tracker.shutdown)
        link = swarm.assets[0].magnet(tracker.server_port)
        with subprocess.Popen([cli, "inspect", link, "--json"], stdout=subprocess.PIPE,
                              env=dict(os.environ, SHIZHEN_TEST_HOME=home)) as proc:
            try:
                try:
                    proc.wait(timeout=0.15)
                except subprocess.TimeoutExpired:
                    pass
                assert proc.poll() is None, "CLI exited before the handshake"
                with ExitStack() as blocked:
                    for sock in listeners:
                        conn = blocked.enter_context(sock.accept()[0])
                        conn.settimeout(4)
                        assert conn.recv(1) == bytes([19])
                    assert proc.poll() is None
                data, _ = proc.communicate(timeout=10)
                assert proc.returncode == 0 and json.loads(data)["magnet"]["files"]
            finally:
                if proc.poll() is None:
                    proc.kill()
        print("PASS 32 blocked BT handshakes drained and peer 33 supplied metadata")


if __name__ == "__main__":
    main()
