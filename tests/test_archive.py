"""Check an OFDown binary archive, then run its CLI offline on a matching OS.

    python -B tests/test_archive.py dist/OFDown-1.1.0-Windows-x64.zip
    python3 -B tests/test_archive.py dist/OFDown-1.1.0-Linux-x64.tar.gz
    python3 -B tests/test_archive.py dist/OFDown-1.1.0-Linux-x64-CLI-musl.tar.gz

No package is installed. The app is given a temporary database and sample files.
"""
import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import sqlite3
import tarfile
import tempfile
import zipfile

SAMPLE = "http://demo.ofdown.invalid/OFDown-Sample.bin"
SHA = "341aacac661ccb210720bedaa9ead5d668fe5ea41a73532fc147c71e34040df1"


def expect(ok, message):
    if not ok:
        raise AssertionError(message)


def unpack(path, root):
    # Do not pass through absolute paths, links, archive ownership or permissions.
    def place(name, data, executable=False):
        pure = PurePosixPath(name)
        expect(not pure.is_absolute() and ".." not in pure.parts and ":" not in name
               and "\\" not in name and len(pure.parts) > 0, "Unexpected archive entry")
        dest = root.joinpath(*pure.parts)
        dest.parent.mkdir(parents=True, exist_ok=True)
        with dest.open("xb") as f:
            f.write(data)
        if executable:
            dest.chmod(0o755)

    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as z:
            for item in z.infolist():
                place(item.filename, z.read(item))
    else:
        parent = path.name.removesuffix(".tar.gz") + "/"
        with tarfile.open(path, "r:gz") as tar:
            for item in tar:
                expect(item.isfile() and item.name.startswith(parent), "Unexpected tar member")
                name = item.name[len(parent):]
                if PurePosixPath(name).name in ["ofdown", "ofdown-host", "ofdown-cli"]:
                    expect(item.mode & 0o100, "Missing executable bit")
                place(name, tar.extractfile(item).read(), bool(item.mode & 0o100))
    checksums = {}
    for line in (root / "SHA256.txt").read_text(encoding="ascii").splitlines():
        checksum, name = line.split("  ", 1)
        expect(name not in checksums, "Duplicate manifest entry")
        checksums[name] = checksum
    actual = {item.relative_to(root).as_posix(): hashlib.sha256(item.read_bytes()).hexdigest()
              for item in root.rglob("*") if item.is_file() and item != root / "SHA256.txt"}
    expect(actual == checksums, "Unpacked files differ from manifest")
    print("Verified files:", len(actual) + 1, flush=True)


def smoke(bins, folder, bt_selection=False, http_connections=False):
    cli = bins / ("ofdown-cli.exe" if os.name == "nt" else "ofdown-cli")
    home = folder / "db"
    dest = folder / "下载 文件"
    dest.mkdir()
    env = {**os.environ, "OFDOWN_HOME": str(home)}
    flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0

    def command(*args, stdin="", status=0):
        p = subprocess.run([cli, "--json", *args], cwd=folder, env=env, capture_output=True,
                           input=stdin.encode(), timeout=55, creationflags=flags)
        expect(p.returncode == status, p.stderr.decode("utf8", errors="replace"))
        expect(SAMPLE.encode() not in p.stdout, "Source URL leaked into status")
        return json.loads(p.stdout if status == 0 else p.stderr)

    expect(command("list") == [], "Unexpected initial state")
    name = "资料 01.bin"
    original = dest / name
    original.write_bytes(b"existing")
    done = command("download", "-", "--dir", str(dest), "-o", name,
                   "--sha256", SHA, stdin=SAMPLE + "\n")
    expect(done["phase"] == "Done" and done["sha256"] == SHA, "Download incomplete")
    expect(done["name"] == "资料 01 (1).bin", "Unexpected collision resolution")
    expect(original.read_bytes() == b"existing", "Existing file was overwritten")
    path = dest / done["name"]
    expect(hashlib.sha256(path.read_bytes()).hexdigest() == SHA, "Content mismatch")
    expect(command("status", done["id"])["phase"] == "Done", "Lost state on restart")
    expect(len(command("list")) == 1 and not list(dest.glob("*.part")), "Incomplete cleanup")
    print("Offline sample, stdin, Unicode path, duplicate name, SHA-256 and persisted status OK")
    if bt_selection:
        check_selection(command, folder, home, dest)
    if http_connections:
        check_connections(command, dest)


