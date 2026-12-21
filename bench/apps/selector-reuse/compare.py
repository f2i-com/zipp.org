"""Compare stock, parsed and compiled modes in fresh processes on both runtimes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile

from prepare import HERE, MODES, check_install, install


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(cmd, cwd, script, *args):
    raw = subprocess.check_output(
        [*cmd, script, *args], cwd=cwd, env=dict(os.environ, ZIPP_CACHE_DIR=""), timeout=120
    )
    return [json.loads(line) for line in raw.splitlines()]


def verify(paths, engines, audit=False):
    for mode, path in paths.items():
        shutil.copyfile(HERE / "check.mjs", path / "check.mjs")
        inspect_cache = audit and mode != "stock"
        if inspect_cache:
            shutil.copyfile(HERE / "check-cache.mjs", path / "check-cache.mjs")
            (path / "stats.mjs").write_text(
                "import { counts } from './node_modules/linkedom/esm/shared/matches.js';\n"
                "await import('./run.mjs');\nconsole.log(JSON.stringify(counts));\n", encoding="utf-8"
            )
        for engine, cmd in engines.items():
            cases = run(cmd, path, "check.mjs")
            if inspect_cache:
                [checks] = run(cmd, path, "check-cache.mjs", mode)
                [answer, counts] = run(cmd, path, "stats.mjs", "defuddle", "--output")
                if not checks["hits"] or not counts["hits"]:
                    raise ValueError(f"No reuse in {mode} on {engine}")
                print(f"{engine} {mode} on Defuddle {counts}", flush=True)
            else:
                [answer] = run(cmd, path, "run.mjs", "defuddle", "--output")
            if (mode, engine) == ("stock", "node"):
                reference, markdown = cases, answer["output"]
            if not cases or cases != reference or not markdown or answer["output"] != markdown:
                raise ValueError(f"Output mismatch in {mode} on {engine}")
    print(f"Checked {len(reference)} DOM cases and full Markdown against stock Node.", flush=True)
    return markdown


def compare(paths, engines, reps, iters):
    executables = {k: cmd[0] for k, cmd in engines.items()}
    hashes = {k: digest(v) for k, v in executables.items()}
    markdown = verify(paths, engines)
    jobs = [(mode, engine) for mode in paths for engine in engines]
    rows = []
    for rep in range(reps):
        start = (rep // 2) % len(jobs)
        order = jobs[start:] + jobs[:start]
        if rep % 2:
            order.reverse()
        block = {}
        for mode, engine in order:
            [row] = run(engines[engine], paths[mode], "run.mjs", "defuddle", str(iters))
            if (len(row["warm"]) != iters or min(row["warm"]) <= 0 or
                    row["outLen"] != len(markdown) or not markdown.startswith(row["head"]) or
                    not markdown.endswith(row["tail"])):
                raise ValueError(f"Unexpected benchmark result in {mode} on {engine}")
            block[f"{engine}-{mode}"] = {"first": row["firstMs"], "warm": row["warm"]}
        rows.append(block)
        print(f"Completed block {rep + 1}/{reps}", flush=True)
    if hashes != {k: digest(v) for k, v in executables.items()}:
        raise RuntimeError("An executable changed during measurement")

    median = statistics.median
    warm = {k: [median(b[k]["warm"]) for b in rows] for k in rows[0]}
    print("Runtime  Mode      Warm ms   Paired time vs stock")
    for mode, engine in jobs:
        times = warm[f"{engine}-{mode}"]
        baseline = warm[f"{engine}-stock"]
        ratio = median(a / b for a, b in zip(times, baseline))
        print(f"{engine:8} {mode:9} {median(times):7.3f}   {ratio - 1:+.2%}")
    return {"executables": hashes, "markdown_sha256": hashlib.sha256(markdown.encode()).hexdigest(),
            "reps": reps, "iters": iters, "blocks": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--zipp", required=True, type=Path)
    parser.add_argument("--node", default="node")
    parser.add_argument("--reps", type=int, default=12, help="Use multiples of 12 for balanced ordering")
    parser.add_argument("--iters", type=int, default=48)
    parser.add_argument("--json", type=Path)
    parser.add_argument("--check", action="store_true", help="Only compare DOM cases and Markdown")
    args = parser.parse_args()
    node = shutil.which(args.node)
    if not node or not args.zipp.is_file() or min(args.iters, args.reps) <= 0:
        parser.error("Provide working executables and positive iteration counts")
    engines = {"node": [Path(node).resolve()], "zipp": [args.zipp.resolve(), "run"]}
    source = check_install()
    with tempfile.TemporaryDirectory() as tmp:
        paths = {mode: Path(tmp) / mode for mode in MODES}
        for mode, path in paths.items():
            install(path, mode, source, stats=args.check)
        if args.check:
            verify(paths, engines, audit=True)
            return
        result = compare(paths, engines, args.reps, args.iters)
        if args.json:
            args.json.write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
