"""Exercise the Windows desktop in a temporary profile using only local HTTP.

Run python scripts/benchmark.py target/bundle --rounds 3 after a production build.
Memory covers the desktop process, not this Python server or short-lived CLI clients.
"""
import argparse
import ctypes as c
from ctypes import wintypes as w
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sqlite3
import socketserver
from statistics import median
import subprocess
import tempfile
import threading
import time

if os.name != "nt":
    raise SystemExit("This benchmark uses the Windows process counters.")

user = c.WinDLL("user32")
kernel = c.WinDLL("kernel32")
psapi = c.WinDLL("psapi")
callback = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
user.GetWindowThreadProcessId.argtypes = [w.HWND, c.POINTER(w.DWORD)]
user.GetWindowTextW.argtypes = [w.HWND, w.LPWSTR, c.c_int]
user.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
user.SendMessageTimeoutW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM, w.UINT,
                                      w.UINT, c.POINTER(c.c_size_t)]
kernel.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
kernel.OpenProcess.restype = w.HANDLE
kernel.CloseHandle.argtypes = [w.HANDLE]
psapi.GetProcessMemoryInfo.argtypes = [w.HANDLE, c.c_void_p, w.DWORD]
kernel.GetProcessTimes.argtypes = [w.HANDLE] + 4 * [c.POINTER(c.c_ulonglong)]

class Counters(c.Structure):
    _fields_ = [("size", w.DWORD), ("faults", w.DWORD)] + [
        (key, c.c_size_t) for key in ["peak", "resident", "paged_peak", "paged", "nonpaged_peak",
                                     "nonpaged", "commit", "commit_peak", "private"]
    ]


def usage(handle):
    stats = Counters()
    stats.size = c.sizeof(stats)
    if not psapi.GetProcessMemoryInfo(handle, c.byref(stats), stats.size):
        raise c.WinError()
    return [round(x / 1_000_000, 3) for x in (stats.resident, stats.private)]


def cpu_seconds(handle):
    times = [c.c_ulonglong() for _ in range(4)]
    if not kernel.GetProcessTimes(handle, *(c.byref(t) for t in times)):
        raise c.WinError()
    return sum(t.value for t in times[2:]) / 10_000_000


def find_window(pid):
    found = []
    @callback
    def visit(hwnd, _):
        owner = w.DWORD()
        user.GetWindowThreadProcessId(hwnd, c.byref(owner))
        if owner.value == pid:
            title = c.create_unicode_buffer(100)
            user.GetWindowTextW(hwnd, title, len(title))
            if title.value.startswith("OFDown "):
                found.append(hwnd)
                return False
        return True
    user.EnumWindows(visit, 0)
    return found[0] if found else None


def until(check, seconds=15):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        result = check()
        if result:
            return result
        time.sleep(.015)
    raise TimeoutError("Desktop did not reach the expected state")


CHUNK = bytes(range(256)) * 64
BLOCKS = 256
SHA = hashlib.sha256(CHUNK * BLOCKS).hexdigest()


class LoopbackServer(ThreadingHTTPServer):
    def server_bind(self):
        # Avoid the base class's reverse DNS lookup for test-only addresses.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address


