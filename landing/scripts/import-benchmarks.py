#!/usr/bin/env python3
"""Turn the release and development benchmark captures into the landing page's data.

    python landing/scripts/import-benchmarks.py [--check]

Reads the capture artifacts committed under bench/ (paths in CAPTURES below)
and writes landing/src/benchmark-data.json for the site. The latest release
section computes app medians from the shipped binaries' timings and counts
faster and slower cases in the separate local review. Historical captures
retain their original version labels. For the equal-row all-30 point
estimates we use exp((13 ln G13 + 17 ln G17) / 30), as docs/PERFORMANCE.md
defines them. The Bun and Deno geomeans of the normal suite come from
tools/bench.py's own functions replaying the saved observations, the report's
own baseline being Node. With --check, nothing is written and the exit status says whether
the committed file is current.
"""
from __future__ import annotations

import csv
import hashlib
import importlib.util
import json
import math
import re
import sys
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "landing/src/benchmark-data.json"

CAPTURES = {
    "jit_normal": "bench/real13_0cd3eab8_pgo_2026-11-24.json",
    "jit_hostile": "bench/hostile/head_clean_0cd3eab8_pgo_2026-11-24.json",
    "interp_normal": "bench/comparison/interp_real13_0cd3eab8_2026-11-24.json",
    "interp_hostile": "bench/comparison/interp_hostile17_0cd3eab8_2026-11-24.json",
    "release_normal": "bench/comparison/release_real13_0cd3eab8_2026-11-24.json",
    "pgo_ab": "bench/comparison/pgo_ab_real13_0cd3eab8_0cd3eab8_2026-11-24.json",
    "python_jit": "bench/python/cpython_0cd3eab8_2026-11-24.json",
    "python_interp": "bench/python/cpython_nojit_0cd3eab8_2026-11-24.json",
}

NORMAL_NAMES = {
    "async-promise-chain": "Async / promises",
    "class-prototype-hot": "Class / prototype",
    "json-large": "JSON",
    "map-set-heavy": "Map / Set",
    "markdown-render": "Markdown render",
    "parse-large-js": "Parse JavaScript",
    "polymorphic-objects": "Polymorphic objects",
    "regex-log-scan": "RegExp log scan",
    "sparse-array": "Sparse array",
    "typedarray-math": "TypedArray math",
    "polymorphic-objects-v2": "Polymorphic objects v2",
    "property-ic-shapes": "Property IC shapes",
    "sparse-array-v2": "Sparse array v2",
}
HOSTILE_NAMES = {
    "calls-baseline": "Calls baseline",
    "calls-closures": "Closure calls",
    "shapes-stable": "Stable shapes",
    "shapes-megamorphic": "Megamorphic shapes",
    "types-stable": "Stable types",
    "types-churn": "Type churn",
    "branch-control": "Branch control",
    "throw-catch": "Throw / catch",
    "allocation-ephemeral": "Ephemeral allocation",
    "allocation-survival": "Allocation survival",
    "async-burst": "Async burst",
    "async-lived": "Long-lived async",
    "reactish-reconcile": "React-shaped reconcile",
    "warm-router": "Warm router",
    "bytecode-vm": "Bytecode VM",
    "module-hot-graph": "Hot module graph",
    "npm-nanoid": "npm nanoid",
}
INTERP_ENGINES = ["quickjs", "quickjs-ng", "node-jitless", "deno-jitless", "bun-nojit"]


def load(key: str) -> dict:
    return json.loads((ROOT / CAPTURES[key]).read_text(encoding="utf-8"))


def r(value: float | None, digits: int = 4) -> float | None:
    return None if value is None else round(value, digits)


def interval(pair) -> list[float] | None:
    return None if not pair else [r(pair[0]), r(pair[1])]


def require(condition: bool, message: str) -> None:
    if not condition:
        sys.exit(f"import-benchmarks: {message}")


def short(sha: str | None) -> str | None:
    return sha[:8] if sha else None


