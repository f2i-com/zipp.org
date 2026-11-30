#!/usr/bin/env python3
"""Unmodified npm applications under Node and ZIPP: first run, warm run, wall.

    cd bench/apps && npm ci
    python bench/apps/bench.py --zipp target/release/zipp.exe
    python bench/apps/bench.py --zipp head=old.exe --zipp new=new.exe --reps 9
    python bench/apps/bench.py --zipp target/release/zipp.exe --zipp-env nojit:ZIPP_NOJIT=1

Every observation is a fresh process running one cold iteration of the
workload, then `--iters` warm ones. Engines alternate order across repetitions.
With three or more engines, each pair of repetitions also rotates the starting
engine so every build runs in each position. Reported per application and engine, as
medians over the repetitions:

    first   the cold run, as the program timed it (module loading excluded)
    warm    the median warm iteration
    wall    the whole process, as this script timed it

and each as a ratio to Node's. Output disagreement or a failed observation
stops the benchmark.

Node is given a whole 8-core die (`--mask`, default 0xFFFF), not one core: its
compiler and collector run on helper threads, and one core triples its first
run. ZIPP runs on one thread either way. The code cache is off for ZIPP
(`ZIPP_CACHE_DIR` empty) so a first run is a first run.
"""
import argparse
import hashlib
import json
import os
import shutil
import statistics
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KINDS = ["linkedom", "defuddle", "webforai"]

if os.name == "nt":
    import ctypes

    set_affinity = ctypes.WinDLL("kernel32", use_last_error=True).SetProcessAffinityMask
    set_affinity.argtypes = (ctypes.c_void_p, ctypes.c_size_t)


