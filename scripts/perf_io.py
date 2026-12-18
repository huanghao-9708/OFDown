"""Measure multi-task, small-file, BT multi-file, and disk I/O baselines across 3+ rounds.

Runs only against local loopback fixtures and temporary OFDOWN_HOME directories.
Examples:
    python -B scripts/perf_io.py dist/OFDown-1.5.0-Windows-x64 --rounds 3
    python -B scripts/perf_io.py --disk-micro --rounds 3
"""
import argparse
import ctypes as c
from ctypes import wintypes as w
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socketserver
from statistics import median
import subprocess
import tempfile
import threading
import time

if os.name == "nt":
    kernel = c.WinDLL("kernel32", use_last_error=True)
    psapi = c.WinDLL("psapi", use_last_error=True)
    kernel.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
    kernel.OpenProcess.restype = w.HANDLE
    kernel.CloseHandle.argtypes = [w.HANDLE]
    kernel.GetProcessTimes.argtypes = [w.HANDLE] + 4 * [c.POINTER(c.c_ulonglong)]
    psapi.GetProcessMemoryInfo.argtypes = [w.HANDLE, c.c_void_p, w.DWORD]

    class ProcessMemoryCountersEx(c.Structure):
        _fields_ = [
            ("cb", w.DWORD),
            ("PageFaultCount", w.DWORD),
            ("PeakWorkingSetSize", c.c_size_t),
            ("WorkingSetSize", c.c_size_t),
            ("QuotaPeakPagedPoolUsage", c.c_size_t),
            ("QuotaPagedPoolUsage", c.c_size_t),
            ("QuotaPeakNonPagedPoolUsage", c.c_size_t),
            ("QuotaNonPagedPoolUsage", c.c_size_t),
            ("PagefileUsage", c.c_size_t),
            ("PeakPagefileUsage", c.c_size_t),
            ("PrivateUsage", c.c_size_t),
        ]

    class IoCounters(c.Structure):
        _fields_ = [
            ("ReadOperationCount", c.c_ulonglong),
            ("WriteOperationCount", c.c_ulonglong),
            ("OtherOperationCount", c.c_ulonglong),
            ("ReadTransferCount", c.c_ulonglong),
            ("WriteTransferCount", c.c_ulonglong),
            ("OtherTransferCount", c.c_ulonglong),
        ]

    kernel.GetProcessIoCounters.argtypes = [w.HANDLE, c.POINTER(IoCounters)]


def process_stats(pid):
    if os.name != "nt":
        return {"ws_mb": 0.0, "priv_mb": 0.0, "cpu_s": 0.0, "read_ops": 0, "write_ops": 0, "write_mb": 0.0}
    handle = kernel.OpenProcess(0x0410, False, pid)
    if not handle:
        return None
    try:
        mem = ProcessMemoryCountersEx()
        mem.cb = c.sizeof(mem)
        if not psapi.GetProcessMemoryInfo(handle, c.byref(mem), mem.cb):
            return None
        times = [c.c_ulonglong() for _ in range(4)]
        if not kernel.GetProcessTimes(handle, *(c.byref(t) for t in times)):
            return None
        io = IoCounters()
        if not kernel.GetProcessIoCounters(handle, c.byref(io)):
            return None
        return {
            "ws_mb": round(mem.PeakWorkingSetSize / 1_000_000, 3),
            "priv_mb": round(mem.PrivateUsage / 1_000_000, 3),
            "cpu_s": round(sum(t.value for t in times[2:]) / 10_000_000, 4),
            "read_ops": io.ReadOperationCount,
            "write_ops": io.WriteOperationCount,
            "write_mb": round(io.WriteTransferCount / 1_000_000, 3),
        }
    finally:
        kernel.CloseHandle(handle)


class LoopbackServer(ThreadingHTTPServer):
    daemon_threads = True

    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address


class PayloadHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        data = self.server.payloads.get(self.path)
        if data is None:
            self.send_response(404)
            self.end_headers()
            return
        range_header = self.headers.get("Range")
        if range_header and range_header.startswith("bytes="):
            start_s, end_s = range_header[6:].split("-", 1)
            start = int(start_s)
            end = int(end_s) if end_s else len(data) - 1
            body = data[start : end + 1]
            self.send_response(206)
            self.send_header("ETag", '"perf-v1"')
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Range", f"bytes {start}-{end}/{len(data)}")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(200)
        self.send_header("ETag", '"perf-v1"')
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        step = self.server.chunk_size
        for offset in range(0, len(data), step):
            self.wfile.write(data[offset : offset + step])
            if self.server.pace_s > 0:
                time.sleep(self.server.pace_s)


def bencode_bytes(data: bytes) -> bytes:
    return f"{len(data)}:".encode("ascii") + data


def bencode(obj) -> bytes:
    if isinstance(obj, int):
        return f"i{obj}e".encode("ascii")
    if isinstance(obj, bytes):
        return bencode_bytes(obj)
    if isinstance(obj, str):
        return bencode_bytes(obj.encode("utf-8"))
    if isinstance(obj, list):
        return b"l" + b"".join(bencode(x) for x in obj) + b"e"
    if isinstance(obj, dict):
        items = sorted((k.encode("utf-8") if isinstance(k, str) else k, v) for k, v in obj.items())
        return b"d" + b"".join(bencode_bytes(k) + bencode(v) for k, v in items) + b"e"
    raise TypeError(type(obj))


class BtPeer(socketserver.StreamRequestHandler):
    def send(self, packet: bytes):
        import struct
        self.wfile.write(struct.pack(">I", len(packet)) + packet)

    def handle(self):
        import socket
        import struct
        try:
            self.request.settimeout(20)
            self.request.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            hello = self.rfile.read(68)
            s = self.server
            if len(hello) != 68 or hello[:20] != b"\x13BitTorrent protocol" or hello[28:48] != s.info_hash:
                return
            self.wfile.write(hello[:20] + b"\0\0\0\0\0\x10\0\0" + s.info_hash + b"-OD1600-0123456789ab")
            bitfield_len = (s.piece_count + 7) // 8
            bitfield = bytearray([0xFF] * bitfield_len)
            rem = s.piece_count % 8
            if rem:
                bitfield[-1] = (0xFF << (8 - rem)) & 0xFF
            self.send(b"\x05" + bytes(bitfield))
            self.send(b"\x01")
            while not s.stopped.is_set():
                prefix = self.rfile.read(4)
                if len(prefix) != 4:
                    return
                (length,) = struct.unpack(">I", prefix)
                if length > 65536:
                    return
                packet = self.rfile.read(length)
                if len(packet) == 13 and packet[0] == 6:
                    index, begin, count = struct.unpack(">III", packet[1:])
                    start = index * s.piece_len + begin
                    if begin >= s.piece_len or not 0 < count <= 32768 or start + count > len(s.payload):
                        return
                    self.send(b"\x07" + packet[1:9] + s.payload[start : start + count])
        except (ConnectionError, TimeoutError):
            pass


class TrackerHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        import socket
        import struct
        peer = socket.inet_aton("127.0.0.1") + struct.pack(">H", self.server.peer_port)
        body = bencode({b"interval": 60, b"peers": peer})
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class MultiFileSwarm(socketserver.ThreadingTCPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), BtPeer)
        self.tracker = LoopbackServer(("127.0.0.1", 0), TrackerHandler)
        self.tracker.peer_port = self.server_address[1]
        self.stopped = threading.Event()
        self.piece_len = 65536
        files = [("main-4m.bin", bytes((i * 17 + 3) % 251 for i in range(4 * 1024 * 1024)))]
        for idx in range(120):
            sub = f"dir-{idx // 20:02d}/small-{idx:03d}.txt"
            content = (f"item-{idx:03d}-" * 1024).encode("ascii")[:8192]
            files.append((sub, content))
        self.files = files
        self.payload = b"".join(content for _, content in files)
        self.piece_count = (len(self.payload) + self.piece_len - 1) // self.piece_len
        pieces = b"".join(
            hashlib.sha1(self.payload[i : i + self.piece_len]).digest()
            for i in range(0, len(self.payload), self.piece_len)
        )
        info = {
            "name": "mixed-tree",
            "piece length": self.piece_len,
            "pieces": pieces,
            "files": [{"length": len(c), "path": p.split("/")} for p, c in files],
        }
        self.info = bencode(info)
        self.info_hash = hashlib.sha1(self.info).digest()
        self.torrent_bytes = bencode({
            "announce": f"http://127.0.0.1:{self.tracker.server_address[1]}/announce",
            "info": info,
        })
        self.expected_sha = {p: hashlib.sha256(c).hexdigest() for p, c in files}

    def __enter__(self):
        threading.Thread(target=self.tracker.serve_forever, daemon=True).start()
        threading.Thread(target=self.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *args):
        self.stopped.set()
        self.tracker.shutdown()
        self.tracker.server_close()
        self.shutdown()
        super().__exit__(*args)


