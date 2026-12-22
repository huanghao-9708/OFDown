"""Check a shipped CLI against one deterministic, loopback-only BT v1 peer.

    python -B tests/test_bt_release.py dist/OFDown-1.1.0-Windows-x64
    python -B tests/test_bt_release.py NEW_DIR --previous OLD_DIR --csv target/run.csv

Only Python's standard library and the extracted program(s) are needed.
Each run uses a new OFDOWN_HOME. No tracker, DHT, public service or real file.
"""
import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import socketserver
import struct
import subprocess
import tempfile
import threading
import time

PIECE = 4 * 1024**2
SIZE = 3 * PIECE - 137
RATE = 768 * 1024
DIGEST = "f1b564c9d9903f64e33d24f951f8edaa818a279faa4c72750c184b70edab15d8"
FIELDS = ("elapsed_s phase verified_bytes receive_Bps received_bytes connected "
          "active connecting idle_seconds activity").split()


def check(ok, message):
    if not ok:
        raise AssertionError(message)


class Peer(socketserver.StreamRequestHandler):
    """Serve metadata and requested blocks of a single in-memory test file."""
    def send(self, packet):
        self.wfile.write(struct.pack(">I", len(packet)) + packet)

    def handle(self):
        try:
            self.request.settimeout(20)
            self.exchange()
        except (ConnectionError, TimeoutError):
            # Metadata retrieval, pause and task completion all close sockets.
            pass

    def exchange(self):
        s = self.server
        hello = self.rfile.read(68)
        if (len(hello) != 68 or hello[:20] != b"\x13BitTorrent protocol"
                or hello[28:48] != s.info_hash):
            return
        s.connected.set()
        self.wfile.write(hello[:20] + b"\0\0\0\0\0\x10\0\0" + s.info_hash + b"-OD1100-0123456789ab")
        self.send(b"\x05\xe0")  # All three pieces.
        size = str(len(s.info)).encode()
        self.send(b"\x14\0d1:md11:ut_metadatai3ee13:metadata_sizei" + size + b"ee")
        self.send(b"\x01")
        while not s.stopped.is_set():
            prefix = self.rfile.read(4)
            if len(prefix) != 4:
                return
            length, = struct.unpack(">I", prefix)
            if length > 65536:
                return
            packet = self.rfile.read(length)
            if packet.startswith(b"\x14\x03"):
                self.send(b"\x14\x03d8:msg_typei1e5:piecei0e10:total_sizei" + size + b"ee" + s.info)
            elif len(packet) == 13 and packet[0] == 6:
                index, begin, count = struct.unpack(">III", packet[1:])
                start = index * PIECE + begin
                if begin >= PIECE or not 0 < count <= 16384 or start + count > SIZE:
                    return
                if s.stall and s.sent >= PIECE + 1024**2 and s.paused is None:
                    s.paused = time.monotonic()
                    if s.stopped.wait(7.5):
                        return
                    s.resumed = time.monotonic()
                if s.stopped.wait(count / RATE):
                    return
                self.send(b"\x07" + packet[1:9] + s.payload[start:start+count])
                s.sent += count