class LocalFile(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header("ETag", '"v1"')
        self.send_header("Content-Length", str(len(CHUNK) * BLOCKS))
        self.end_headers()
        gate = self.server.gate
        gate.wait(timeout=16)
        for _ in range(BLOCKS):
            self.wfile.write(CHUNK)
            time.sleep(.018)


def trial(bins, folder, servers):
    home = folder / "data"
    home.mkdir()
    db = sqlite3.connect(home / "tasks.sqlite3")
    db.execute("CREATE TABLE settings(id INTEGER PRIMARY KEY, data TEXT NOT NULL)")
    settings = json.dumps(dict(concurrent=10, notify=False, reveal=False, retries=0))
    db.execute("INSERT INTO settings VALUES (1,?), (2,'direct')", (settings,))
    db.commit()
    db.close()
    start = subprocess.STARTUPINFO()
    start.dwFlags |= subprocess.STARTF_USESHOWWINDOW
    start.wShowWindow = subprocess.SW_HIDE
    options = dict(cwd=folder, env={**os.environ, "OFDOWN_HOME": str(home)},
                   creationflags=subprocess.CREATE_NO_WINDOW, startupinfo=start)
    t0 = time.perf_counter()
    desktop = subprocess.Popen([bins / "ofdown.exe"], **options)
    handle = kernel.OpenProcess(0x0410, False, desktop.pid)
    window = None
    def cli(*args):
        result = subprocess.run([bins / "ofdown-cli.exe", "--json", *args], timeout=15,
                                capture_output=True, **options)
        if result.returncode:
            raise RuntimeError(result.stdout.decode("utf8") + result.stderr.decode("utf8"))
        return json.loads(result.stdout)

    def measure(n):
        gate = threading.Barrier(n + 1)
        for server in servers:
            server.gate = gate
        for i in range(n):
            address, port = servers[i // 2].server_address
            cli("download", f"http://{address}:{port}/data-{n}-{i}.bin",
                "--single", "--detach", "--sha256", SHA)
        gate.wait(timeout=16)
        time.sleep(.3)
        running = [j for j in cli("list") if j["phase"] == "Running"]
        if len(running) != n:
            raise AssertionError(f"expected {n} simultaneous downloads, got {len(running)}")
        samples = []
        while not all((folder / f"data-{n}-{i}.bin").exists() for i in range(n)):
            if len(samples) > 400:
                raise TimeoutError(cli("list"))
            samples.append(usage(handle))
            time.sleep(.08)
        for i in range(n):
            path = folder / f"data-{n}-{i}.bin"
            if hashlib.sha256(path.read_bytes()).hexdigest() != SHA:
                raise AssertionError(path.name)
        return [max(values) for values in zip(*samples)]

    try:
        if not handle:
            raise c.WinError()
        window = until(lambda: find_window(desktop.pid))
        if not user.SendMessageTimeoutW(window, 0, 0, 0, 2, 5000, c.byref(c.c_size_t())):
            raise TimeoutError("Window did not respond")
        result = dict(window_ms=round((time.perf_counter() - t0) * 1000, 1))
        time.sleep(1)
        initial = cpu_seconds(handle)
        t1 = time.perf_counter()
        time.sleep(3)
        result["idle_cpu_pct_one_core"] = round((cpu_seconds(handle) - initial) * 100 /
                                                (time.perf_counter() - t1), 3)
        result["idle_MB"] = usage(handle)
        result["one_peak_MB"] = measure(1)
        result["ten_peak_MB"] = measure(10)
        time.sleep(1)
        result["after_MB"] = usage(handle)
        if len([j for j in cli("list") if j["phase"] == "Done"]) != 11:
            raise AssertionError("missing completed tasks")
        return result
    finally:
        if handle:
            kernel.CloseHandle(handle)
        if desktop.poll() is None:
            if window:
                user.PostMessageW(window, 0x0010, 0, 0)
            try:
                desktop.wait(timeout=5)
            except subprocess.TimeoutExpired:
                # This is the child we just launched against our isolated database.
                desktop.terminate()
                desktop.wait(timeout=5)
                raise RuntimeError("Test desktop did not close cleanly")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("bin", type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    servers = []
    try:
        for i in range(1, 6):
            server = LoopbackServer((f"127.0.0.{i}", 0), LocalFile)
            servers.append(server)
            threading.Thread(target=server.serve_forever, daemon=True).start()
        results = []
        print("MB = [working set, private committed bytes], decimal megabytes", flush=True)
        for _ in range(args.rounds):
            with tempfile.TemporaryDirectory(prefix="ofdown-benchmark-") as folder:
                record = trial(args.bin.resolve(), Path(folder), servers)
                results.append(record)
                print(json.dumps(record), flush=True)
        aggregate = {}
        for k, v in results[0].items():
            rows = [r[k] for r in results]
            aggregate[k] = [median(col) for col in zip(*rows)] if isinstance(v, list) else median(rows)
        print("median", json.dumps(aggregate))
    finally:
        for server in servers:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    main()