def run_cli(cli_exe, options, *args):
    p = subprocess.run([str(cli_exe), "--json", *args], capture_output=True, timeout=60, **options)
    if p.returncode:
        raise RuntimeError(p.stdout.decode(errors="replace") + p.stderr.decode(errors="replace"))
    return json.loads(p.stdout)


def init_db(home, concurrent=10):
    import sqlite3
    home.mkdir(parents=True, exist_ok=True)
    db = sqlite3.connect(home / "tasks.sqlite3")
    db.execute("CREATE TABLE IF NOT EXISTS tasks(seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, data TEXT NOT NULL)")
    db.execute("CREATE TABLE IF NOT EXISTS limits(id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,kib INTEGER NOT NULL)")
    db.execute("CREATE TABLE IF NOT EXISTS settings(id INTEGER PRIMARY KEY, data TEXT NOT NULL)")
    db.execute(
        "INSERT OR REPLACE INTO settings VALUES (1,?), (2,'direct')",
        (json.dumps(dict(concurrent=concurrent, notify=False, reveal=False, retries=0, range_limit=4)),),
    )
    db.commit()
    db.close()


def spawn_options(cwd, home):
    env = {**os.environ, "OFDOWN_HOME": str(home)}
    opts = dict(cwd=cwd, env=env)
    if os.name == "nt":
        si = subprocess.STARTUPINFO()
        si.dwFlags |= subprocess.STARTF_USESHOWWINDOW
        si.wShowWindow = subprocess.SW_HIDE
        opts["creationflags"] = subprocess.CREATE_NO_WINDOW
        opts["startupinfo"] = si
    return opts


def measure_http(cli_exe, urls, expected_files, concurrent=10):
    with tempfile.TemporaryDirectory(prefix="ofdown-perf-") as tmp:
        root = Path(tmp)
        home = root / "home"
        out = root / "out"
        out.mkdir()
        init_db(home, concurrent=concurrent)
        opts = spawn_options(out, home)
        srv = subprocess.Popen([str(cli_exe), "serve"], stdout=subprocess.PIPE, stderr=subprocess.PIPE, **opts)
        peak_ws = peak_priv = 0.0
        last_stats = None
        failures = 0
        try:
            # Wait until IPC is ready
            for _ in range(100):
                try:
                    run_cli(cli_exe, opts, "list")
                    break
                except Exception:
                    time.sleep(0.05)
            t0 = time.perf_counter()
            for url, sha, name in urls:
                run_cli(cli_exe, opts, "download", url, "--dir", str(out), "--name", name, "--sha256", sha, "--detach")
            deadline = t0 + 120
            while time.perf_counter() < deadline:
                s = process_stats(srv.pid)
                if s:
                    peak_ws = max(peak_ws, s["ws_mb"])
                    peak_priv = max(peak_priv, s["priv_mb"])
                    last_stats = s
                jobs = run_cli(cli_exe, opts, "list", "--count", "100")
                if len(jobs) == len(urls) and all(j["phase"] in ("Done", "Problem") for j in jobs):
                    failures = sum(1 for j in jobs if j["phase"] != "Done")
                    break
                time.sleep(0.05)
            else:
                raise TimeoutError("HTTP benchmark timed out")
            duration = round(time.perf_counter() - t0, 4)
            s = process_stats(srv.pid) or last_stats
            for name, sha in expected_files:
                if hashlib.sha256((out / name).read_bytes()).hexdigest() != sha:
                    failures += 1
            return {
                "duration_s": duration,
                "cpu_s": s["cpu_s"],
                "peak_ws_mb": peak_ws,
                "peak_priv_mb": peak_priv,
                "write_ops": s["write_ops"],
                "write_mb": s["write_mb"],
                "failures": failures,
            }
        finally:
            srv.terminate()
            try:
                srv.wait(timeout=10)
            except subprocess.TimeoutExpired:
                srv.kill()
                srv.wait(timeout=5)


