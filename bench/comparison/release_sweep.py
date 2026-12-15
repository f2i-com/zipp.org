"""Compare published Windows CLIs and their matching WebAssembly downloads.

Use a separate output directory for each run. See bench/comparison/0.0.50.md.
"""
import argparse
import csv
import hashlib
import json
import math
import os
from collections import defaultdict
from pathlib import Path
import runpy
import shutil
import statistics
import subprocess
import sys
import tempfile

import run_native as native

ROOT = Path(__file__).resolve().parents[2]
BENCH = ROOT / "bench"
sys.path[:0] = [str(ROOT / "tools"), str(BENCH / "homepage")]
import bench_ts
import python_bench
from run import pin

NODE = shutil.which("node")
TOOLS = ROOT / "crates/zipp-wasm/tests/node"
FLAGS = ["--no-liftoff", "--wasm-num-compilation-tasks=1"]
RX = runpy.run_path(str(BENCH / "regex/run.py"))
MODES = ("size-pass", "compiler-modes", "error-modes", "json-modes",
         "promise-modes", "regex-modes", "sort-modes", "subclass-modes",
         "packed-tables", "unicode-string-properties")


def check(value, detail):
    if not value:
        raise ValueError(detail)


def digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def wasm(download, module, dest):
    suffix = "" if module == "full" else "-lite"
    files = list(download.glob(f"zipp-*-javascript{suffix}.wasm"))
    check(len(files) == 1, files)
    source = files[0]
    checksums = dict(line.split()[::-1] for line in (download / "SHA256SUMS").read_text().splitlines())
    check(digest(source) == checksums[source.name], source)
    subprocess.run([NODE, ROOT / "crates/zipp-wasm/embed-kit/package.mjs",
                    "extract", source, dest], check=True)
    # The Node diagnostics use require(). The published loader is an ES module.
    (dest / "zipp_wasm.js").rename(dest / "loader.mjs")
    (dest / "zipp_wasm.js").write_text(
        "const api = require('./loader.mjs');\n"
        "api.initSync({module: require('node:fs').readFileSync(__dirname + '/zipp_wasm_bg.wasm')});\n"
        "module.exports = api;\n", encoding="ascii")
    return str(dest)


def wasm_programs(group, packages, reps):
    variant = "javascript" if group == "full" else "lite"
    for tool in MODES:
        if tool == "packed-tables" and group == "lite":
            continue  # requires Temporal
        suite = f"wasm-{group}" if tool == "size-pass" else f"wasmX-{variant}-{tool}"
        script = TOOLS / f"bench-{tool}.cjs"
        for rep in range(reps):
            direction = -1 if rep % 4 in (1, 2) else 1
            paths = packages[::direction]
            raw = subprocess.check_output([NODE, *FLAGS, script, *paths], timeout=420)
            data = json.loads(raw)
            check(tool == "packed-tables" or data["packages"] == paths, tool)
            for case, row in data["cases"].items():
                times = [row["baseline_ms"], row["candidate_ms"]]
                if "samples_ms" in row:
                    check([statistics.median(x) for x in row["samples_ms"]] == times, case)
                if tool == "regex-modes":
                    times = [t / row["iterations"] for t in times]
                yield suite, case, rep, *times[::direction]
            print(suite, rep + 1, flush=True)


def regex(group, engines, reps):
    suite = "regex-" + group
    for i, name in enumerate(RX["cases"]()):
        path = str(BENCH / "regex" / (name + ".js"))
        reference = None
        for rep in range(reps):
            times = {}
            order = [0, 1] if (rep + i) % 2 == 0 else [1, 0]
            for index in ([-1] if rep == 0 else []) + order:
                spec = "node" if index == -1 else engines[index]
                cmd = RX["argv_for"](spec, path)
                if "--no-liftoff" in cmd:
                    cmd.insert(2, FLAGS[1])
                out = subprocess.check_output(cmd, cwd=BENCH / "regex", timeout=1200, text=True)
                label, ms, unit, result = out.strip().split(" ", 3)
                if reference is None:
                    reference = result
                check(label == name and unit == "ms" and result and result == reference, out)
                times[index] = float(ms)
            yield suite, name, rep, times[0], times[1]
        print(suite, name, flush=True)