def check_connections(command, dest):
    completed = command("download", SAMPLE, "--connections", "2", "--dir", str(dest),
                        "-o", "HTTP 校验.bin", "--sha256", SHA)
    expect(completed["phase"] == "Done" and completed["range_limit"] == 2, "HTTP download failed")
    expect(command("status", completed["id"])["range_limit"] == 2, "Range ceiling lost on reopen")
    expect(hashlib.sha256((dest / completed["name"]).read_bytes()).hexdigest() == SHA,
           "HTTP task hash mismatch")
    before = command("list")
    invalid = command("download", "https://example.org/playlist.m3u8", "--connections", "2", status=1)
    expect("HTTP" in invalid["error"] and command("list") == before, "Non-HTTP option created a task")
    print("HTTP task ceiling, persisted status, SHA-256 and protocol validation OK")


def check_selection(command, folder, home, dest):
    info = (b"d5:filesld6:lengthi3e4:pathl8:extras.bee"
            b"d6:lengthi4e4:pathl3:sub6:zh.srteee"
            b"4:name7:Fixture12:piece lengthi16384e6:pieces20:"
            + hashlib.sha1(b"abcdefg").digest() + b"e")
    torrent = folder / "fixture.torrent"
    torrent.write_bytes(b"d4:info" + info + b"e")
    preview = command("inspect", torrent.name)
    digest = hashlib.sha1(info).hexdigest()
    expect(preview["info_hash"] == digest and preview["files"] == [
        {"index": 0, "path": "extras.b", "bytes": 3},
        {"index": 1, "path": "sub/zh.srt", "bytes": 4},
    ], "Incorrect BT file list")
    command("download", torrent.name, "--files", "2", "--only-add", status=1)
    command("download", torrent.name, "--files", "1", "--info-hash", "0" * 40, "--only-add", status=1)
    expect(len(command("list")) == 1, "Invalid selection created a task")
    selected = command("download", torrent.name, "--files", "1", "--info-hash", digest,
                       "--only-add", "--dir", str(dest), "-o", "仅字幕")
    expect(selected["phase"] == "Paused" and selected["bytes"] == 0, "Task should stay paused")
    expect(command("status", selected["id"]) == selected, "Selection lost across process exit")
    expect(not list(dest.glob("*.part")) and not (dest / selected["name"]).exists(),
           "Only-add created a payload file")
    with closing(sqlite3.connect(home / "tasks.sqlite3")) as db:
        row, = db.execute("SELECT data FROM tasks WHERE id=?", (selected["id"],)).fetchone()
        job = json.loads(row)
        expect(job["bt_files"] == [1] and job["resource"] == digest, "Saved selection differs")
    print("BT list, invalid selection, metadata identity and only-add OK")


def main():
    args = argparse.ArgumentParser()
    args.add_argument("archive", type=Path)
    args.add_argument("--check-only", action="store_true")
    args.add_argument("--bt-selection", action="store_true", help="Also verify OFDown 1.2 BT selection")
    args.add_argument("--http-connections", action="store_true", help="Also verify OFDown 1.4 HTTP connection limit")
    options = args.parse_args()
    with tempfile.TemporaryDirectory(prefix="ofdown-") as tmp:
        folder = Path(tmp)
        bins = folder / "OFDown 测试"
        unpack(options.archive, bins)
        if not options.check_only:
            smoke(bins, folder, options.bt_selection, options.http_connections)


if __name__ == "__main__":
    main()