class Swarm(socketserver.ThreadingTCPServer):
    daemon_threads = True

    def __init__(self, stall):
        super().__init__(("127.0.0.1", 0), Peer)
        self.stall, self.sent = stall, 0
        self.paused = self.resumed = None
        self.connected, self.stopped = threading.Event(), threading.Event()
        self.payload = (bytes(range(1, 252)) * ((SIZE + 250) // 251))[:SIZE]
        check(hashlib.sha256(self.payload).hexdigest() == DIGEST, "Wrong fixture")
        pieces = b"".join(hashlib.sha1(self.payload[i:i+PIECE]).digest() for i in range(0, SIZE, PIECE))
        self.info = (f"d6:lengthi{SIZE}e4:name12:Transfer.bin12:piece lengthi{PIECE}e6:pieces60:"
                     .encode() + pieces + b"e")
        self.info_hash = hashlib.sha1(self.info).digest()
        self.magnet = f"magnet:?xt=urn:btih:{self.info_hash.hex()}&x.pe=127.0.0.1:{self.server_address[1]}"

    def __enter__(self):
        threading.Thread(target=self.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *args):
        self.stopped.set()
        self.shutdown()
        super().__exit__(*args)


def program(folder):
    name = "ofdown-cli.exe" if os.name == "nt" else "ofdown-cli"
    return str((folder / name).resolve(strict=True))


def call(exe, options, *args):
    result = subprocess.run([exe, "--json", *args], **options, timeout=15)
    check(not result.returncode, result.stderr.decode(errors="replace"))
    return json.loads(result.stdout)


def transfer(peer, exe, options, key=None, pause=False):
    args = ["resume", key] if key else ["download", peer.magnet, "--sha256", DIGEST, "--dir", "."]
    start = time.monotonic()
    peer.connected.clear()
    rows = []
    proc = subprocess.Popen([exe, "--json", *args], **options)
    try:
        limit = start + 90
        while not peer.connected.wait(.1) and proc.poll() is None:
            check(time.monotonic() < start + 18, "The CLI did not reach the loopback peer")
        requested = False
        while proc.poll() is None:
            check(time.monotonic() < limit, "Transfer timed out")
            try:
                [state] = call(exe, options, "list")
            except AssertionError:
                # The CLI may have closed the endpoint while 'list' was starting.
                proc.wait(timeout=3)
                break
            t = time.monotonic()
            check(key is None or state["id"] == key, "Task identity changed")
            key = state["id"]
            check("127.0.0.1" not in json.dumps(state), "Peer leaked into status")
            bt = state.get("bt", {})
            # Earlier releases expose peer totals but not the 1.1.0 fields.
            if bt and not pause:
                check(not bt["dht"] and not bt["local_discovery"] and not bt["extra_trackers"],
                      "Unexpected auxiliary discovery")
                check(1 <= bt["sample_count"] <= 30 and len(bt["recent_bps"]) == 30
                      and abs(bt["recent_bps"][-1] - state["bytes_per_second"]) <= 1,
                      "Chart and CLI disagree")
            rows.append((t, state))
            if pause and state["bytes"] >= PIECE and not requested:
                call(exe, options, "pause", key)
                requested = True
            time.sleep(.20)
        out, err = proc.communicate(timeout=4)
        check(out, err.decode(errors="replace"))
        final = json.loads(out)
        check(final["phase"] == ("Paused" if pause else "Done"), final)
        check(final["id"] == key and not final.get("bt") and final["bytes_per_second"] == 0,
              "Unexpected final state")
        if not pause:
            check(proc.returncode == 0, err.decode(errors="replace"))
        if not rows or rows[-1][1]["phase"] != final["phase"]:
            rows.append((time.monotonic(), final))
        return final, rows, start
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=10)


def exercise(folder, previous=None, csv_file=None):
    exe = program(folder)
    with tempfile.TemporaryDirectory(prefix="ofdown-bt-") as temp, Swarm(previous is None) as peer:
        d = Path(temp)
        data_dir = d / "data"
        data_dir.mkdir(parents=True, exist_ok=True)
        # 1.11.0 默认开启公开 DHT 与 LPD；本离线回环回归显式写入 config.json 关闭辅助发现。
        (data_dir / "config.json").write_text(
            json.dumps({"discovery": {"dht": "Off", "local_peers": False, "subscribe": False, "feed": ""}}),
            encoding="utf-8",
        )
        options = dict(cwd=d, env={**os.environ, "OFDOWN_HOME": str(data_dir)},
                       stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if os.name == "nt":
            options["creationflags"] = subprocess.CREATE_NO_WINDOW
        if previous:
            paused, _, _ = transfer(peer, program(previous), options, pause=True)
            old = call(exe, options, "status", paused["id"])
            check(0 < old["bytes"] == paused["bytes"] < SIZE and old["phase"] == "Paused"
                  and not old.get("bt"), "Existing job did not migrate")
            done, rows, _ = transfer(peer, exe, options, old["id"])
            recent = [s["bt"]["received_bytes"] for _, s in rows if s.get("bt")]
            check(recent and 0 < max(recent) <= SIZE - old["bytes"], "Recheck counted as traffic")
            print("Resumed the same job from", old["bytes"], "verified bytes")
        else:
            done, rows, start = transfer(peer, exe, options)
            check(peer.paused and peer.resumed, "Missing controlled stall")
            live = [(t, s) for t, s in rows if s.get("bt")]
            check(any(not s["bytes"] and s["bytes_per_second"] > 0 for _, s in live),
                  "No speed before first piece")
            flat = [s for t, s in live if peer.paused + 5.2 <= t <= peer.resumed - .1]
            back = [s for t, s in live if t > peer.resumed + 1]
            check(len(flat) >= 3 and len({s["bt"]["received_bytes"] for s in flat}) == 1
                  and all(s["bytes_per_second"] == 0 and s["bt"]["activity"] == "waiting"
                          and s["bt"]["idle_seconds"] >= 4 and s["bt"]["connected_peers"] == 1
                          and s["bt"]["active_peers"] == 0 for s in flat), "Stall not detected")
            check(len(back) >= 3 and all(s["bytes_per_second"] > 0 and s["bt"]["activity"] == "receiving"
                                         for s in back), "No recovery")
            print("Stall duration %.3fs, waiting samples %d, resumed samples %d"
                  % (peer.resumed - peer.paused, len(flat), len(back)))
        check(done["bytes"] == SIZE and done["sha256"] == DIGEST
              and hashlib.sha256((d / "Transfer.bin").read_bytes()).hexdigest() == DIGEST,
              "Result checksum mismatch")
        check(not list(d.glob("*.part")) and len(call(exe, options, "list")) == 1, "Incomplete cleanup")
        if csv_file:
            keys = ("received_bytes", "connected_peers", "active_peers",
                    "connecting_peers", "idle_seconds", "activity")
            with csv_file.open("x", encoding="ascii", newline="") as file:
                writer = csv.writer(file, lineterminator="\n")
                writer.writerow(FIELDS)
                for t, s in rows:
                    writer.writerow([f"{t - start:.3f}", s["phase"], s["bytes"], s["bytes_per_second"],
                                     *(s.get("bt", {}).get(k) for k in keys)])
        print("SHA-256 OK", done["sha256"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--previous", type=Path, help="Also test a transfer paused on this version")
    parser.add_argument("--csv", type=Path, help="New file for anonymous stall samples")
    args = parser.parse_args()
    if args.csv and args.csv.exists():
        parser.error("CSV already exists")
    exercise(args.folder, csv_file=args.csv)
    if args.previous:
        exercise(args.folder, previous=args.previous)
