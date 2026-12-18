"""Validate the tracked settings and generate one offline, searchable roadmap."""
import argparse
import base64
import csv
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
DIR = ROOT / "doc" / "roadmap"


def load(path):
    with path.open(encoding="utf-8-sig", newline="") as f:
        return list(csv.reader(f))


def validate(ok, message):
    if not ok:
        raise ValueError(message)


def transfer():
    """Only embed the public, anonymized numeric series, never raw task JSON."""
    header, *samples = load(DIR / "transfer.csv")
    validate(header == ("elapsed_s phase verified_bytes receive_Bps received_bytes "
                        "connected active connecting idle_seconds activity").split(),
             "Unexpected transfer columns")
    validate(len(samples) == 77 and all(len(s) == len(header) for s in samples),
             "Incomplete transfer")
    previous = 0
    for time, phase, verified, rate, *peer, state in samples:
        validate(re.fullmatch(r"\d+\.\d{3}", time) and float(time) > previous,
                 "Invalid transfer time")
        validate(verified.isdecimal() and rate.isdecimal(), "Invalid transfer counters")
        previous = float(time)
        if phase == "Running":
            validate(all(v.isdecimal() for v in peer) and state in ("receiving", "waiting"),
                     "Unexpected peer state")
        else:
            validate(phase in ("Checking", "Done") and not any(peer) and not state,
                     "Runtime counters outside transfer")
    by_time = {s[0]: s for s in samples}
    validate(by_time["6.281"][4] == by_time["13.809"][4] == "5603328"
             and by_time["10.511"][3:] == ["0", "5603328", "1", "0", "0", "4", "waiting"]
             and by_time["14.111"][-1] == "receiving"
             and samples[-1][:4] == ["23.185", "Done", "12582775", "0"], "Wrong test recording")
    return [header, *samples]


