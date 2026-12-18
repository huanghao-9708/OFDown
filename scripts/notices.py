"""Collect local Cargo metadata and the notices shipped in dependency archives."""
import hashlib
import json
from pathlib import Path
import subprocess


def inventory(target, cli_only):
    args = ["cargo", "metadata", "--format-version", "1", "--locked", "--offline",
            "--filter-platform", target]
    if cli_only:
        args += ["--no-default-features", "--features", "bt"]
    graph = json.loads(subprocess.check_output(args))
    root = graph["resolve"]["root"]
    ids = {node["id"] for node in graph["resolve"]["nodes"]}
    app = next(x for x in graph["packages"] if x["id"] == root)
    dependencies = [p for p in graph["packages"] if p["id"] in ids and p["id"] != root]
    return app["version"], dependencies


def write_notices(path, packages):
    header = [
        "OFDown · Third-party software",
        "Desktop UI made with Slint · https://slint.dev/",
        "https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md",
        "Cargo dependency inventory for this target, including build tools.",
        "Text identifiers below point to the bundled license and notice texts.",
        "Follow the crate or repository links for the corresponding sources and terms.",
        "",
    ]
    texts = {}
    for package in sorted(packages, key=lambda x: (x["name"], x["version"])):
        base = Path(package["manifest_path"]).parent.resolve()
        name = package["name"] + " " + package["version"]
        files = {p for p in base.iterdir()
                 if p.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "COPYRIGHT"))}
        if package.get("license_file"):
            files.add(base / package["license_file"])
        refs = []
        for file in sorted(files):
            if not file.resolve().is_relative_to(base) or not file.is_file():
                continue
            contents = file.read_text(encoding="utf-8", errors="replace").strip()
            if not contents or "\0" in contents:
                continue
            code = hashlib.sha256(contents.encode()).hexdigest()[:16]
            texts[code] = contents
            refs.append(code)
        url = "https://crates.io/crates/" + package["name"] + "/" + package["version"]
        header.extend([name + "  " + (package.get("license") or "see license file"),
                       url + "  " + (package.get("repository") or ""), "  ".join(refs), ""])
    with path.open("w", encoding="utf-8", newline="\n") as out:
        out.write("\n".join(header))
        for code, contents in texts.items():
            out.write("\n\n------ " + code + " ------\n\n" + contents + "\n")
