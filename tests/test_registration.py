"""Exercise Unix registration with a simulated platform and disposable home."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path
import runpy
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch

BROWSER = Path(__file__).resolve().parents[1] / "browser"
APP_SUPPORT = "Library/Application Support/"
LOCATIONS = {
    ("linux", "chrome"): ".config/google-chrome/NativeMessagingHosts",
    ("linux", "edge"): ".config/microsoft-edge/NativeMessagingHosts",
    ("linux", "firefox"): ".mozilla/native-messaging-hosts",
    ("darwin", "chrome"): APP_SUPPORT + "Google/Chrome/NativeMessagingHosts",
    ("darwin", "edge"): APP_SUPPORT + "Microsoft Edge/NativeMessagingHosts",
    ("darwin", "firefox"): APP_SUPPORT + "Mozilla/NativeMessagingHosts",
}


class Registration(unittest.TestCase):
    def test_preview_install_remove(self):
        for (platform, browser), suffix in LOCATIONS.items():
            with self.subTest(platform=platform, browser=browser), tempfile.TemporaryDirectory() as d:
                root = Path(d).resolve()
                pkg = root / "应用 文件夹"
                pkg.mkdir()
                script = pkg / "connect.py"
                shutil.copyfile(BROWSER / script.name, script)
                for src in BROWSER.glob("org.*.json"):
                    shutil.copyfile(src, pkg / src.name)
                # Windows ignores Unix executable bits on chmod, so simulate only
                # the move from a non-executable package to a Unix executable.
                host = pkg / "ofdown-host"
                host.touch(mode=0o755)
                host.chmod(0o755)
                home = root / "home"
                dest = home / suffix / "org.ofdown.bridge.json"
                stat = Path.stat
                def mode(f, *a, **kw):
                    actual = stat(f, *a, **kw)
                    if f == host:
                        return type(actual)([actual.st_mode | 0o111, *actual[1:]])
                    return actual
                def run(action):
                    out = io.StringIO()
                    with patch.object(Path, "home", return_value=home), \
                         patch.object(sys, "platform", platform), \
                         patch.object(sys, "argv", [str(script), action, browser]), \
                         patch.object(Path, "stat", mode), redirect_stdout(out), redirect_stderr(out):
                        runpy.run_path(str(script), run_name="__main__")
                    self.assertEqual(out.getvalue().strip(), str(dest))
                run("preview")
                self.assertFalse(home.exists())
                run("install")
                run("install")
                manifest = json.loads(dest.read_text(encoding="utf8"))
                self.assertEqual(manifest["path"], str(host))
                self.assertIn("allowed_extensions" if browser == "firefox" else "allowed_origins",
                              manifest)
                run("uninstall")
                self.assertFalse(dest.exists())
                dest.write_text('{"name":"someone-else"}', encoding="utf8")
                for action in ("install", "uninstall"):
                    with self.assertRaises(SystemExit):
                        run(action)
                self.assertEqual(dest.read_text(encoding="utf8"), '{"name":"someone-else"}')


if __name__ == "__main__":
    unittest.main()
