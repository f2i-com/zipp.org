"""Compare Windows x64 binaries on the same scripts. See README.md."""
import argparse
import ctypes
import datetime
import hashlib
from itertools import permutations
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
SUITES = {
    "javascript": ("bench/real/*.js", ["zipp", "node", "bun", "deno", "quickjs"]),
    "php": ("bench/homepage/php/*.php", ["zipp", "php"]),
    "python": ("tools/python_bench/*/*.py", ["zipp", "cpython"]),
}
FLAGS = {"deno": ["run"], "php": ["-n"]}
ZIPP_FLAGS = {"javascript": [], "php": ["php"], "python": ["py"]}
ZIPP_BINARIES = {"zipp", "published", "previous"}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def pin(mask):
    # Windows children inherit the parent's affinity from the moment of launch.
    k = ctypes.WinDLL("kernel32", use_last_error=True)
    k.GetCurrentProcess.restype = ctypes.c_void_p
    k.SetProcessAffinityMask.argtypes = (ctypes.c_void_p, ctypes.c_size_t)
    if not k.SetProcessAffinityMask(k.GetCurrentProcess(), mask):
        raise ctypes.WinError(ctypes.get_last_error())


def binary(name, args):
    if name == "previous" and args.baseline:
        return args.baseline.resolve(), "-V"
    if name in ZIPP_BINARIES:
        return getattr(args, name).resolve(), "-V"
    if name == "quickjs":
        return args.quickjs.resolve(), "-h"
    if name == "cpython":
        return args.cpython.resolve(), "-V"
    if name == "bun":
        # Bypass npm's shell wrapper for the timed runs.
        path = subprocess.check_output([shutil.which("bun"), "-e", "console.log(process.execPath)"], text=True)
        return Path(path.strip()), "--version"
    return Path(shutil.which(name + ".exe")), "--version"


def observe(cmd, env, timed):
    start = time.perf_counter_ns()
    proc = subprocess.run(cmd, cwd=ROOT, env=env, capture_output=True, timeout=90, check=True)
    wall = (time.perf_counter_ns() - start) / 1e6
    err = proc.stderr.strip()
    match = re.fullmatch(rb"@bench-time ([0-9]+\.[0-9]+)", err)
    if (timed and not match) or (not timed and err) or not proc.stdout.strip():
        raise ValueError(f"Unexpected output for {cmd}: {proc.stdout!r} {err!r}")
    work = float(match[1]) * 1000 if match else None
    if timed and not 0 < work <= wall:
        raise ValueError(f"Invalid work time {work} for {cmd}")
    return proc.stdout.replace(b"\r\n", b"\n"), wall, work


def capture(args):
    suite = args.suite
    pattern, engines = SUITES[suite]
    scripts = [p for p in sorted(ROOT.glob(pattern)) if not p.name.startswith("torch_")]
    timed = suite != "javascript"
    reps = 5 if not timed else 6
    if (args.published or args.previous) and not timed:
        raise ValueError("--published and --previous require a Python or PHP suite")
    if args.baseline:
        targets = {name: name for name in engines}
        targets["previous"] = "previous"
        engines = list(targets)
        if timed:
            orders = list(permutations(engines))
            reps = 2 * len(orders)
        else:
            orders = [engines[i:] + engines[:i] for i in range(len(engines))]
            reps = len(orders)
    elif args.previous:
        # Development comparisons use both launch directions for each starting engine.
        targets = {"local": "zipp", "previous": "previous", "native": engines[1]}
        engines = list(targets)
        orders = list(permutations(engines))
        reps = 2 * len(orders)
    else:
        if args.published:
            engines = [*engines, "published"]
        targets = {name: name for name in engines}
        orders = [engines[i:] + engines[:i] for i in range(len(engines))]
    env = {k: v for k, v in os.environ.items() if not k.startswith(("ZIPP_", "NODE_", "DENO_", "BUN_", "PYTHON"))}
    env.update(ZIPP_CACHE_DIR="", DENO_NO_UPDATE_CHECK="1", PYTHONDONTWRITEBYTECODE="1")
    pin(args.mask)
    commands = {}
    versions = {}
    plugins = {}
    for name, target in targets.items():
        exe, flag = binary(target, args)
        flags = ZIPP_FLAGS[suite] if target in ZIPP_BINARIES else FLAGS.get(target, [])
        # Bellard QuickJS prints the version as part of help, then exits with 1.
        probe = subprocess.run([exe, *flags, flag] if target == "php" else [exe, flag],
                               env=env, text=True, capture_output=True)
        if target != "quickjs" or not probe.stdout.startswith("QuickJS version "):
            probe.check_returncode()
        line = probe.stdout.splitlines()[0]
        versions[name] = {"version": line, "args": flags, "sha256": digest(exe)}
        commands[name] = [exe, *flags]
        if timed and target in ZIPP_BINARIES:
            dll = exe.parent / "plugins" / f"zipp_lang_{suite}.dll"
            versions[name]["plugin"] = {dll.name: digest(dll)}
            plugins[name] = dll
    rows = {}
    references = {}
    for script in scripts:
        rows[script] = {"path": script.relative_to(ROOT).as_posix(), "sha256": digest(script),
                        "wallMs": {e: [] for e in engines}}
        if timed:
            rows[script]["workMs"] = {e: [] for e in engines}
    started = datetime.datetime.now().astimezone()
    for rep in range(reps):
        for i, script in enumerate(scripts):
            row = rows[script]
            for name in orders[(rep + i) % len(orders)]:
                try:
                    out, wall, work = observe([*commands[name], row["path"]], env, timed)
                except subprocess.CalledProcessError as error:
                    raise RuntimeError(f"{error.cmd}: {error.stderr!r}") from error
                if references.setdefault(script, out) != out:
                    raise ValueError(f"Output mismatch {script} {name}: {out!r} vs {references[script]!r}")
                row["stdoutSha256"] = hashlib.sha256(out).hexdigest()
                row["wallMs"][name].append(round(wall, 6))
                if timed:
                    row["workMs"][name].append(round(work, 6))
            print(rep + 1, script.stem, *[round(row["wallMs"][e][-1], 1) for e in engines], flush=True)
    for name in commands:
        if digest(commands[name][0]) != versions[name]["sha256"]:
            raise ValueError(f"Executable changed: {name}")
    for name, dll in plugins.items():
        if digest(dll) != versions[name]["plugin"][dll.name]:
            raise ValueError(f"Plugin changed: {name} {dll.name}")
    for script, row in rows.items():
        if digest(script) != row["sha256"]:
            raise ValueError(f"Script changed: {script}")
    result = {"suite": suite, "started": started.isoformat(timespec="seconds"), "mask": hex(args.mask),
              "reps": reps, "engines": versions, "rows": list(rows.values())}
    args.out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8", newline="\n")