def measure_bt(cli_exe):
    with tempfile.TemporaryDirectory(prefix="ofdown-perf-bt-") as tmp, MultiFileSwarm() as swarm:
        root = Path(tmp)
        home = root / "home"
        out = root / "out"
        out.mkdir()
        init_db(home, concurrent=4)
        torrent = root / "mixed.torrent"
        torrent.write_bytes(swarm.torrent_bytes)
        opts = spawn_options(out, home)
        t0 = time.perf_counter()
        proc = subprocess.Popen(
            [str(cli_exe), "--json", "download", str(torrent), "--dir", str(out)],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            **opts,
        )
        peak_ws = peak_priv = 0.0
        last_stats = {"cpu_s": 0.0, "read_ops": 0, "write_ops": 0, "write_mb": 0.0}
        try:
            while proc.poll() is None:
                s = process_stats(proc.pid)
                if s:
                    peak_ws = max(peak_ws, s["ws_mb"])
                    peak_priv = max(peak_priv, s["priv_mb"])
                    last_stats = s
                if time.perf_counter() - t0 > 120:
                    raise TimeoutError("BT benchmark timed out")
                time.sleep(0.05)
            out_bytes, err_bytes = proc.communicate(timeout=5)
            duration = round(time.perf_counter() - t0, 4)
            failures = 0 if proc.returncode == 0 else 1
            if failures == 0:
                tree_dir = out / "mixed-tree"
                for rel, sha in swarm.expected_sha.items():
                    if hashlib.sha256((tree_dir / rel).read_bytes()).hexdigest() != sha:
                        failures += 1
            return {
                "duration_s": duration,
                "cpu_s": last_stats["cpu_s"],
                "peak_ws_mb": peak_ws,
                "peak_priv_mb": peak_priv,
                "read_ops": last_stats["read_ops"],
                "write_ops": last_stats["write_ops"],
                "write_mb": last_stats["write_mb"],
                "failures": failures,
            }
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)


