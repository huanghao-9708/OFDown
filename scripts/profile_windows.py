"""Isolated Windows release checks for tray recovery, warm startup and memory.

Examples (run from the repository root on an interactive Windows desktop)
    python -B scripts/profile_windows.py target/bundle --phase restore
    python -B scripts/profile_windows.py target/bundle --phase startup --rounds 20
    python -B scripts/profile_windows.py target/bundle --phase tray --rounds 3 --log target/tray.jsonl
    python -B scripts/profile_windows.py target/bundle --phase main --rounds 3 --log target/main.jsonl

All scenarios create their own OFDOWN_HOME and never touch the normal task list.
Samples use decimal MB in the order [working set, private commit].
"""
import argparse
from contextlib import contextmanager
import ctypes as c
from ctypes import wintypes as w
import hashlib
from http.server import BaseHTTPRequestHandler
import json
import math
import os
from pathlib import Path
import sqlite3
from statistics import median
import subprocess
import tempfile
import threading
import time
import uuid

from benchmark import LoopbackServer, cpu_seconds, find_window, kernel, until, usage, user

kernel.WaitNamedPipeW.argtypes = [w.LPCWSTR, w.DWORD]
kernel.WaitNamedPipeW.restype = w.BOOL
user.IsWindowVisible.argtypes = [w.HWND]
SAMPLE = "http://demo.ofdown.invalid/OFDown-Sample.bin"
DIGEST = "341aacac661ccb210720bedaa9ead5d668fe5ea41a73532fc147c71e34040df1"


def p95(values):
    return sorted(values)[math.ceil(.95 * len(values)) - 1]


class Profile:
    def __init__(self, bins, folder, count):
        self.bins = bins
        self.folder = folder
        home = folder / "data"
        self.pipe = r"\\.\pipe\ofdown-handoff-" + hashlib.sha256(str(home).encode()).hexdigest()
        start = subprocess.STARTUPINFO()
        start.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        start.wShowWindow = subprocess.SW_HIDE
        self.options = dict(cwd=folder, env={**os.environ, "OFDOWN_HOME": str(home)},
                            creationflags=subprocess.CREATE_NO_WINDOW, startupinfo=start)
        self.cli("list")
        db = sqlite3.connect(home / "tasks.sqlite3")
        with db:
            for n in range(count):
                name = f"file-{n:06}.bin"
                job = dict(id=uuid.uuid4().hex, name=name, folder=str(folder),
                           host="fixtures.invalid", phase="Done", bytes=0, total=0, expected="",
                           digest=hashlib.sha256(b"").hexdigest(), message="",
                           completed_at=int(time.time()), source=[], resource="", tag=None,
                           ranges=False, file_id=None, eof=True)
                db.execute("INSERT INTO tasks(id,data,name_key,kind) VALUES(?,?,?,?)",
                           (job["id"], json.dumps(job), name, "其他"))
            db.execute("INSERT OR REPLACE INTO settings VALUES (1,?), (2,'direct')",
                       (json.dumps(dict(notify=False, reveal=False, concurrent=10)),))
        db.close()

    def cli(self, *args):
        p = subprocess.run([self.bins / "ofdown-cli.exe", "--json", *args],
                           timeout=30, capture_output=True, **self.options)
        if p.returncode:
            raise RuntimeError((p.stderr + p.stdout).decode("utf8", errors="replace"))
        return json.loads(p.stdout)

    def window(self):
        if self.proc.poll() is not None:
            raise RuntimeError(f"Unexpected desktop exit {self.proc.returncode}")
        return find_window(self.proc.pid)

    def require_hidden(self):
        hwnd = self.window()
        if hwnd and user.IsWindowVisible(hwnd):
            raise AssertionError("Desktop was visible in tray mode")

    def ready(self):
        hwnd = until(self.window)
        if not user.SendMessageTimeoutW(hwnd, 0, 0, 0, 2, 5000, c.byref(c.c_size_t())):
            raise TimeoutError("Unresponsive window")
        return hwnd

    def activate(self):
        subprocess.run([self.bins / "ofdown.exe"], **self.options, timeout=10, check=True)
        hwnd = self.ready()
        until(lambda: user.IsWindowVisible(hwnd))

    @contextmanager
    def run(self, tray):
        start = time.perf_counter()
        self.proc = subprocess.Popen([self.bins / "ofdown.exe"] + (["--tray"] if tray else []),
                                     **self.options)
        self.handle = kernel.OpenProcess(0x0410, False, self.proc.pid)
        try:
            if not self.handle:
                raise c.WinError()
            if tray:
                until(lambda: kernel.WaitNamedPipeW(self.pipe, 100))
                self.require_hidden()
            else:
                self.ready()
            self.start_ms = round((time.perf_counter() - start) * 1000, 1)
            yield
            if tray:
                self.require_hidden()
                self.activate()
            if not user.PostMessageW(self.ready(), 0x0010, 0, 0):
                raise c.WinError()
            if self.proc.wait(timeout=10):
                raise RuntimeError("Exit failed")
        finally:
            if self.handle:
                kernel.CloseHandle(self.handle)
            if self.proc.poll() is None:
                self.proc.terminate()
                self.proc.wait(timeout=5)