def startup(args):
    """Use a dedicated folder so the Python project contains only the test script."""
    if not args.baseline:
        raise ValueError("startup needs --baseline")
    pin(args.mask)
    env = {k: v for k, v in os.environ.items() if not k.startswith(("ZIPP_", "PYTHON"))}
    env.update(ZIPP_CACHE_DIR="", PYTHONDONTWRITEBYTECODE="1")
    results = {}
    for suite, reference, source, suffix in [
        ("php", "php", '<?php echo "ok", PHP_EOL;', ".php"),
        ("python", "cpython", 'print("ok")', ".py"),
    ]:
        with tempfile.TemporaryDirectory() as directory:
            script = Path(directory) / ("startup" + suffix)
            script.write_text(source + "\n", encoding="utf-8", newline="\n")
            commands, versions, clocks = {}, {}, {}
            for name, target in [("zipp", "zipp"), ("previous", "previous"), ("native", reference)]:
                exe, flag = binary(target, args)
                flags = FLAGS.get(target, []) if name == "native" else ZIPP_FLAGS[suite]
                probe = [exe, *flags, flag] if target == "php" else [exe, flag]
                line = subprocess.check_output(probe, env=env, text=True).splitlines()[0]
                versions[name] = {"version": line, "args": flags, "sha256": digest(exe)}
                if name != "native":
                    dll = exe.parent / "plugins" / f"zipp_lang_{suite}.dll"
                    versions[name]["plugin"] = {dll.name: digest(dll)}
                commands[name] = [exe, *flags, script]
                clocks[name] = []
            orders = list(permutations(commands)) * 6
            started = datetime.datetime.now().astimezone().isoformat(timespec="seconds")
            for order in orders:
                for name in order:
                    output, wall, _ = observe(commands[name], env, False)
                    if output != b"ok\n":
                        raise ValueError(f"Unexpected startup output for {name}: {output!r}")
                    clocks[name].append(round(wall, 6))
            results[suite] = {"source": source, "engines": versions, "wallMs": clocks,
                              "reps": len(orders), "started": started, "mask": hex(args.mask)}
    args.out.write_text(json.dumps(results, indent=2) + "\n", encoding="utf-8", newline="\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("suite", choices=[*SUITES, "startup"])
    parser.add_argument("--zipp", required=True, type=Path)
    compare = parser.add_mutually_exclusive_group()
    compare.add_argument("--baseline", type=Path, help="earlier published CLI and plugins, measured in the same run")
    compare.add_argument("--published", type=Path, help="also run a released CLI and matching plugins for PHP or Python")
    compare.add_argument("--previous", type=Path, help="compare two development CLIs with PHP or Python over 12 rounds")
    parser.add_argument("--quickjs", type=Path, default=Path("qjs.exe"))
    parser.add_argument("--cpython", type=Path, default=Path(sys.base_prefix) / "python.exe")
    parser.add_argument("--mask", type=lambda value: int(value, 0), default=0xff)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    if args.suite == "startup":
        startup(args)
    else:
        capture(args)