def run_disk_micro(rounds):
    print("== Disk I/O Micro-Benchmarks ==")
    size = 64 * 1024 * 1024
    zero_block = b"\0" * (1024 * 1024)
    set_len_ms, zero_fill_ms = [], []
    small_sync_ms, small_nosync_ms = [], []
    unbuf_ms, buf_ms = [], []
    for _ in range(rounds):
        with tempfile.TemporaryDirectory(prefix="ofdown-disk-") as tmp:
            d = Path(tmp)
            p1 = d / "sparse.bin"
            t0 = time.perf_counter()
            with p1.open("wb") as f:
                f.truncate(size)
                f.flush()
                os.fsync(f.fileno())
            set_len_ms.append((time.perf_counter() - t0) * 1000)

            p2 = d / "prealloc.bin"
            t0 = time.perf_counter()
            with p2.open("wb") as f:
                for _ in range(size // len(zero_block)):
                    f.write(zero_block)
                f.flush()
                os.fsync(f.fileno())
            zero_fill_ms.append((time.perf_counter() - t0) * 1000)

            d_sync = d / "small-sync"
            d_sync.mkdir()
            t0 = time.perf_counter()
            for i in range(120):
                with (d_sync / f"f-{i}.bin").open("wb") as f:
                    f.write(b"x" * 8192)
                    f.flush()
                    os.fsync(f.fileno())
            small_sync_ms.append((time.perf_counter() - t0) * 1000)

            d_nosync = d / "small-nosync"
            d_nosync.mkdir()
            t0 = time.perf_counter()
            for i in range(120):
                with (d_nosync / f"f-{i}.bin").open("wb") as f:
                    f.write(b"x" * 8192)
            small_nosync_ms.append((time.perf_counter() - t0) * 1000)

            chunk4k = b"a" * 4096
            t0 = time.perf_counter()
            with (d / "unbuf.bin").open("wb", buffering=0) as f:
                for _ in range(4096):
                    f.write(chunk4k)
                os.fsync(f.fileno())
            unbuf_ms.append((time.perf_counter() - t0) * 1000)

            t0 = time.perf_counter()
            with (d / "buf256k.bin").open("wb", buffering=256 * 1024) as f:
                for _ in range(4096):
                    f.write(chunk4k)
                f.flush()
                os.fsync(f.fileno())
            buf_ms.append((time.perf_counter() - t0) * 1000)

    print(json.dumps({
        "prealloc_64m_set_len_ms": round(median(set_len_ms), 2),
        "prealloc_64m_zero_fill_ms": round(median(zero_fill_ms), 2),
        "small_120x8k_per_file_fsync_ms": round(median(small_sync_ms), 2),
        "small_120x8k_no_per_file_fsync_ms": round(median(small_nosync_ms), 2),
        "write_16m_4k_unbuffered_ms": round(median(unbuf_ms), 2),
        "write_16m_4k_buf256k_ms": round(median(buf_ms), 2),
    }))


def agg(rows):
    return {k: round(median(r[k] for r in rows), 4) for k in rows[0]}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("bin", nargs="?", type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--disk-micro", action="store_true")
    args = parser.parse_args()

    if args.disk_micro:
        run_disk_micro(args.rounds)
        if not args.bin:
            return

    if not args.bin:
        parser.error("Provide bin directory or --disk-micro")

    cli_name = "ofdown-cli.exe" if os.name == "nt" else "ofdown-cli"
    cli_exe = (args.bin / cli_name).resolve(strict=True)

    big_payload = bytes((i * 31 + 7) % 251 for i in range(4 * 1024 * 1024))
    big_sha = hashlib.sha256(big_payload).hexdigest()
    small_payload = bytes((i * 13 + 5) % 251 for i in range(32 * 1024))
    small_sha = hashlib.sha256(small_payload).hexdigest()

    servers = []
    try:
        for i in range(1, 6):
            srv = LoopbackServer((f"127.0.0.{i}", 0), PayloadHandler)
            srv.payloads = {"/big.bin": big_payload, "/small.bin": small_payload}
            srv.chunk_size = 64 * 1024
            srv.pace_s = 0.0
            servers.append(srv)
            threading.Thread(target=srv.serve_forever, daemon=True).start()

        multi_urls = [
            (f"http://{servers[i % 5].server_address[0]}:{servers[i % 5].server_address[1]}/big.bin", big_sha, f"big-{i}.bin")
            for i in range(10)
        ]
        multi_expected = [(f"big-{i}.bin", big_sha) for i in range(10)]

        small_urls = [
            (f"http://{servers[i % 5].server_address[0]}:{servers[i % 5].server_address[1]}/small.bin", small_sha, f"small-{i:02d}.bin")
            for i in range(60)
        ]
        small_expected = [(f"small-{i:02d}.bin", small_sha) for i in range(60)]

        multi_rows, small_rows, bt_rows = [], [], []
        for idx in range(args.rounds):
            m = measure_http(cli_exe, multi_urls, multi_expected, concurrent=10)
            multi_rows.append(m)
            print(f"multi-http r{idx+1}", json.dumps(m), flush=True)

            s = measure_http(cli_exe, small_urls, small_expected, concurrent=10)
            small_rows.append(s)
            print(f"small-http r{idx+1}", json.dumps(s), flush=True)

            b = measure_bt(cli_exe)
            bt_rows.append(b)
            print(f"mixed-bt r{idx+1}", json.dumps(b), flush=True)

        print("MEDIAN multi-http:", json.dumps(agg(multi_rows)))
        print("MEDIAN small-http:", json.dumps(agg(small_rows)))
        print("MEDIAN mixed-bt:", json.dumps(agg(bt_rows)))
    finally:
        for srv in servers:
            srv.shutdown()
            srv.server_close()


if __name__ == "__main__":
    main()
