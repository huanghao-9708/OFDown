"""Verify how a shipped CLI applies the daily and manual download rates.

    python -B tests/test_download_rate.py dist/OFDown-1.3.0-Windows-x64

All traffic and profiles are temporary and local. Uses the standard library.
"""
import argparse
from contextlib import closing
from datetime import datetime
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import time


BODY = (bytes(range(256)) * 1536) + b"OFDown rate fixture"
DIGEST = hashlib.sha256(BODY).hexdigest()


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", str(len(BODY)))
        self.end_headers()
        self.wfile.write(BODY)


def exercise(executable):
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as http:
        thread = threading.Thread(target=http.serve_forever, daemon=True)
        thread.start()
        url = f"http://127.0.0.1:{http.server_port}/fixture.bin"
        try:
            for mode, cap in [("Normal", 0), ("Alternate", 64), ("Schedule", 128)]:
                with tempfile.TemporaryDirectory(prefix="ofdown-rates-") as directory:
                    folder = Path(directory)
                    home = folder / "data"
                    env = {**os.environ, "OFDOWN_HOME": str(home)}
                    flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0

                    def run(*args):
                        p = subprocess.run([executable, "--json", *args], cwd=folder,
                                           env=env, capture_output=True, timeout=25,
                                           creationflags=flags)
                        if p.returncode:
                            raise RuntimeError(p.stderr.decode("utf-8", errors="replace"))
                        return json.loads(p.stdout)

                    assert run("list") == []
                    now = datetime.now()
                    minute = now.hour * 60 + now.minute
                    data = {"global_kib": 0, "rate_plan": {
                        "mode": mode, "alternate_kib": cap,
                        "from_minute": (minute - 10) % 1440,
                        "until_minute": (minute + 10) % 1440,
                    }}
                    with closing(sqlite3.connect(home / "tasks.sqlite3")) as db:
                        db.execute("INSERT OR REPLACE INTO settings VALUES (1, ?), (2, 'direct')",
                                   (json.dumps(data),))
                        db.commit()
                    start = time.monotonic()
                    done = run("download", url, "--single", "--sha256", DIGEST)
                    seconds = time.monotonic() - start
                    assert done["phase"] == "Done" and done["sha256"] == DIGEST
                    assert (folder / done["name"]).read_bytes() == BODY
                    if cap:
                        assert seconds >= len(BODY) / (1024 * cap) - .3, (mode, cap, seconds)
                    print(f"{mode:9} {cap:4} KiB/s  {seconds:5.2f}s  SHA-256 OK", flush=True)
        finally:
            http.shutdown()
            thread.join()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    args = parser.parse_args()
    name = "ofdown-cli.exe" if os.name == "nt" else "ofdown-cli"
    exercise((args.folder / name).resolve(strict=True))
