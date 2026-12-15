"""Compare identical standalone Rust programs in ZIPP and an optimised rustc build."""

import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import re
from statistics import geometric_mean, median
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
CASES = {
    "startup": None,
    "recurrence": 1_000_000,
    "fibonacci": 30,
    "mandelbrot": 120,
    "vectors": 100_000,
    "sieve": 50_000,
    "histogram": 30_000,
    "words": 1_500,
    "queue": 30_000,
}
RUST_FLAGS = ["--edition=2021", "-C", "opt-level=3"]


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def plugin_for(cli):
    name = "zipp_lang_rust.dll" if sys.platform == "win32" else (
        "libzipp_lang_rust.dylib" if sys.platform == "darwin" else "libzipp_lang_rust.so")
    return cli.parent / "plugins" / name


def run(cmd, env, timed, flags):
    start = time.perf_counter_ns()
    result = subprocess.run(cmd, cwd=ROOT, capture_output=True, env=env, timeout=90, creationflags=flags)
    wall = time.perf_counter_ns() - start
    output = result.stdout.replace(b"\r\n", b"\n")
    clock = re.fullmatch(rb"@bench-ns ([0-9]+)", result.stderr.strip())
    valid_stderr = clock is not None if timed else not result.stderr
    if result.returncode or not output.strip() or not valid_stderr:
        raise RuntimeError(f"{cmd}: {result.returncode}, {output!r}, {result.stderr!r}")
    work = int(clock[1]) if timed else None
    if timed and not 0 < work <= wall:
        raise ValueError(f"Invalid clock for {cmd}: {work} ns in {wall} ns")
    return output, work, wall


def capture(args, tmp):
    # Limit scheduling jitter under load. Apply the same class to all
    # benchmark children, leaving the compiler and other processes alone.
    flags = 0
    if args.above_normal:
        if sys.platform != "win32":
            raise ValueError("--above-normal requires Windows")
        flags = subprocess.ABOVE_NORMAL_PRIORITY_CLASS
    if args.mask:
        if sys.platform != "win32":
            raise ValueError("--mask is for Windows. On Linux run via taskset.")
        sys.path.insert(0, str(ROOT / "bench/homepage"))
        from run import pin
        pin(args.mask)

    env = {k: v for k, v in os.environ.items() if not k.startswith("ZIPP_")}
    env["ZIPP_CACHE_DIR"] = ""
    rustc = subprocess.check_output([args.rustc, "-vV"], text=True)
    engines = {"native": {"version": rustc.splitlines()[0], "flags": RUST_FLAGS}}
    paths = {}
    for item in args.zipp:
        name, sep, path = item.partition("=")
        if not sep or not re.fullmatch("[a-z][a-z0-9_-]*", name) or name in engines:
            raise ValueError("Use a unique --zipp name=path for each build. 'native' is reserved.")
        cli = Path(path).resolve(strict=True)
        plugin = plugin_for(cli)
        paths[name] = cli
        engines[name] = {
            "version": subprocess.check_output([cli, "-V"], env=env, text=True).strip(),
            "sha256": digest(cli), "pluginSha256": digest(plugin), "pluginBytes": plugin.stat().st_size,
        }
    names = list(engines)
    if args.reps < len(names) or args.reps % len(names):
        raise ValueError(f"--reps must be a positive multiple of {len(names)} for balanced launch order")
    rows = []
    commands = {}
    for case, size in CASES.items():
        script = Path(f"bench/rust/{case}.rs")
        binary = tmp / (case + (".exe" if os.name == "nt" else ""))
        cmd = [args.rustc, *RUST_FLAGS, script, "-o", binary]
        start = time.perf_counter_ns()
        subprocess.run(cmd, cwd=ROOT, env=env, check=True, timeout=120)
        compile_ms = (time.perf_counter_ns() - start) / 1e6
        commands[case] = {"native": [binary], **{k: [v, "rs", script] for k, v in paths.items()}}
        rows.append({"id": case, "path": script.as_posix(), "size": size,
                     "sha256": digest(ROOT / script), "nativeSha256": digest(binary),
                     "compileMs": compile_ms, "wallMs": {k: [] for k in names},
                     "workMs": {k: [] for k in names} if size else None})

    # Use runtime arguments so the native compiler cannot fold the input.
    # Check a second input first, also giving every executable one untimed launch.
    for row in rows:
        size = row["size"]
        small = [] if size is None else [str(size // 2 + 1)]
        checks = {name: run(cmd + small, env, bool(size), flags)[0] for name, cmd in commands[row["id"]].items()}
        if len(set(checks.values())) != 1:
            raise ValueError(f"{row['id']} verification: {checks!r}")
    started = datetime.datetime.now().astimezone().isoformat(timespec="seconds")
    for rep in range(args.reps):
        for i, row in enumerate(rows):
            size = row["size"]
            arg = [] if size is None else [str(size)]
            start = (i + rep) % len(names)
            for name in names[start:] + names[:start]:
                output, work, wall = run(commands[row["id"]][name] + arg, env, bool(size), flags)
                text = output.decode()
                if row.setdefault("output", text) != text:
                    raise ValueError(f"{row['id']} output mismatch for {name}: {output!r} vs {row['output']!r}")
                row["wallMs"][name].append(wall / 1e6)
                if work is not None:
                    row["workMs"][name].append(work / 1e6)
        print(f"Completed round {rep + 1}/{args.reps}", flush=True)
    for name, cli in paths.items():
        if digest(cli) != engines[name]["sha256"] or digest(plugin_for(cli)) != engines[name]["pluginSha256"]:
            raise ValueError(f"{name} changed during benchmark")
    for row in rows:
        if digest(ROOT / row["path"]) != row["sha256"]:
            raise ValueError(f"{row['path']} changed during benchmark")
    return {"started": started, "os": platform.system(), "arch": platform.machine(),
            "mask": hex(args.mask) if args.mask else None, "reps": args.reps,
            "priority": "above-normal" if args.above_normal else "default",
            "engines": engines, "rustc": rustc, "rows": rows}


def report(data):
    names = list(data["engines"])
    for metric in ("workMs", "wallMs"):
        print(f"\n{metric:14}" + "".join(f"{name:>13}" for name in names))
        rows = [row for row in data["rows"] if row[metric] is not None]
        for row in rows:
            print(f"{row['id']:14}" + "".join(f"{median(row[metric][k]):13.4f}" for k in names))
        for name in names[1:]:
            ratios = [median(row[metric][name]) / median(row[metric]["native"]) for row in rows if row["size"]]
            print(f"{name} / native elapsed time, excluding startup-only: {geometric_mean(ratios):.2f}x")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zipp", action="append", required=True, metavar="NAME=PATH")
    parser.add_argument("--rustc", default="rustc")
    parser.add_argument("--reps", type=int, default=12)
    parser.add_argument("--above-normal", action="store_true",
                        help="use Windows Above Normal priority for every timed and verification child")
    parser.add_argument("--mask", type=lambda s: int(s, 0), default=0)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.out.parent.resolve()) as directory:
        data = capture(args, Path(directory))
    args.out.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8", newline="\n")
    report(data)
