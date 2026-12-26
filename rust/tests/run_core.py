"""Run Rust core E2E suite against the shared local fixtures HTTP server."""
from __future__ import annotations
from http.server import ThreadingHTTPServer
from pathlib import Path
import os
import subprocess
import sys
import threading

ROOT = Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(ROOT / "tests"))
import fixtures  # noqa: E402


def main():
    fixtures.generate()
    os.chdir(fixtures.DATA)
    server = ThreadingHTTPServer(("127.0.0.1", 0), fixtures.Handler)
    server.resumed = False
    url = f"http://127.0.0.1:{server.server_port}"
    print(f"Fixture server: {url}", flush=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()

    target_dir = Path(os.environ.get("CARGO_TARGET_DIR") or (Path(os.environ["LOCALAPPDATA"]) / "shizhen-public-target"))
    cli = target_dir / "debug" / "shizhen-selftest.exe"
    if not cli.exists():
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
    try:
        subprocess.run([str(cli), str(ROOT), url], cwd=ROOT, check=True)
    finally:
        server.shutdown()


if __name__ == "__main__":
    main()