def binary_hash(executable):
    digest = hashlib.sha256()
    with open(executable, "rb") as binary:
        for block in iter(lambda: binary.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def engine_order(engines, rep):
    start = (rep // 2) % len(engines) if len(engines) > 2 else 0
    order = engines[start:] + engines[:start]
    return order if rep % 2 == 0 else reversed(order)


def pin(process, mask):
    """Hold a child to `mask`'s logical processors (Windows; elsewhere use taskset)."""
    if os.name != "nt" or not mask:
        return
    if not set_affinity(int(process._handle), mask):
        raise ctypes.WinError(ctypes.get_last_error())


def observe(cmd, env, mask, context):
    start = time.perf_counter()
    process = subprocess.Popen(cmd, cwd=HERE, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        pin(process, mask)
    except OSError as error:
        process.kill()
        process.communicate()
        sys.exit(f"{context}: could not apply CPU affinity mask {mask:#x}: {error}")
    out, err = process.communicate()
    wall = (time.perf_counter() - start) * 1000.0
    line = next((line for line in reversed(out.split(b"\n")) if line.startswith(b"{")), None)
    if process.returncode != 0 or line is None:
        tail = (err or out).decode("utf-8", "replace").strip().replace("\n", " ")
        sys.exit(f"{context}: process exited with {process.returncode}, no usable result. {tail[-200:]}")
    try:
        return json.loads(line.decode("utf-8")), wall
    except ValueError as error:
        sys.exit(f"{context}: invalid UTF-8 JSON result: {error}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--zipp", action="append", default=[], metavar="[LABEL=]EXE",
                        help="a ZIPP binary to measure (repeatable)")
    parser.add_argument("--zipp-env", action="append", default=[], metavar="LABEL:KEY=VALUE[,KEY=VALUE]",
                        help="the first --zipp binary again under these settings (repeatable)")
    parser.add_argument("--node", default="node")
    parser.add_argument("--node-jitless", action="store_true",
                        help="also run Node.js with --jitless (V8 interpreter) as `node-jitless`")
    parser.add_argument("--four-way", action="store_true",
                        help="run 4-way matrix: node, node-jitless, zipp, and zipp-nojit (ZIPP_NOJIT=1) and print R_I, S_J, R_F ratios")
    parser.add_argument("--kinds", default=",".join(KINDS))
    parser.add_argument("--reps", type=int, default=7)
    parser.add_argument("--iters", type=int, default=15)
    parser.add_argument("--imports", choices=("all", "app"), default="all",
                        help="load all benchmark packages (historical default) or just the chosen app's imports")
    parser.add_argument("--verify-output", action="store_true",
                        help="compare complete output with Node in separate untimed processes before measurement")
    parser.add_argument("--mask", type=lambda s: int(s, 0), default=0xFFFF,
                        help="processor affinity mask for every child, 0 for none (default 0xFFFF)")
    parser.add_argument("--json", help="write every observation here")
    args = parser.parse_args()
    if not os.path.isdir(os.path.join(HERE, "node_modules")):
        sys.exit("bench/apps/node_modules is missing: run `npm ci` in bench/apps first")
    if not args.zipp:
        sys.exit("give at least one --zipp binary")
    if args.reps < 1 or args.iters < 1:
        parser.error("--reps and --iters must be positive")
    if args.mask < 0 or (os.name == "nt" and args.mask.bit_length() > 8 * ctypes.sizeof(ctypes.c_size_t)):
        parser.error("--mask must be a nonnegative processor affinity mask supported by this system")
    kinds = args.kinds.split(",")
    if any(kind not in KINDS for kind in kinds) or len(kinds) != len(set(kinds)):
        parser.error("--kinds must name distinct workloads from " + ",".join(KINDS))

    base_env = dict(os.environ, ZIPP_CACHE_DIR="")
    node_exe = shutil.which(args.node)
    if node_exe is None:
        parser.error(f"Node executable could not be located: {args.node}")
    engines = [("node", [os.path.abspath(node_exe)], base_env)]
    if args.node_jitless or args.four_way:
        engines.append(("node-jitless", [os.path.abspath(node_exe), "--jitless"], base_env))
    first_exe = None
    first_zipp_label = None
    for spec in args.zipp:
        label, _, exe = spec.rpartition("=")
        exe = os.path.abspath(exe)
        lbl = label or "zipp"
        first_exe = first_exe or exe
        first_zipp_label = first_zipp_label or lbl
        engines.append((lbl, [exe, "run"], base_env))
    for spec in args.zipp_env:
        label, _, settings = spec.partition(":")
        env = dict(item.split("=", 1) for item in settings.split(",") if item)
        engines.append((label, [first_exe, "run"], {**base_env, **env}))
    if args.four_way and not any(lbl == "zipp-nojit" for lbl, _, _ in engines):
        engines.append((
            "zipp-nojit",
            [first_exe, "run"],
            {**base_env, "ZIPP_NOJIT": "1"},
        ))
    labels = [label for label, _, _ in engines]
    if not all(labels) or len(labels) != len(set(labels)):
        parser.error("give each engine a unique, nonempty label (node/node-jitless are reserved)")

    if args.json:
        paths = {label: cmd[0] for label, cmd, _ in engines}
        if not all(os.path.isfile(path) for path in paths.values()):
            parser.error("an engine executable could not be located")
        hashes = {path: binary_hash(path) for path in set(paths.values())}

    rows = {}
    raw = []
    for kind in kinds:
        entry = ["run.mjs", kind] if args.imports == "all" else [f"run-{kind}.mjs"]
        if args.verify_output:
            for label, cmd, env in engines:
                context = f"{kind}/{label} output verification"
                line, _ = observe(cmd + entry + ["--output"], env, args.mask, context)
                output = line.get("output")
                if not isinstance(output, str):
                    sys.exit(f"{context}: missing output string")
                if label == "node":
                    full_reference = output
                elif output != full_reference:
                    sys.exit(f"{context}: complete output differs from Node")

        for rep in range(args.reps):
            for label, cmd, env in engine_order(engines, rep):
                context = f"{kind}/{label} repetition {rep + 1}"
                line, wall = observe(cmd + entry + [str(args.iters)], env, args.mask, context)
                shown = (line["outLen"], line["head"], line["tail"])
                if rep == 0 and label == "node":
                    reference = shown
                elif shown != reference:
                    sys.exit(f"{context}: output signature differs from the first Node observation")
                row = rows.setdefault((kind, label), {"first": [], "warm": [], "wall": []})
                row["first"].append(line["firstMs"])
                row["warm"].append(statistics.median(line["warm"]))
                row["wall"].append(wall)
                raw.append({"kind": kind, "engine": label, "rep": rep, "wall_ms": wall, **line})

    median = statistics.median
    print(f"reps={args.reps} iters={args.iters} mask={args.mask:#x} imports={args.imports} "
          f"verify_output={args.verify_output}  (ms; ratios are engine / node)")
    print(f"{'app':10} {'engine':14} {'first':>9} {'warm':>9} {'wall':>9}   {'first/n':>8} {'warm/n':>8} {'wall/n':>8}")
    for kind in kinds:
        node = rows[(kind, "node")]
        for label, _, _ in engines:
            row = rows[(kind, label)]
            first, warm, wall = median(row["first"]), median(row["warm"]), median(row["wall"])
            ratios = (f"{first / median(node['first']):8.2f} {warm / median(node['warm']):8.2f} "
                      f"{wall / median(node['wall']):8.2f}")
            print(f"{kind:10} {label:14} {first:9.2f} {warm:9.2f} {wall:9.1f}   {ratios}")

    four_way = None
    nojit_label = next((lbl for lbl in labels if lbl in ("zipp-nojit", "nojit")), None)
    if "node-jitless" in labels and nojit_label and first_zipp_label:
        four_way = {}
        print("\n4-way decomposition (R_I = zipp_interp/node_jitless [<1 beats V8], "
              "S_J = zipp_interp/zipp_jit, R_F = zipp_jit/node, S_V8 = node_jitless/node)")
        print(f"{'app':10} {'metric':7} {'R_I':>8} {'S_J':>8} {'R_F':>8} {'S_V8':>8}")
        for kind in kinds:
            four_way[kind] = {}
            for metric in ("warm", "first", "wall"):
                t_node = median(rows[(kind, "node")][metric])
                t_njit = median(rows[(kind, "node-jitless")][metric])
                t_zjit = median(rows[(kind, first_zipp_label)][metric])
                t_zint = median(rows[(kind, nojit_label)][metric])
                r_i = t_zint / t_njit
                s_j = t_zint / t_zjit
                r_f = t_zjit / t_node
                s_v8 = t_njit / t_node
                four_way[kind][metric] = {
                    "R_I": round(r_i, 4),
                    "S_J": round(s_j, 4),
                    "R_F": round(r_f, 4),
                    "S_V8": round(s_v8, 4),
                }
                print(f"{kind:10} {metric:7} {r_i:8.2f} {s_j:8.2f} {r_f:8.2f} {s_v8:8.2f}")

    if args.json:
        for path, digest in hashes.items():
            if binary_hash(path) != digest:
                sys.exit(f"engine executable changed during measurement: {path}")
        payload = {"reps": args.reps, "iters": args.iters, "mask": args.mask, "imports": args.imports,
                   "verify_output": args.verify_output,
                   "engine_sha256": {label: hashes[path] for label, path in paths.items()},
                   "observations": raw}
        if four_way is not None:
            payload["four_way_ratios"] = four_way
        with open(args.json, "w", encoding="utf-8") as out:
            json.dump(payload, out, indent=1)


if __name__ == "__main__":
    main()