def build():
    header, *rows = load(DIR / "backlog.csv")
    _, *source = load(ROOT / "doc/research/xdown-settings.csv")
    validate(len(rows) == len(source) == 258, "Settings inventory size changed")
    validate(len(header) == 12 and all(len(r) == len(header) for r in rows),
             "Unexpected CSV shape")
    validate(len(set(r[0] for r in rows)) == len(rows), "Duplicate setting ID")
    validate(sorted(r[:5] for r in rows) == sorted(r[:5] for r in source),
             "Settings differ from the original inventory")
    notes = {r[0]: r[-1] for r in source}
    md = (DIR / "README.md").read_text(encoding="utf8")
    delivered = {
        "S01": "1.1.0", "S02": "1.2.0", "S03": "1.3.0", "S04": "1.4.0",
        "S05": "1.5.0", "S06": "1.6.0", "S07": "1.7.0", "S08": "1.8.0",
        "S09": "1.9.0",
    }
    stages = []
    for chunk in re.split(r'<a id="phase-\d+"></a>', md)[1:]:
        lines = [line.strip() for line in chunk.strip().splitlines() if line.strip()]
        head = re.fullmatch(r"## (\d\d)\s+(.+?)\s+·\s+(P[0-3])", lines[0])
        validate(head and int(head[1]) == len(stages) + 1, "Unrecognized stage heading")
        key, name, priority = "S" + head[1], head[2], head[3]
        entries = [r for r in rows if r[6] == key]
        validate(entries and all(r[7] == name and r[5] == priority for r in entries),
                 "Incorrect stage or priority " + key)
        validate(all(bool(r[11]) == (key in delivered) for r in entries),
                 "Missing or misplaced delivery results")
        steps = [re.sub(r"^\d+\. ", "", ln) for ln in lines if re.match(r"^\d+\. ", ln)]
        validate(steps and lines[2].startswith("依赖") and lines[-1].startswith("**验收**"),
                 "Missing stage details " + key)
        stages.append(dict(key=key, name=name, priority=priority, count=len(entries), version=delivered.get(key),
                           reason=lines[1], requires=lines[2][2:].strip(), steps=steps,
                           acceptance=lines[-1].removeprefix("**验收**").strip()))
    validate([s["count"] for s in stages] == [11, 8, 15, 15, 39, 65, 46, 31, 28],
             "Review the per-stage totals before publishing")
    validate(sum(s["count"] for s in stages) == len(rows), "Unassigned setting")
    for number, key in enumerate(delivered, 1):
        report = (DIR / f"phase-{number}.md").read_text(encoding="utf8")
        ids = re.findall(r"(?m)^\| (XD-\d{2}\.\d{2}) \|", report)
        validate(sorted(ids) == sorted(r[0] for r in rows if r[6] == key),
                 f"Phase {number} report differs from the delivery list")
    images = {}
    for name, title in [("bt-settings", "BT 与磁力"), ("bt-subscription", "在线列表"),
                        ("bt-waiting", "节点停发"), ("bt-active", "恢复接收"),
                        ("bt-consent", "旧任务授权")]:
        data = (DIR.parent / "demo" / f"{name}.png").read_bytes()
        images[title] = "data:image/png;base64," + base64.b64encode(data).decode("ascii")
    screenshot = (DIR.parent / "demo/bt-file-selection.png").read_bytes()
    selection = "data:image/png;base64," + base64.b64encode(screenshot).decode("ascii")
    queue = {}
    for file, title in [("bt-queue.png", "BT 队列"), ("rate-plan.png", "备用限速")]:
        screenshot = (DIR.parent / "demo" / file).read_bytes()
        queue[title] = "data:image/png;base64," + base64.b64encode(screenshot).decode("ascii")
    http = {}
    for file, title in [("http-lanes.png", "HTTP 分段上限"), ("http-browser-rules.png", "接管规则")]:
        screenshot = (DIR.parent / "demo" / file).read_bytes()
        http[title] = "data:image/png;base64," + base64.b64encode(screenshot).decode("ascii")
    desktop = {}
    for file, title in [("save-folders.png", "保存目录"), ("desktop-behavior.png", "桌面行为"),
                        ("desktop-system.png", "系统连接")]:
        screenshot = (DIR.parent / "demo" / file).read_bytes()
        desktop[title] = "data:image/png;base64," + base64.b64encode(screenshot).decode("ascii")
    network = {}
    for file, title in [("bt-proxy.png", "BT 代理与绑定"), ("bt-connections-filter.png", "连接与 IP 过滤"),
                        ("diagnostics-log.png", "脱敏诊断日志")]:
        screenshot = (DIR.parent / "demo" / file).read_bytes()
        network[title] = "data:image/png;base64," + base64.b64encode(screenshot).decode("ascii")
    automation = {}
    for file, title in [("rss-feeds.png", "RSS 订阅预览"), ("rss-rules.png", "下载规则与实时预览"),
                        ("watch-folders.png", "监控文件夹")]:
        screenshot = (DIR.parent / "demo" / file).read_bytes()
        automation[title] = "data:image/png;base64," + base64.b64encode(screenshot).decode("ascii")
    web = {}
    for file, title in [("web-general.png", "Web 管理 · 基本与 HTTPS"),
                        ("web-security.png", "Web 管理 · 认证与安全")]:
        screenshot = (DIR.parent / "demo" / file).read_bytes()
        web[title] = "data:image/png;base64," + base64.b64encode(screenshot).decode("ascii")
    seeding = {}
    for file, title in [("seeding-settings.png", "可选的做种与上传设置")]:
        screenshot = (DIR.parent / "demo" / file).read_bytes()
        seeding[title] = "data:image/png;base64," + base64.b64encode(screenshot).decode("ascii")
    data = json.dumps(dict(stages=stages, rows=rows, header=header, notes=notes,
                           selection=selection, queue=queue, http=http, desktop=desktop,
                           network=network, automation=automation, web=web, seeding=seeding,
                           images=images, trace=transfer()),
                      ensure_ascii=False, separators=(",", ":")).replace("<", "\\u003c")
    html = (ROOT / "scripts/roadmap-template.html").read_text(encoding="utf8")
    validate(html.count("/*DATA*/{}") == 1, "Template marker changed")
    return html.replace("/*DATA*/{}", data).encode("utf8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true", help="Verify the generated page is current")
    check = parser.parse_args().check
    content = build()
    target = DIR / "index.html"
    if check:
        validate(target.read_bytes() == content, "Regenerate with python -B scripts/roadmap.py")
    else:
        target.write_bytes(content)
    print("Verified 258 unique records, 9 stages, 258 outcomes, 77 samples and 22 screenshots")
