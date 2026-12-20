"""Create and re-read a deterministic source archive from project files only."""
import argparse
import gzip
import hashlib
import io
from pathlib import Path
import re
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
FILES = [
    ".gitignore", "LICENSE", "README.md", "Cargo.toml", "Cargo.lock", "build.rs",
    "ui/main.slint", "ui/settings.slint", "ui/theme.slint", "ui/types.slint", "ui/ofdown.ico", "doc/product.md",
    "browser/connect.py", "browser/connect.ps1", "browser/README.md",
    "browser/firefox-manifest.json", "browser/org.ofdown.bridge.json",
    "browser/org.ofdown.bridge.firefox.json",
    "browser/extension/capture.js", "browser/extension/manifest.json",
    "browser/extension/popup.html", "browser/extension/popup.js",
    "browser/extension/worker.js", "browser/extension/icon.png",
    "browser/extension/rules.js", "browser/extension/options.html", "browser/extension/options.js",
    "doc/v1/product.md", "doc/v1/design.md", "doc/v1/technical.md", "doc/v1/guide.md",
    "doc/v1/verification.md", "doc/v1/review.html", "doc/v2/product.md",
    "doc/v2/design.md", "doc/v2/technical.md", "doc/v2/review.html",
    "doc/v2/preview.html", "doc/v2/light.png", "doc/v2/dark.png",
    "scripts/roadmap-template.html", "doc/roadmap/index.html",
    "doc/roadmap/README.md", "doc/roadmap/phase-1.md", "doc/roadmap/phase-2.md",
    "doc/roadmap/phase-3.md", "doc/roadmap/phase-4.md", "doc/roadmap/phase-5.md",
    "doc/roadmap/phase-6.md", "doc/roadmap/phase-7.md", "doc/roadmap/phase-8.md", "doc/roadmap/phase-9.md",
    "doc/roadmap/backlog.csv",
    "doc/roadmap/transfer.csv", "doc/research/xdown-settings.md",
    "doc/research/xdown-settings.csv", "doc/research/xdown-settings.html",
]
PATTERNS = [
    "src/**/*.rs", "tests/*.rs", "tests/*.cjs", "tests/test_*.py",
    "scripts/*.py", "scripts/*.cjs", "scripts/*.ps1", "scripts/package-unix.sh",
    "scripts/installer.wxs", "scripts/review-template.html", "doc/demo/*.png",
    "doc/v1/measurements.csv", "doc/v1/bt-speed.csv",
]


def collect():
    paths = {ROOT / n for n in FILES}
    for pattern in PATTERNS:
        paths.update(ROOT.glob(pattern))
    contents = {}
    for p in sorted(paths):
        if p.is_symlink() or not p.is_file() or p.resolve() != p:
            raise ValueError(f"Missing or unexpected file type {p}")
        name = p.relative_to(ROOT).as_posix()
        if name in contents:
            raise ValueError(f"Duplicate path {name}")
        data = p.read_bytes()
        if name.endswith(".sh"):
            data = data.replace(b"\r\n", b"\n")
        contents[name] = data
    return contents


def digest(file):
    h = hashlib.sha256()
    with file.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def pack(output, name):
    contents = collect()
    with output.open("wb") as raw, gzip.GzipFile(
            filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=9) as zipped:
        with tarfile.open(fileobj=zipped, mode="w") as tar:
            for path, data in contents.items():
                info = tarfile.TarInfo(name + "/" + path)
                info.size = len(data)
                info.mode = 0o755 if path.endswith(".sh") else 0o644
                tar.addfile(info, io.BytesIO(data))
    with tarfile.open(output, mode="r:gz") as tar:
        entries = tar.getmembers()
        if [x.name for x in entries] != [name + "/" + path for path in contents]:
            raise ValueError("Source paths differ")
        for item in entries:
            path = item.name[len(name) + 1:]
            if not item.isfile() or tar.extractfile(item).read() != contents[path]:
                raise ValueError("Source archive mismatch: " + path)
    print("Verified source files", len(contents))


def checksum(files, path):
    data = "".join(f"{digest(file)}  {file.name}\n" for file in sorted(files))
    path.write_text(data, encoding="ascii", newline="\n")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, default=ROOT / "dist")
    parser.add_argument("--index", action="store_true",
                        help="Also verify and index the Windows x64 and Linux x64 distributions")
    args = parser.parse_args()
    dist = args.out.resolve()
    dist.mkdir(exist_ok=True, parents=True)
    manifest = (ROOT / "Cargo.toml").read_text(encoding="utf8")
    version = re.search(r'(?m)^version = "([0-9]+\.[0-9]+\.[0-9]+)"$', manifest)[1]
    base = "OFDown-" + version
    name = base + "-Source"
    output = dist / (name + ".tar.gz")
    with tempfile.TemporaryDirectory(dir=dist, prefix="src-") as temp:
        artifact = Path(temp) / output.name
        pack(artifact, name)
        artifact.replace(output)
    checksum([output], dist / (name + ".sha256"))
    print(output, output.stat().st_size, digest(output))
    if args.index:
        files = [output]
        for title, page in [("Handbook", "doc/v1/review.html"), ("Roadmap", "doc/roadmap/index.html")]:
            standalone = dist / f"{base}-{title}.html"
            reader = ROOT / page
            if standalone.is_symlink():
                raise ValueError(f"Unexpected {title} symlink")
            standalone.write_bytes(reader.read_bytes())
            if digest(standalone) != digest(reader):
                raise ValueError(f"{title} mismatch")
            files.append(standalone)
        for target, extensions in (("Windows-x64", ["zip", "msi"]), ("Linux-x64", ["tar.gz"]),
                                   ("Linux-x64-CLI-musl", ["tar.gz"])):
            stem = base + "-" + target
            lines = (dist / (stem + ".sha256")).read_text(encoding="ascii").splitlines()
            for extension in extensions:
                file = dist / (stem + "." + extension)
                if f"{digest(file)}  {file.name}" not in lines:
                    raise ValueError(f"Changed distribution {file.name}")
                files.append(file)
        checksum(files, dist / (base + "-SHA256SUMS.txt"))
        checksum(files, dist / "SHA256SUMS.txt")
        print("Verified release files", len(files))


if __name__ == "__main__":
    main()
