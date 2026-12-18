"""Compare the CLI with a fixed four-lane round-robin experiment on loopback."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import threading
import time
from urllib.request import ProxyHandler, Request, build_opener

MIB = 1024 * 1024
BLOCK = MIB
DATA = hashlib.shake_256(b"OFDown HTTP scheduler fixture").digest(8 * MIB + 139)
DIGEST = hashlib.sha256(DATA).hexdigest()
TAG = '"fixture-v1"'


class Fixture(ThreadingHTTPServer):
    def __init__(self, scenario):
        super().__init__(("127.0.0.1", 0), Handler)
        self.scenario = scenario
        self.lock = threading.Lock()
        self.next_send = 0.0
        self.active = self.peak = self.requests = self.repeats = 0
        self.seen = set()


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_GET(self):
        server = self.server
        interval = self.headers.get("Range")
        start, end = 0, len(DATA)
        if interval:
            low, high = interval.removeprefix("bytes=").split("-")
            start = int(low)
            if high:
                end = int(high) + 1
            if self.headers.get("If-Range") != TAG:
                self.send_error(412)
                return
        bounded = bool(interval and high)
        with server.lock:
            server.requests += 1
            server.repeats += (start, end) in server.seen
            server.seen.add((start, end))
            server.active += 1
            server.peak = max(server.peak, server.active)
        try:
            self.send_response(206 if interval else 200)
            self.send_header("Content-Length", str(end - start))
            self.send_header("ETag", TAG)
            self.send_header("Accept-Ranges", "bytes")
            if interval:
                self.send_header("Content-Range", f"bytes {start}-{end - 1}/{len(DATA)}")
            self.end_headers()
            if server.scenario == "slow-first" and bounded and MIB // 2 <= start < MIB:
                time.sleep(0.55)
            for offset in range(start, end, 65536):
                if server.scenario == "shared-cap":
                    with server.lock:
                        now = time.monotonic()
                        server.next_send = max(now, server.next_send) + 0.018
                        delay = server.next_send - now
                else:
                    delay = 0.018
                time.sleep(delay)
                self.wfile.write(DATA[offset:min(offset + 65536, end)])
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass  # A range-capable reader switches away from the initial GET.
        finally:
            with server.lock:
                server.active -= 1


def round_robin(url, target):
    opener = build_opener(ProxyHandler({}))

    def open_range(start, end):
        request = Request(url, headers={"Range": f"bytes={start}-{end - 1}", "If-Range": TAG})
        response = opener.open(request, timeout=6)
        if (response.status != 206 or response.headers["ETag"] != TAG or
                response.headers["Content-Range"] != f"bytes {start}-{end - 1}/{len(DATA)}"):
            response.close()
            raise ValueError("Range identity mismatch")
        return response

    def read_range(response, length):
        with response:
            block = response.read(length + 1)
            if len(block) != length:
                raise ValueError("Range length mismatch")
            return block

    def fetch(start, end):
        return read_range(open_range(start, end), end - start)

    with target.open("wb") as out, ThreadPoolExecutor(max_workers=4) as pool:
        with opener.open(url, timeout=6) as first:
            if first.headers["ETag"] != TAG or int(first.headers["Content-Length"]) != len(DATA):
                raise ValueError("Missing strong version or length")
            out.write(first.read(MIB // 2))
            start = out.tell()
            # As in the adaptive client, retain the original GET until the first bounded range responds.
            probe = open_range(start, start + BLOCK)
        for window in range(start, len(DATA), 4 * BLOCK):
            jobs = []
            for offset in range(window, min(window + 4 * BLOCK, len(DATA)), BLOCK):
                end = min(offset + BLOCK, len(DATA))
                if offset == start:
                    jobs.append(pool.submit(read_range, probe, end - offset))
                else:
                    jobs.append(pool.submit(fetch, offset, end))
            for job in jobs:
                out.write(job.result())


def trial(cli, scenario, mode):
    with Fixture(scenario) as server, tempfile.TemporaryDirectory(prefix="ofdown-http-") as temp:
        loop = threading.Thread(target=server.serve_forever)
        loop.start()
        try:
            url = f"http://127.0.0.1:{server.server_port}/fixture.bin"
            root = Path(temp)
            start = time.perf_counter()
            if mode == "rr4":
                round_robin(url, root / "fixture.bin")
            else:
                env = {**os.environ, "OFDOWN_HOME": str(root / "data"), "NO_PROXY": "127.0.0.1"}
                options = {"creationflags": subprocess.CREATE_NO_WINDOW} if os.name == "nt" else {}
                run = subprocess.run([str(cli), "--json", "download", url, "--sha256", DIGEST],
                                     cwd=root, env=env, capture_output=True, timeout=20, **options)
                if run.returncode or json.loads(run.stdout)["phase"] != "Done":
                    raise RuntimeError(run.stderr.decode("utf8", errors="replace"))
            elapsed = round(time.perf_counter() - start, 3)
            if hashlib.sha256((root / "fixture.bin").read_bytes()).hexdigest() != DIGEST:
                raise ValueError("Result hash mismatch")
            return elapsed, server.peak, server.requests, server.repeats
        finally:
            server.shutdown()
            loop.join()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    for scenario in ["per-lane", "slow-first", "shared-cap"]:
        scores = {"adaptive": [], "rr4": []}
        for turn in range(args.rounds):
            for mode in (scores if turn % 2 == 0 else reversed(scores)):
                record = trial(args.cli.resolve(), scenario, mode)
                scores[mode].append(record)
                print(scenario, mode, *record, "SHA-256 OK", flush=True)
        for mode, records in scores.items():
            print("median", scenario, mode, *map(median, zip(*records)), flush=True)


if __name__ == "__main__":
    main()