def native_programs(group, clis, reps, tmp):
    inputs = []
    interp = group == "interp"
    if group in ("native", "interp", "expansion"):
        suites = ("expansion-s", "expansion-m", "expansion-l") if group == "expansion" else (
            "micro5", "real13", "hostile17")
        for suite in suites:
            code, _, size = suite.partition("-")
            workloads = native.source_workloads(code, (size or "m",))
            folder, _ = native.stage_inputs(workloads, tmp)
            for job in workloads:
                inputs.append((("interp-" if interp else "") + suite, job.name,
                               folder / native.staged_name(job)))
    else:
        bench_ts.generate_large(tmp / "large.ts", 1500)
        bench_ts.generate_large_erasable(tmp / "large-strip.ts", 1500)
        for suite, paths in [
            ("typescript", [*sorted((BENCH / "typescript").glob("*.ts")), *sorted(tmp.glob("*.ts"))]),
            ("startup", [BENCH / "empty.js"]),
            ("scope-phases", sorted((BENCH / "scope").glob("ta_phase*.js"))),
            ("scope", sorted((BENCH / "scope").glob("*.R*.js"))),
            ("root", sorted(BENCH.glob("*.js"))),
            ("long", sorted((BENCH / "long").glob("*.js"))),
        ]:
            for path in paths:
                if suite in ("long", "root") and path.stem not in ("fib", "loop", "array", "string", "object", "sort"):
                    continue
                if suite == "scope" and path.name.startswith("ta_phase"):
                    continue
                inputs.append((suite, path.stem if suite == "scope-phases" else suite + "/" + path.stem, path))
    env = dict(native.ZIPP_LANES["zipp-interp" if interp else "zipp-jit"]["environment"], ZIPP_CACHE_DIR="")
    for i, (suite, name, path) in enumerate(inputs):
        ts = path.suffix == ".ts"
        flags = ["--no-warnings"] if ts else []
        if ts and path.stem not in ("hello", "large-strip"):
            flags.append("--experimental-transform-types")
        engines = [native.Engine("zipp-" + str(j), (str(exe),) if ts else (str(exe), "js"),
                                 env, exe) for j, exe in enumerate(clis)]
        oracle = native.Engine("node", (NODE, *flags), {}, Path(NODE))

        def observe(engine):
            data = native.run_once(engine, path, timeout=300)
            check(native.healthy(data) and data["stdout_canonical_bytes"], (engine.name, name, data))
            result = data["stdout_canonical_sha256"]
            if suite == "scope-phases":
                head, detail = data["stdout"].splitlines()
                check(head.startswith("dot=") and detail.startswith("PHASES "), detail)
                result = head, [field.partition("=")[0] for field in detail.split()]
            return data["elapsed_s"] * 1000, result

        expected = observe(oracle)[1]
        for rep in range(reps):
            times = {}
            for j in ([0, 1] if (rep + i) % 2 == 0 else [1, 0]):
                times[j], result = observe(engines[j])
                check(result == expected, (name, result, expected))
            yield suite, name, rep, times[0], times[1]
        print(suite, name, flush=True)


def python_programs(group, clis, reps):
    py = python_bench
    os.environ["ZIPP_PLUGIN_STRICT"] = "1"
    if group == "python-nojit":
        os.environ["ZIPP_NOJIT"] = "1"
    env = py.child_environment()
    cases = py.discover(py.SUITE_DIR)
    engines = [py.Engine(key, "zipp", (str(cli), "py")) for key, cli in zip(["zipp", "zipp-b"], clis)]
    oracle = py.Engine("cpython", "cpython", (sys.executable,))
    for i, case in enumerate(cases):
        rows = []
        for rep in range(reps):
            times = {}
            for j in ([0, 1] if (rep + i) % 2 == 0 else [1, 0]):
                engine = engines[j]
                row = py.run_one(engine.argv(case.path.name), case.path.parent, env, py.DEFAULT_TIMEOUT_S)
                check(not row["error"] and len(row["work_times_s"]) == 1, (case.id, row))
                rows.append(dict(row, seq=len(rows), rep=rep, bench=case.id, engine=engine.name))
                times[j] = row["work_s"] * 1000
            yield group, case.id, rep, times[0], times[1]
        if not case.zipp_only:
            row = py.run_one(oracle.argv(case.path.name), case.path.parent, env, py.DEFAULT_TIMEOUT_S)
            rows.append(dict(row, seq=len(rows), rep=0, bench=case.id, engine=oracle.name))
        _, failures = py.validate([case], rows, cpython_enabled=True)
        check(not failures, failures)
        print(group, case.id, flush=True)


GROUPS = ["native", "interp", "expansion", "other", "python-jit", "python-nojit",
          "full", "lite", "regex-native", "regex-full", "regex-lite"]


