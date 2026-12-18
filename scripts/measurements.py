"""Validate three 1 Hz desktop runs per scenario and export the measurement table."""
import argparse
import csv
import hashlib
import io
import json
from pathlib import Path


def records(path):
    return [json.loads(line) for line in path.read_text(encoding="utf8").splitlines() if line.strip()]


def require(passed, reason):
    if not passed:
        raise ValueError(reason)


def main():
    p = argparse.ArgumentParser()
    p.add_argument("bin", type=Path)
    p.add_argument("prefix", type=Path, help="e.g. target/steady for steady-{main,tray,single}.log and .jsonl")
    p.add_argument("--out", type=Path, default=Path("doc/v1/measurements.csv"))
    args = p.parse_args()
    binary = hashlib.sha256((args.bin / "ofdown.exe").read_bytes()).hexdigest()
    buffer = io.StringIO()
    writer = csv.writer(buffer, lineterminator="\n")
    writer.writerow(["phase", "run", "elapsed_seconds", "cpu_seconds", "working_set_MB", "private_MB"])
    for phase in ["main", "tray", "single"]:
        stem = str(args.prefix) + "-" + phase
        options, *summary = records(Path(stem + ".log"))
        data = records(Path(stem + ".jsonl"))
        require(options["exe_sha256"] == binary and options["phase"] == phase, stem + " unexpected executable")
        require((options["seconds"], options["warm"], options["history"], options["rounds"]) ==
                (300, 60, 1000, 3), stem + " unexpected parameters")
        require(len(data) == 900 and len(summary) == 3, stem + " incomplete trial")
        for trial in range(1, 4):
            chunk = data[300*(trial-1):300*trial]
            for n, item in enumerate(chunk, 1):
                require(item["phase"] == phase and item["run"] == trial, stem + " scenario mismatch")
                require(abs(item["elapsed_s"]-n) < 1, stem + " sampling interval")
                writer.writerow([phase, trial, item["elapsed_s"], item["cpu_s"], *item["MB"]])
            p95 = [sorted(col)[284] for col in zip(*(item["MB"] for item in chunk))]
            peak = [max(col) for col in zip(*(item["MB"] for item in chunk))]
            stats = summary[trial-1]
            require(stats["round"] == trial and stats["p95_MB"] == p95 and stats["peak_MB"] == peak,
                    stem + " statistics mismatch")
            print(phase, trial, "P95", p95, "peak", peak)
    args.out.write_text(buffer.getvalue(), encoding="ascii", newline="\n")
    print("Verified 2700 samples for", binary)


if __name__ == "__main__":
    main()