def version_number(text: str | None) -> str | None:
    """'deno 2.6.10 (stable, ...)' -> '2.6.10'; 'v24.19.0' stays as Node prints it."""
    if not text:
        return None
    first = text.strip().splitlines()[0]
    if first.startswith("v") and first[1:2].isdigit():
        return first.split()[0]
    for token in first.replace("(", " ").split():
        if token[:1].isdigit():
            return token
    return first[:40]


def engine_versions(report: dict) -> dict:
    out = {}
    for engine in report["engines"]:
        out[engine["name"]] = {"version": version_number(engine.get("version")), "sha256": engine.get("sha256")}
    return out


def _bench_module():
    spec = importlib.util.spec_from_file_location("zipp_bench_harness", ROOT / "tools/bench.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def bench_geomeans(path: str, baseline: str) -> dict:
    """tools/bench.py's row-set geomeans of a capture against `baseline`.

    The capture's own row_set_summaries are against its baseline, Node. For
    Bun and Deno this replays the saved observations through the harness's
    own load_result and subset_geomean, with the seeds and bootstrap count
    the capture used, exactly as the harness builds row_set_summaries."""
    bench = _bench_module()
    report = json.loads((ROOT / path).read_text(encoding="utf-8"))
    replay = bench.load_result(ROOT / path)
    row_sets = bench.classify_benches(replay["benches"])
    found = {}
    for set_name, benches in (("headline", row_sets["headline_benches"]), ("diagnostic", row_sets["diagnostic_benches"]), ("all_measured", replay["benches"])):
        detail = bench.subset_geomean(replay["cold"], benches, baseline, "zipp",
                                      seed=bench.derived_seed(report["seed"], set_name), bootstrap_samples=report["bootstrap_samples"])
        require(detail is not None, f"no {set_name} geomean against {baseline} in {path}")
        found[set_name] = {"value": r(detail["geomean_paired_ratio"]), "ci": interval(detail["ci95"])}
    if baseline == report["baseline"]:
        for set_name, detail in report["row_set_summaries"].items():
            require(abs(detail["geomean_paired_ratio"] - found[set_name]["value"]) < 1e-4 and interval(detail["ci95"]) == found[set_name]["ci"],
                    f"replaying {path} does not reproduce its own {set_name} geomean")
    return found


def jit_section() -> dict:
    normal = load("jit_normal")
    hostile = load("jit_hostile")
    for name, report in (("normal", normal), ("hostile", hostile)):
        require(report["publishable"] is True, f"the canonical {name} capture is not publishable: {report.get('provenance_reasons')} {report.get('publication_reasons')}")
        require(report["all_correct"] is True, f"the canonical {name} capture has output mismatches")
    groups = {b: "headline" for b in normal["headline_benches"]} | {b: "diagnostic" for b in normal["diagnostic_benches"]}
    rows = []
    for bench, row in normal["summary"]["rows"].items():
        cold = row["metrics"]["cold"]
        rows.append({
            "id": bench, "name": NORMAL_NAMES[bench], "group": groups[bench],
            "times": {k: r(v, 3) for k, v in cold["median_ms"].items()},
            "ratio": r(cold["paired_ratio"], 6), "ci": interval(cold["paired_ratio_ci95"]),
        })
    order = list(NORMAL_NAMES)
    rows.sort(key=lambda row: order.index(row["id"]))
    normal_geo = {"node": {k: v for k, v in bench_geomeans(CAPTURES["jit_normal"], "node").items()}}
    for baseline in ("bun", "deno"):
        normal_geo[baseline] = bench_geomeans(CAPTURES["jit_normal"], baseline)
    require(abs(normal_geo["node"]["all_measured"]["value"] - normal["summary"]["geomean_paired_ratio"]) < 1e-3, "bench.py's Node geomean disagrees with the capture's own")

    hrows = []
    for case in hostile["cases"]:
        summary = hostile["summary"]["case_summaries"][case["id"]]["metrics"]["cold"]
        hrows.append({
            "id": case["id"], "name": HOSTILE_NAMES[case["id"]], "group": case["category"],
            "times": {k: r(v, 3) for k, v in summary["median_ms"].items()},
            "ratio": r(summary["zipp_vs"]["node"]["paired_ratio"], 6),
            "ci": interval(summary["zipp_vs"]["node"]["paired_ratio_ci95"]),
            "vs": {c: r(summary["zipp_vs"][c]["paired_ratio"], 6) for c in ("node", "bun", "deno")},
        })
    cold = hostile["summary"]["suite_summaries"]["cold"]
    hostile_geo = {c: {"value": r(v["geomean_paired_ratio"]), "ci": interval(v["ci95"])} for c, v in cold["overall_by_competitor"].items()}
    balanced = {c: {"value": r(v["geomean_paired_ratio"]), "ci": interval(v["ci95"])} for c, v in cold["category_balanced_by_competitor"].items()}

    all30 = {}
    for c in ("node", "bun", "deno"):
        g13 = normal_geo[c]["all_measured"]["value"]
        g17 = hostile_geo[c]["value"]
        all30[c] = r(math.exp((13 * math.log(g13) + 17 * math.log(g17)) / 30))
    wins = sum(row["ratio"] < 1 for row in rows) + sum(row["ratio"] < 1 for row in hrows)
    zipp_engine = next(e for e in normal["engines"] if e["name"] == "zipp")
    startup = normal["summary"]["startup_median_ms"]
    return {
        "capturedAt": normal["created_utc"][:10],
        "reps": normal["reps"], "bootstrapSamples": normal["bootstrap_samples"],
        "zipp": {"version": zipp_engine["version"], "sha256": zipp_engine["sha256"], "source": short((zipp_engine.get("build_identity") or {}).get("source"))},
        "engines": {k: v["version"] for k, v in engine_versions(normal).items() if k != "zipp"},
        "startupMs": {k: r(v, 1) for k, v in startup.items()},
        "normal": {"rows": rows, "geomean": normal_geo},
        "hostile": {"rows": hrows, "geomean": hostile_geo, "categoryBalanced": balanced},
        "all30": all30,
        "nodeWins": wins,
        "artifacts": {"normal": CAPTURES["jit_normal"], "hostile": CAPTURES["jit_hostile"]},
    }


def interp_suite(key: str, names: dict) -> dict:
    report = load(key)
    require(report["all_correct"] is True, f"{key} has output mismatches")
    cold = report["summary"]["cold"]
    medians = cold["median_seconds"]
    comparisons = cold["comparisons"]["zipp-interp"]
    cases = [c for c in names if c in medians["zipp-interp"]]
    rows = []
    for case in cases:
        rows.append({
            "id": case, "name": names[case],
            "times": {engine: r(medians[engine][case] * 1000, 1) for engine in ["zipp-interp", *INTERP_ENGINES, "node"] if case in medians.get(engine, {})},
            "vs": {engine: r(comparisons[engine]["by_case"].get(case), 4) for engine in INTERP_ENGINES if comparisons.get(engine, {}).get("by_case", {}).get(case) is not None},
        })
    geo = {}
    for engine in INTERP_ENGINES + ["node"]:
        comparison = comparisons.get(engine)
        if comparison and comparison.get("available"):
            geo[engine] = {"value": r(comparison["geomean_ratio"]), "ci": interval(comparison["bootstrap_95"]),
                           "wins": comparison["point_wins"], "of": comparison["case_count"]}
        else:
            geo[engine] = {"unavailable": (comparison or {}).get("unavailable_cases", [])}
    engines = {name: version_number((e.get("version_probe") or {}).get("stdout")) for name, e in report["engines"].items() if not name.startswith("zipp-")}
    return {"rows": rows, "geomean": geo, "excluded": report.get("excluded") or {}, "reps": report["reps"],
            "capturedAt": report["created_at"][:10], "engines": engines}


def python_section() -> dict:
    jit = load("python_jit")
    interp = load("python_interp")
    require(jit["all_valid"] and interp["all_valid"], "a Python capture has failures or checksum differences")
    cpython = next(e for e in jit["engines"] if e["name"] == "cpython")
    zipp = next(e for e in jit["engines"] if e["name"] == "zipp")
    rows = []
    for bench, s in jit["summary"].items():
        if s["zipp_only"]:
            continue
        si = interp["summary"][bench]
        rows.append({
            "id": bench, "name": bench.split("/", 1)[1].replace("_", " "), "group": s["group"],
            "workMs": {"zipp": r(s["engines"]["zipp"]["work_s"]["median"] * 1000, 2),
                       "zippInterp": r(si["engines"]["zipp"]["work_s"]["median"] * 1000, 2),
                       "cpython": r(s["engines"]["cpython"]["work_s"]["median"] * 1000, 2)},
            "ratio": r(s["ratios"]["work_s"]["zipp/cpython"]),
            "ratioInterp": r(si["ratios"]["work_s"]["zipp/cpython"]),
            "wallRatio": r(s["ratios"]["wall_s"]["zipp/cpython"]),
            "wallRatioInterp": r(si["ratios"]["wall_s"]["zipp/cpython"]),
        })
    def geo(report, metric):
        return {group: r(report["geomeans"][metric][group]["zipp/cpython"]["value"]) for group in ("micro", "macro", "all")}
    zipp_only = sum(1 for s in jit["summary"].values() if s["zipp_only"])
    return {
        "capturedAt": jit["generated_at_utc"][:10],
        "reps": jit["configuration"]["reps"] if isinstance(jit.get("configuration"), dict) and "reps" in jit["configuration"] else None,
        "zipp": {"version": zipp.get("version"), "sha256": zipp.get("sha256")},
        "cpython": version_number((cpython.get("version") or "").replace("Python ", "")),
        "rows": rows,
        "geomean": {"work": {"jit": geo(jit, "work_s"), "interp": geo(interp, "work_s")},
                    "wall": {"jit": geo(jit, "wall_s"), "interp": geo(interp, "wall_s")}},
        "zippOnlyPrograms": zipp_only,
        "artifacts": {"jit": CAPTURES["python_jit"], "interp": CAPTURES["python_interp"]},
    }


def release_section() -> dict:
    release = load("release_normal")
    zipp_engine = next(e for e in release["engines"] if e["name"] == "zipp")
    sets = release["row_set_summaries"]
    ab = load("pgo_ab")
    ab_sets = ab.get("row_set_summaries") or {}
    return {
        "zipp": {"version": zipp_engine["version"], "sha256": zipp_engine["sha256"]},
        "normalVsNode": {name: {"value": r(v["geomean_paired_ratio"]), "ci": interval(v["ci95"])} for name, v in sets.items()},
        "allCorrect": release["all_correct"],
        # tools/bench.py --ab OLD NEW reports NEW / OLD: the PGO build's time
        # over the release build's. The two differ in features, CPU target and
        # linker as well as the profile, so this compares products, not PGO alone.
        "pgoOverRelease": {name: {"value": r(v["geomean_paired_ratio"]), "ci": interval(v["ci95"])} for name, v in ab_sets.items()},
        "artifacts": {"release": CAPTURES["release_normal"], "pgoAb": CAPTURES["pgo_ab"]},
    }


def interp_section() -> dict:
    normal = interp_suite("interp_normal", NORMAL_NAMES)
    hostile = interp_suite("interp_hostile", HOSTILE_NAMES)
    all30 = {}
    for engine in INTERP_ENGINES + ["node"]:
        a, b = normal["geomean"].get(engine, {}), hostile["geomean"].get(engine, {})
        if "value" in a and "value" in b:
            n13, n17 = a["of"], b["of"]
            all30[engine] = {
                "value": r(math.exp((n13 * math.log(a["value"]) + n17 * math.log(b["value"])) / (n13 + n17))),
                "wins": a["wins"] + b["wins"], "of": n13 + n17,
            }
    return {"normal": normal, "hostile": hostile, "all30": all30,
            "artifacts": {"normal": CAPTURES["interp_normal"], "hostile": CAPTURES["interp_hostile"]}}


PREVIEW = "preview-2026-12-15"
PREVIEW_EXE = "43189fdc4524f856b3279a6aa1653c4bcb4043883a401ddeecc974c4b2739ffa"
RELEASE_EXE = "4c5c9e8d679ba38a10bb5efef473abe11c49e3880fe554b6ee6c511096058847"


def homepage_capture(name: str) -> dict:
    return json.loads((ROOT / f"bench/homepage/{name}.json").read_text(encoding="utf-8"))


def runtime_comparisons(version: str, executable: str, *, preview=False) -> dict:
    """Keep raw repetitions downloadable, send only per-script medians to the chart."""
    engines = {"zipp": "ZIPP", "node": "Node.js", "bun": "Bun", "deno": "Deno",
               "quickjs": "Bellard’s QuickJS", "php": "PHP", "cpython": "CPython"}
    labels = {
        **NORMAL_NAMES, "parse-large-js": "Tokenise source in JS",
        "loop": "Sum 50 million integers", "fib": "Recursive Fibonacci (30)",
        "inventory": "Group 300,000 orders", "words": "Scan 30,000 lines",
        "fib_recursive": "Recursive Fibonacci (28)", "json_roundtrip": "JSON round trip",
        "nbody": "N-body simulation", "oo_simulation": "Account simulation",
        "sort_heapq": "Sorting and heaps", "word_count": "Word count",
    }
    comparisons = {}
    diagnostics = set(load("jit_normal")["diagnostic_benches"])
    for suite, ids, count in [
        ("javascript", ["zipp", "node", "bun", "deno", "quickjs"], 13),
        ("php", ["zipp", "php"], 4), ("python", ["zipp", "cpython"], 36),
    ]:
        raw = homepage_capture(f"{PREVIEW}/{suite}" if preview else f"{version}-{suite}")
        builds = raw["engines"]
        reps = raw["reps"]
        # The 12-run captures also include a prior development build. Never
        # identify it as the release, even though the CLI versions match.
        paired = preview and suite != "javascript"
        sources = ["local", "native"] if paired else ids
        expected = set(sources) | ({"previous"} if paired else set())
        require(raw["suite"] == suite and expected == set(builds), f"{suite}: unexpected engines")
        require(raw["mask"] == "0xff" and reps == (12 if paired else 5 if suite == "javascript" else 6),
                f"{suite}: check repetition count and CPU mask")
        require(builds[sources[0]]["sha256"] == executable, f"{suite}: wrong ZIPP executable")
        if preview:
            release = homepage_capture(f"{version}-{suite}")
            require(raw["started"][:10] == PREVIEW.removeprefix("preview-"), f"{suite}: wrong date")
            for engine, source in zip(ids[1:], sources[1:]):
                require(builds[source] == release["engines"][engine], f"{suite}: changed {engine}")
            for field in ("path", "sha256", "stdoutSha256"):
                require([r[field] for r in raw["rows"]] == [r[field] for r in release["rows"]],
                        f"{suite}: changed script or output ({field})")
        names = []
        for engine, source in zip(ids, sources):
            stamp = re.search(r"\d+[.-]\d+[.-]\d+", builds[source]["version"])
            require(stamp is not None, f"{engine}: missing version")
            label = "Preview" if preview and engine == "zipp" else stamp.group()
            names.append({"id": engine, "name": engines[engine], "version": label})
        rows = []
        for row in raw["rows"]:
            path = Path(row["path"])
            key = path.stem
            require(re.fullmatch("[a-f0-9]{64}", row["stdoutSha256"]), f"{key}: missing output hash")
            group = path.parent.name
            if suite == "javascript":
                group = "diagnostic" if key in diagnostics else "main"
            entry = {"id": key, "name": labels.get(key, key.replace("_", " ").capitalize()),
                     "group": group, "work": []}
            for metric in (["wall"] if suite == "javascript" else ["wall", "work"]):
                times = row[metric + "Ms"]
                require(set(times) == expected and all(len(samples) == reps and all(
                    math.isfinite(t) and t > 0 for t in samples) for samples in times.values()),
                    f"{key}: invalid {metric} samples")
                entry[metric] = [round(median(times[engine]), 6) for engine in sources]
            rows.append(entry)
        require(len(rows) == len({row["id"] for row in rows}) == count, f"{suite}: incomplete capture")
        comparisons[suite] = {"engines": names, "rows": rows, "reps": reps, "date": raw["started"][:10]}
    return comparisons


def app_medians(capture: dict, candidate: str) -> list:
    engines = ("previous", candidate, "node")
    reps, iters = capture["reps"], capture["iters"]
    require(reps == 6 and iters == 100 and capture["mask"] == 0xff and capture["imports"] == "all"
            and capture["verify_output"] is True, "app capture settings changed")
    names = {"linkedom": "LinkeDOM", "defuddle": "Defuddle", "webforai": "WebforAI"}
    observations = capture["observations"]
    require(len(observations) == len(names) * len(engines) * reps, "incomplete app observations")
    apps = []
    for key, name in names.items():
        rows = [row for row in observations if row["kind"] == key]
        require(len({(row["outLen"], row["head"], row["tail"]) for row in rows}) == 1,
                f"{key} output signatures disagree")
        times = {metric: {} for metric in ("first", "warm", "wall")}
        for engine in engines:
            runs = [row for row in rows if row["engine"] == engine]
            require(sorted(row["rep"] for row in runs) == list(range(reps)), f"{key}: bad {engine} rep set")
            for row in runs:
                require(len(row["warm"]) == iters and all(math.isfinite(t) and t > 0
                        for t in [row["firstMs"], row["wall_ms"], *row["warm"]]), f"{key}: invalid times")
            times["first"][engine] = median(row["firstMs"] for row in runs)
            times["warm"][engine] = median(median(row["warm"]) for row in runs)
            times["wall"][engine] = median(row["wall_ms"] for row in runs)
        app = {"id": key, "name": name}
        for metric, values in times.items():
            if candidate != "current":
                values["current"] = values.pop(candidate)
                del values["previous"]
            app[metric] = {engine: round(ms, 4) for engine, ms in values.items()}
            for baseline in ("previous", "node"):
                if baseline in values:
                    app[metric]["vs" + baseline.title()] = round(100 * (values["current"] / values[baseline] - 1), 2)
        apps.append(app)
    return apps


def rust_comparison() -> dict:
    """Compare the release, native Rust and three plugin builds on a shared development CLI."""
    date = PREVIEW.removeprefix("preview-")
    raw = json.loads((ROOT / f"bench/rust/{date}-windows.json").read_text(encoding="utf-8"))
    engines, reps = raw["engines"], raw["reps"]
    require(raw["started"][:10] == date and raw["os"] == "Windows" and raw["arch"] == "AMD64"
            and raw["mask"] == "0xff" and raw["priority"] == "above-normal" and reps == 20,
            "Rust: unexpected capture settings")
    require(set(engines) == {"native", "before", "prior", "preview", "release"}
            and all(engines[name]["sha256"] == PREVIEW_EXE for name in ("before", "prior", "preview"))
            and engines["release"]["sha256"] == RELEASE_EXE, "Rust: wrong executable")
    plugins = {name: engines[name]["pluginSha256"] for name in ("before", "prior", "preview", "release")}
    require(plugins["before"] == "4f0c5f2aa0d4e434eb953183679b05f1e97496ecd677188444ba3966daeb0ef8"
            and plugins["prior"] == "5c1c50b304794c75815235253f976923c15daccbc9cc3aa533273539fd2b9e4c"
            and plugins["release"] == "86b629f9342fa1abbd9adc62dfe5b7d649c892dbaa4dffece8f5a9e0d7b934b1"
            and len(set(plugins.values())) == len(plugins)
            and all(re.fullmatch(r"[a-f0-9]{64}", sha) for sha in plugins.values()), "Rust: wrong plugin")
    native = engines["native"]
    compiler = re.match(r"rustc \d+\.\d+\.\d+", native["version"])
    require(compiler and raw["rustc"].splitlines()[0] == native["version"]
            and native["flags"] == ["--edition=2021", "-C", "opt-level=3"], "Rust: check native build")

    # The runner checks every engine and repetition against one common stdout per input.
    cases = {
        "startup": ("Startup", None, "ok"),
        "recurrence": ("Integer recurrence", 1_000_000, "3337506"),
        "fibonacci": ("Fibonacci (30)", 30, "832040"),
        "mandelbrot": ("Mandelbrot", 120, "241886"),
        "vectors": ("Vector indexing", 100_000, "499727873"),
        "sieve": ("Prime sieve", 50_000, "5133"),
        "histogram": ("Histogram", 30_000, "14966679"),
        "words": ("Word count", 1_500, "39000"),
        "queue": ("Rolling sum", 30_000, "95901454"),
    }
    require([row["id"] for row in raw["rows"]] == list(cases), "Rust: unexpected program list")

    def positive(value):
        return type(value) in (int, float) and math.isfinite(value) and value > 0

    rows = []
    for row in raw["rows"]:
        key = row["id"]
        name, size, output = cases[key]
        require(row["size"] == size and row["output"] == output + "\n", f"Rust: {key} input or output changed")
        require(row["path"] == f"bench/rust/{key}.rs"
                and hashlib.sha256((ROOT / row["path"]).read_bytes()).hexdigest() == row["sha256"],
                f"Rust: {key} source changed")
        require(positive(row["compileMs"]) and re.fullmatch(r"[a-f0-9]{64}", row["nativeSha256"]),
                f"Rust: invalid {key} build")
        entry = {"id": key, "name": name, "compileMs": row["compileMs"]}
        for field in (["wall"] if key == "startup" else ["wall", "work"]):
            times = row[field + "Ms"]
            require(times.keys() == engines.keys() and all(len(samples) == reps and all(map(positive, samples))
                    for samples in times.values()), f"Rust: invalid {key} {field} samples")
            entry[field] = {engine: round(median(samples), 6) for engine, samples in times.items()}
        if key == "startup":
            require(row["workMs"] is None, "Rust: startup must use whole-process time")
            startup = entry["wall"]
        else:
            require(all(work <= wall for engine in engines
                        for work, wall in zip(row["workMs"][engine], row["wallMs"][engine])),
                    f"Rust: {key} work exceeds process time")
            rows.append(entry)
    return {"date": date, "compiler": compiler.group(), "reps": reps, "startup": startup, "rows": rows}


def preview_section(release: dict) -> dict:
    """The local build reports the release version, so pin the executable instead."""
    capture = homepage_capture(f"{PREVIEW}/apps")
    startup = homepage_capture(f"{PREVIEW}/startup")
    hashes = capture["engine_sha256"]
    require(hashes["node"] == homepage_capture(f"{PREVIEW}/javascript")["engines"]["node"]["sha256"]
            and hashes["local"] == PREVIEW_EXE, "preview app executable mismatch")
    checks = {}
    for language in ("php", "python"):
        check = startup[language]
        engines = homepage_capture(f"{PREVIEW}/{language}")["engines"]
        require(check["engines"] == engines and engines["previous"]["sha256"] == hashes["previous"],
                f"{language}: mismatched startup or previous build")
        samples = check["wallMs"]
        require(set(samples) == set(engines) and all(len(run) == 36 and all(
                math.isfinite(t) and t > 0 for t in run) for run in samples.values()), "invalid startup sample")
        checks[language] = {"reps": len(samples["local"]), "zipp": median(samples["local"]),
                            "reference": median(samples["native"])}
    return {
        "measuredAt": PREVIEW.removeprefix("preview-"), "node": release["node"],
        "reps": capture["reps"], "iters": capture["iters"], "apps": app_medians(capture, "local"),
        "runtimes": runtime_comparisons(release["version"], PREVIEW_EXE, preview=True),
        "rust": rust_comparison(),
        "startup": checks,
    }


def latest_section() -> dict:
    """Published Windows binaries and downloads, plus the separate local suite review."""
    report = "bench/comparison/0.0.49.md"
    suite_file = ROOT / "bench/comparison/0.0.49-local.csv"
    capture = json.loads((ROOT / "bench/comparison/0.0.49-apps.json").read_text(encoding="utf-8"))
    require(capture["engine_sha256"] == {
        "previous": "a91f823a526f5175b4ad401ff2dec09d110f44d0f376eaaa2e2de7c20c403fd5",
        "current": RELEASE_EXE,
        "node": "3602f2bb1a10f2cbab4c36886218a33c1ab3db87290e73b033c46c77147d0237",
    }, "release app executable hashes changed")

    groups = {
        "Full Wasm": [], "Lite Wasm": [], "Native JS, TS and regex": [],
        "Interpreter": [], "Python with and without JIT": [],
    }
    with suite_file.open(encoding="utf-8", newline="") as csvfile:
        for row in csv.DictReader(csvfile):
            suite = row["suite"]
            if suite.startswith(("wasm-full", "regex-full", "wasmX-javascript-")):
                name = "Full Wasm"
            elif suite.startswith(("wasm-lite", "regex-lite", "wasmX-lite-")):
                name = "Lite Wasm"
            elif suite.startswith("interp-"):
                name = "Interpreter"
            elif suite.startswith("python-"):
                name = "Python with and without JIT"
            else:
                name = "Native JS, TS and regex"
            groups[name].append(float(row["time_change_pct"]))
    suites = [{"name": name, "total": len(rows), "faster": sum(x < 0 for x in rows),
               "slower": sum(x > 0 for x in rows)} for name, rows in groups.items()]
    require(sum(s["total"] for s in suites) == 558, "incomplete v0.0.49 local review")
    return {
        "version": "0.0.49", "previous": "0.0.48", "measuredAt": "2026-12-14", "node": "v24.19.0",
        "source": "46fb2881", "notes": "docs/releases/0.0.49.md", "report": report,
        "reps": capture["reps"], "iters": capture["iters"], "apps": app_medians(capture, "current"), "suites": suites,
        "runtimes": runtime_comparisons("0.0.49", capture["engine_sha256"]["current"]),
        # Exact byte sizes from the two GitHub release asset lists, including the served Brotli files.
        "wasm": [
            {"name": "Full", "previous": 4912566, "current": 4301317, "previousBr": 1276285, "currentBr": 1242528},
            {"name": "Lite", "previous": 2875012, "current": 2582607, "previousBr": 800443, "currentBr": 786666},
        ],
    }


def build() -> dict:
    latest = latest_section()
    return {
        "_comment": "Generated by landing/scripts/import-benchmarks.py from the captures under bench/; do not edit.",
        "latest": latest,
        "preview": preview_section(latest),
        "jit": jit_section(),
        "interp": interp_section(),
        "python": python_section(),
        "release": release_section(),
    }


def main() -> None:
    text = json.dumps(build(), indent=2, ensure_ascii=False) + "\n"
    if "--check" in sys.argv:
        current = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        require(current.replace("\r\n", "\n") == text, f"{OUT.relative_to(ROOT)} is stale: run landing/scripts/import-benchmarks.py")
        print(f"{OUT.relative_to(ROOT)} is current")
        return
    OUT.write_text(text, encoding="utf-8", newline="\n")
    print(f"wrote {OUT.relative_to(ROOT)}")


if __name__ == "__main__":
    main()
