"""Build and verify local OFDown archives from an existing Cargo build (Python 3.10+)."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import zipfile

sys.dont_write_bytecode = True
from installer import create as create_msi
from notices import inventory, write_notices

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "dist"


def sha(path):
    hasher = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            hasher.update(block)
    return hasher.hexdigest()


def file_map(stage):
    return {file.relative_to(stage).as_posix(): sha(file)
            for file in sorted(stage.rglob("*")) if file.is_file()}


def copy(source, dest):
    dest.parent.mkdir(exist_ok=True, parents=True)
    shutil.copyfile(source, dest)
    dest.chmod(0o644)


def executable(source, dest):
    copy(source, dest)
    dest.chmod(0o755)


def package_browser(stage, bins, win, version):
    src = ROOT / "browser"
    dest = stage / "browser"
    host = "ofdown-host" + (".exe" if win else "")
    executable(bins / host, dest / host)
    for name in ["org.ofdown.bridge.json", "org.ofdown.bridge.firefox.json",
                 "connect.ps1" if win else "connect.py", "README.md"]:
        copy(src / name, dest / name)
    for target in ("extension", "firefox"):
        for name in ["capture.js", "popup.html", "popup.js", "worker.js", "icon.png", "manifest.json",
                     "rules.js", "options.html", "options.js"]:
            file = src / "extension" / name
            if target == "firefox" and name == "manifest.json":
                file = src / "firefox-manifest.json"
            copy(file, dest / target / name)
        manifest = (dest / target / "manifest.json").read_text(encoding="utf-8")
        if json.loads(manifest)["version"] != version:
            raise ValueError("Extension version differs from application")


def desktop(stage, bins, win, mac, version):
    if mac:
        app = stage / "OFDown.app"
        contents = app / "Contents"
        exe = contents / "MacOS/ofdown"
        executable(bins / "ofdown", exe)
        info = dict(CFBundleExecutable="ofdown", CFBundleName="OFDown",
                    CFBundleIdentifier="org.ofdown.app", CFBundlePackageType="APPL",
                    CFBundleVersion=version, CFBundleShortVersionString=version,
                    NSHighResolutionCapable=True)
        (contents / "Info.plist").write_bytes(plistlib.dumps(info))
        # Sign only the local bundle, without any external identity or service.
        subprocess.run(["codesign", "--force", "--sign", "-", app], check=True)
        subprocess.run(["codesign", "--verify", "--strict", app], check=True)
    else:
        name = "OFDown.exe" if win else "ofdown"
        executable(bins / name.lower(), stage / name)
    package_browser(stage, bins, win, version)


def archive(stage, output, win):
    files = file_map(stage)
    if win:
        with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for name in files:
                z.write(stage / name, name)
        with zipfile.ZipFile(output) as z:
            hashes = {name: hashlib.sha256(z.read(name)).hexdigest() for name in z.namelist()}
    else:
        with tarfile.open(output, "w:gz", compresslevel=9) as t:
            for name in files:
                src = stage / name
                item = t.gettarinfo(str(src), arcname=stage.name + "/" + name)
                item.uid = item.gid = 0
                item.uname = item.gname = "root"
                item.mode = 0o755 if src.name in ("ofdown", "ofdown-cli", "ofdown-host") else 0o644
                with src.open("rb") as source:
                    t.addfile(item, source)
        hashes = {}
        with tarfile.open(output, "r:gz") as t:
            for entry in t:
                name = entry.name.removeprefix(stage.name + "/")
                hashes[name] = hashlib.sha256(t.extractfile(entry).read()).hexdigest()
                if Path(name).name in ("ofdown", "ofdown-cli", "ofdown-host") and not entry.mode & stat.S_IXUSR:
                    raise ValueError("Missing executable mode for " + name)
    if hashes != files:
        raise ValueError("Archive content mismatch")
    print("Verified archive payload and file count", len(files))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", required=True)
    parser.add_argument("--bin", required=True, type=Path)
    parser.add_argument("--wix", type=Path)
    parser.add_argument("--out", type=Path, default=DIST)
    parser.add_argument("--cli-only", action="store_true")
    args = parser.parse_args()
    bins = args.bin.resolve()
    os.chdir(ROOT)
    win = "windows" in args.target
    mac = "apple-darwin" in args.target
    if win and args.cli_only or args.wix and not win or mac and sys.platform != "darwin" and not args.cli_only:
        parser.error("Unsupported combination for this host")
    if not (win or mac or "linux" in args.target):
        parser.error("Unsupported target")
    arch = {"x86_64": "x64", "aarch64": "arm64"}[args.target.split("-")[0]]
    platform = "Windows" if win else "macOS" if mac else "Linux"
    version, packages = inventory(args.target, args.cli_only)
    stem = f"OFDown-{version}-{platform}-{arch}"
    if args.cli_only:
        stem += "-CLI"
    if "musl" in args.target:
        stem += "-musl"
    dist = args.out.resolve()
    dist.mkdir(exist_ok=True, parents=True)
    target = ROOT / "target"
    target.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target, prefix="pkg-") as temp:
        work = Path(temp)
        stage = work / stem
        stage.mkdir()
        cli = "ofdown-cli" + (".exe" if win else "")
        executable(bins / cli, stage / cli)
        if not args.cli_only:
            desktop(stage, bins, win, mac, version)
        copy(ROOT / "doc/v1/guide.md", stage / "README.md")
        copy(ROOT / "LICENSE", stage / "LICENSE")
        write_notices(stage / "THIRD-PARTY.txt", packages)
        manifest = "".join(f"{digest}  {name}\n" for name, digest in file_map(stage).items())
        (stage / "SHA256.txt").write_text(manifest, encoding="ascii", newline="\n")
        product = work / (stem + (".zip" if win else ".tar.gz"))
        archive(stage, product, win)
        products = [product]
        if args.wix:
            msi = work / (stem + ".msi")
            create_msi(args.wix.resolve(), stage, msi, version)
            products.append(msi)
        if win:
            # Always expose an unpacked versioned folder. Refuse to replace
            # unexpected files in older distributions or user profiles.
            for name in file_map(stage):
                path = dist / stem / name
                if path.is_symlink() or not path.resolve().is_relative_to(dist):
                    raise ValueError("Unsafe destination " + name)
                copy(stage / name, path)
        checksums = []
        for product in products:
            digest = sha(product)
            output = dist / product.name
            product.replace(output)
            checksums.append(f"{digest}  {output.name}\n")
            print(output, output.stat().st_size, digest)
        (dist / (stem + ".sha256")).write_text("".join(checksums), encoding="ascii", newline="\n")


if __name__ == "__main__":
    main()
