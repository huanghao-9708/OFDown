"""Per-user native host registration for the Linux or macOS package."""
import argparse
import json
import sys
from pathlib import Path


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["preview", "install", "uninstall"])
    parser.add_argument("browser", choices=["chrome", "edge", "firefox"])
    args = parser.parse_args()
    base = Path(__file__).resolve().parent
    home = Path.home()
    if sys.platform == "darwin":
        root = home / "Library" / "Application Support"
        locations = {
            "chrome": root / "Google" / "Chrome",
            "edge": root / "Microsoft Edge",
            "firefox": root / "Mozilla",
        }
    elif sys.platform.startswith("linux"):
        locations = {
            "chrome": home / ".config" / "google-chrome",
            "edge": home / ".config" / "microsoft-edge",
            "firefox": home / ".mozilla",
        }
    else:
        parser.error("On Windows use connect.ps1")
    firefox = args.browser == "firefox"
    suffix = ".firefox" if firefox else ""
    src = base / ("org.ofdown.bridge" + suffix + ".json")
    name = "native-messaging-hosts" if firefox and sys.platform.startswith("linux") else "NativeMessagingHosts"
    dest = locations[args.browser] / name / "org.ofdown.bridge.json"
    info = json.loads(src.read_text(encoding="utf8"))
    host = base / "ofdown-host"
    info["path"] = str(host)
    print(dest)
    if args.action == "preview":
        return
    if dest.is_symlink():
        parser.error("Refusing to modify a link")
    if dest.exists() and json.loads(dest.read_text(encoding="utf8")) != info:
        parser.error("Another installation owns this registration")
    if args.action == "uninstall":
        dest.unlink(missing_ok=True)
        return
    if not host.is_file() or not host.stat().st_mode & 0o111:
        parser.error("Missing executable ofdown-host")
    if not dest.exists():
        dest.parent.mkdir(parents=True, exist_ok=True)
        with dest.open("x", encoding="utf8") as f:
            json.dump(info, f, ensure_ascii=False, indent=2)


if __name__ == "__main__":
    main()