def restore(profile):
    with profile.run(True):
        task = profile.cli("download", SAMPLE, "--single", "--detach", "--sha256", DIGEST)
        key = task["id"]
        until(lambda: profile.cli("status", key)["bytes"] >= 300_000)
        profile.cli("pause", key)
        until(lambda: profile.cli("status", key)["phase"] == "Paused")
        offset = profile.cli("status", key)["bytes"]
        if not 0 < offset < 16 * 1024**2:
            raise AssertionError(offset)
    with profile.run(True):
        before = profile.cli("status", key)
        if before["phase"] != "Paused" or before["bytes"] != offset:
            raise AssertionError(before)
        done = profile.cli("resume", key)
        actual = hashlib.sha256((profile.folder / "OFDown-Sample.bin").read_bytes()).hexdigest()
        if done["phase"] != "Done" or done["sha256"] != DIGEST or actual != DIGEST:
            raise AssertionError(done)
    return dict(restored_bytes=offset, final_bytes=done["bytes"], sha256=actual)


@contextmanager
def streaming(profile, seconds):
    # Use real loopback sockets, known content and an absolute clock. Only a
    # single 64 KiB block is held in the server process at any given time.
    blocks = (seconds + 3) * 8
    block = os.urandom(65536)
    digest = hashlib.sha256()
    for _ in range(blocks):
        digest.update(block)
    started = threading.Event()

    class File(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Length", str(len(block) * blocks))
            self.end_headers()
            t0 = time.perf_counter()
            started.set()
            for i in range(blocks):
                time.sleep(max(0, t0 + i / 8 - time.perf_counter()))
                self.wfile.write(block)

    with LoopbackServer(("127.0.0.1", 0), File) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            url = f"http://127.0.0.1:{server.server_port}/stream.bin"
            job = profile.cli("download", url, "--single", "--detach", "--sha256", digest.hexdigest())
            if not started.wait(8):
                raise TimeoutError(job)
            yield
            until(lambda: profile.cli("status", job["id"])["phase"] == "Done")
            actual = hashlib.sha256()
            with (profile.folder / "stream.bin").open("rb") as file:
                for data in iter(lambda: file.read(1024**2), b""):
                    actual.update(data)
            if actual.digest() != digest.digest():
                raise AssertionError("Downloaded file differs")
        finally:
            server.shutdown()
            thread.join(timeout=5)


def record(profile, args, n, log):
    time.sleep(args.warm)
    baseline = cpu_seconds(profile.handle)
    start = time.perf_counter()
    samples = []
    for i in range(1, args.seconds + 1):
        time.sleep(max(0, start + i - time.perf_counter()))
        if args.phase == "tray":
            profile.require_hidden()
        memory = usage(profile.handle)
        samples.append(memory)
        if log:
            row = dict(phase=args.phase, run=n, elapsed_s=round(time.perf_counter()-start, 4),
                       cpu_s=cpu_seconds(profile.handle)-baseline, MB=memory)
            print(json.dumps(row), file=log, flush=True)
    elapsed = time.perf_counter() - start
    cpu = (cpu_seconds(profile.handle)-baseline) * 100 / elapsed
    return dict(round=n, ready_ms=profile.start_ms, seconds=round(elapsed, 2),
                cpu_pct_one_core=round(cpu, 4), cpu_pct_machine=round(cpu / os.cpu_count(), 5),
                median_MB=[median(c) for c in zip(*samples)],
                p95_MB=[p95(c) for c in zip(*samples)],
                peak_MB=[max(c) for c in zip(*samples)])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("bin", type=Path)
    parser.add_argument("--phase", choices=["restore", "startup", "tray", "main", "single"],
                        default="restore")
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--warm", type=int, default=60)
    parser.add_argument("--seconds", type=int, default=300)
    parser.add_argument("--history", type=int, default=1000)
    parser.add_argument("--log", type=Path)
    args = parser.parse_args()
    if min(args.seconds, args.rounds) < 1 or min(args.history, args.warm) < 0:
        parser.error("rounds/seconds must be positive, history/warm non-negative")
    bins = args.bin.resolve()
    print(json.dumps(dict(phase=args.phase, history=args.history, rounds=args.rounds,
                          exe_sha256=hashlib.sha256((bins / "ofdown.exe").read_bytes()).hexdigest(),
                          logical_cpus=os.cpu_count(), warm=args.warm, seconds=args.seconds)), flush=True)
    timings = []
    log = args.log.open("x", encoding="utf8") if args.log else None
    try:
        for n in range(1, args.rounds+1):
            with tempfile.TemporaryDirectory(prefix="ofdown-profile-") as folder:
                profile = Profile(bins, Path(folder), args.history)
                if args.phase == "restore":
                    result = restore(profile)
                else:
                    with profile.run(args.phase == "tray"):
                        if args.phase == "startup":
                            timings.append(profile.start_ms)
                            result = dict(round=n, ready_ms=profile.start_ms)
                        elif args.phase == "single":
                            with streaming(profile, args.warm + args.seconds):
                                result = record(profile, args, n, log)
                        else:
                            result = record(profile, args, n, log)
                print(json.dumps(result), flush=True)
    finally:
        if log:
            log.close()
    if timings:
        print(json.dumps(dict(median_ms=median(timings), p95_ms=p95(timings), max_ms=max(timings))))


if __name__ == "__main__":
    main()