def summarize(folders, out):
    """Pool complete paired runs, preserving the within-case order of each file."""
    samples = defaultdict(list)
    seen = set()
    for folder in folders:
        for f in sorted(folder.glob("*.csv")):
            if f.stem not in GROUPS:
                continue
            seen.add(f.stem)
            counts = defaultdict(int)
            with f.open(encoding="utf-8", newline="") as source:
                for row in csv.DictReader(source):
                    key = row["suite"], row["case"]
                    check(int(row["rep"]) == counts[key], (f, key))
                    counts[key] += 1
                    pair = float(row["previous_ms"]), float(row["current_ms"])
                    check(all(math.isfinite(ms) and ms > 0 for ms in pair), row)
                    samples[key].append(pair)
    check(seen == set(GROUPS), set(GROUPS) - seen)
    with Path(__file__).with_name("0.0.49-local.csv").open(encoding="utf-8", newline="") as f:
        required = {(r["suite"], r["case"]) for r in csv.DictReader(f)}
    check(set(samples) == required, set(samples) ^ required)
    check(len({len(v) for v in samples.values()}) == 1, "inconsistent pair counts")
    for key, pairs in samples.items():
        check(len(pairs) >= 2 and len(pairs) % 2 == 0, key)
    out.mkdir(parents=True, exist_ok=True)
    with (out / "pairs.csv").open("x", newline="", encoding="utf-8") as raw, \
            (out / "summary.csv").open("x", newline="", encoding="utf-8") as result:
        detail = csv.writer(raw, lineterminator="\n")
        summary = csv.writer(result, lineterminator="\n")
        detail.writerow(["suite", "case", "rep", "previous_ms", "current_ms"])
        summary.writerow(["suite", "case", "previous_ms", "current_ms", "time_change_pct", "losses", "pairs"])
        for key, pairs in sorted(samples.items()):
            for rep, pair in enumerate(pairs):
                detail.writerow([*key, rep, *pair])
            medians = [statistics.median(column) for column in zip(*pairs)]
            delta = statistics.median(100 * (b / a - 1) for a, b in pairs)
            summary.writerow([*key, *medians, f"{delta:.5f}", sum(b > a for a, b in pairs), len(pairs)])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("group", choices=[*GROUPS, "summarize"])
    parser.add_argument("--inputs", nargs="+", type=Path, help="folders of raw suite CSVs to summarize")
    parser.add_argument("--clis", nargs=2, type=Path, metavar=("OLD", "NEW"))
    parser.add_argument("--downloads", nargs=2, type=Path, metavar=("OLD", "NEW"))
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--mask", type=lambda value: int(value, 0))
    parser.add_argument("--reps", type=int, default=4)
    args = parser.parse_args()
    if args.group == "summarize":
        if not args.inputs:
            parser.error("summarize needs --inputs")
        return summarize(args.inputs, args.out)
    if not args.mask:
        parser.error("supply the CPU affinity with --mask")
    if args.reps < 2 or args.reps % 2:
        parser.error("use an even number of repetitions of at least 2")
    for key in list(os.environ):
        if key.startswith(("ZIPP_", "NODE_", "V8_")):
            os.environ.pop(key)
    os.environ["ZIPP_CACHE_DIR"] = ""
    pin(args.mask)
    group = args.group
    args.out.mkdir(parents=True, exist_ok=True)
    out = (args.out / (group + ".csv")).resolve()
    check(not out.exists(), out)
    with tempfile.TemporaryDirectory(dir=args.out.resolve()) as folder:
        tmp = Path(folder)
        variant = group.removeprefix("regex-")
        if variant in ("full", "lite"):
            check(args.downloads, "Need two release directories with Wasm files and SHA256SUMS")
            packages = [wasm(d, variant, tmp / str(i)) for i, d in enumerate(args.downloads)]
        else:
            check(args.clis, "Need two release CLIs")
            clis = [p.resolve(strict=True) for p in args.clis]
        if group.startswith("regex-"):
            paths = list(map(str, clis)) if variant == "native" else ["wasm:" + p for p in packages]
            rows = regex(variant, paths, args.reps)
        elif variant in ("full", "lite"):
            rows = wasm_programs(group, packages, args.reps)
        elif group.startswith("python"):
            rows = python_programs(group, clis, args.reps)
        else:
            rows = native_programs(group, clis, args.reps, tmp)
        with (tmp / out.name).open("w", encoding="utf-8", newline="") as f:
            writer = csv.writer(f)
            writer.writerow(["suite", "case", "rep", "previous_ms", "current_ms"])
            for row in rows:
                check(all(math.isfinite(ms) and ms > 0 for ms in row[-2:]), row)
                writer.writerow(row)
        (tmp / out.name).rename(out)


if __name__ == "__main__":
    main()
