#!/usr/bin/env python3
"""Turn the published release and historical captures into the landing page's data.

    python landing/scripts/import-benchmarks.py [--check]

Reads the capture artifacts committed under bench/ (paths in CAPTURES below)
and writes landing/src/benchmark-data.json for the site. The latest release
section computes medians for both published binaries and the references
from the same runs. Historical captures retain their original version
labels. For the equal-row all-30 point
estimates we use exp((13 ln G13 + 17 ln G17) / 30), as docs/PERFORMANCE.md
defines them. The Bun and Deno geomeans of the normal suite come from
tools/bench.py's own functions replaying the saved observations, the report's
own baseline being Node. With --check, nothing is written and the exit status says whether
the committed file is current.
"""
from __future__ import annotations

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


# Accept only the published Windows CLI and plugin binaries. The archived
# preview builds also reported 0.0.49, so a version check alone is insufficient.
CURRENT, PREVIOUS = "0.0.50", "0.0.49"
APPS_DATE = "2026-12-15"  # The application harness records no timestamp.
RELEASES = {
    CURRENT: {
        "exe": "09c6a531c606c72ec8f7321e4ade2a36a0cce34d73e86fc6325a7a9fcc9adb76",
        "php": "4efc63d9d2a1b6f5bfdb8e6c463be1dfb56a07d8b6f3eca04822e7eab5448542",
        "python": "83e9aebdfd96e6f10ed5a507413472016bf5cb5d845b39b43275bf242552882f",
        "rust": "57054d95eadb075a2038ceacab84fb03abcfddc812f194b8fadb9048234f6292",
    },
    PREVIOUS: {
        "exe": "4c5c9e8d679ba38a10bb5efef473abe11c49e3880fe554b6ee6c511096058847",
        "php": "efcf1729302a11a92579d4ac8269f9d25b290239ddf7cbbdd3a4d9f25347ec3e",
        "python": "bc22abd0bb423ad8a39401b64ffaebf084303c34f48329c2044d340125dd201c",
        "rust": "86b629f9342fa1abbd9adc62dfe5b7d649c892dbaa4dffece8f5a9e0d7b934b1",
    },
}


def verify_build(build: dict, version: str, suite: str) -> None:
    require(build["sha256"] == RELEASES[version]["exe"] and version_number(build["version"]) == version,
            f"{suite}: wrong v{version} CLI")
    if suite != "rust":
        flags = {"javascript": [], "python": ["py"], "php": ["php"]}
        require(build["args"] == flags[suite], f"{suite}: unexpected v{version} CLI options")
    if suite == "javascript":
        return
    dll = f"zipp_lang_{suite}.dll"
    digest = build["pluginSha256"] if suite == "rust" else build["plugin"][dll]
    require(digest == RELEASES[version][suite], f"{suite}: wrong v{version} plugin")


def positive(value) -> bool:
    return type(value) in (int, float) and math.isfinite(value) and value > 0


def homepage_capture(name: str) -> dict:
    return json.loads((ROOT / f"bench/homepage/{name}.json").read_text(encoding="utf-8"))


def runtime_comparisons() -> dict:
    """Keep raw repetitions downloadable, send only per-script medians to the chart."""
    engines = {"zipp": "ZIPP", "previous": "ZIPP", "node": "Node.js", "bun": "Bun", "deno": "Deno",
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
        raw = homepage_capture(f"{CURRENT}-{suite}")
        builds = raw["engines"]
        reps = raw["reps"]
        sources = [*ids, "previous"]
        require(raw["suite"] == suite and set(sources) == set(builds), f"{suite}: unexpected engines")
        require(raw["mask"] == "0xff" and reps == (6 if suite == "javascript" else 12),
                f"{suite}: check repetition count and CPU mask")
        verify_build(builds["zipp"], CURRENT, suite)
        verify_build(builds["previous"], PREVIOUS, suite)
        # Use the archive to verify unchanged inputs and references. All
        # elapsed times, including v0.0.49, come from the new paired run.
        archive = homepage_capture(f"{PREVIOUS}-{suite}")
        for engine in ids[1:]:
            require(builds[engine] == archive["engines"][engine], f"{suite}: changed {engine}")
        for field in ("path", "sha256", "stdoutSha256"):
            require([r[field] for r in raw["rows"]] == [r[field] for r in archive["rows"]],
                    f"{suite}: changed script or output ({field})")
        names = []
        for engine in sources:
            stamp = re.search(r"\d+[.-]\d+[.-]\d+", builds[engine]["version"])
            require(stamp is not None, f"{engine}: missing version")
            names.append({"id": engine, "name": engines[engine], "version": stamp.group()})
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
                require(times.keys() == builds.keys() and all(len(samples) == reps and all(map(positive, samples))
                        for samples in times.values()), f"{key}: invalid {metric} samples")
                entry[metric] = [median(times[engine]) for engine in sources]
            if suite != "javascript":
                require(all(w <= t for engine in sources for w, t in
                            zip(row["workMs"][engine], row["wallMs"][engine])), f"{key}: invalid timers")
            rows.append(entry)
        require(len(rows) == len({row["id"] for row in rows}) == count, f"{suite}: incomplete capture")
        comparisons[suite] = {"engines": names, "rows": rows, "reps": reps, "date": raw["started"][:10]}
    return comparisons


def app_medians(capture: dict) -> list:
    engines = ("previous", "current", "node")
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
                require(len(row["warm"]) == iters and all(map(positive, [row["firstMs"], row["wall_ms"], *row["warm"]])),
                        f"{key}: invalid times")
            times["first"][engine] = median(row["firstMs"] for row in runs)
            times["warm"][engine] = median(median(row["warm"]) for row in runs)
            times["wall"][engine] = median(row["wall_ms"] for row in runs)
        app = {"id": key, "name": name}
        for metric, values in times.items():
            app[metric] = values
            for baseline in ("previous", "node"):
                app[metric]["vs" + baseline.title()] = round(100 * (values["current"] / values[baseline] - 1), 2)
        apps.append(app)
    return apps


def rust_comparison() -> dict:
    """Compare the two published CLI/plugin pairs with optimised native Rust."""
    raw = json.loads((ROOT / f"bench/rust/{CURRENT}-windows.json").read_text(encoding="utf-8"))
    engines, reps = raw["engines"], raw["reps"]
    require(raw["os"] == "Windows" and raw["arch"] == "AMD64"
            and raw["mask"] == "0xff" and raw["priority"] == "default" and reps == 21,
            "Rust: unexpected capture settings")
    require(set(engines) == {"native", "current", "previous"}, "Rust: unexpected engines")
    verify_build(engines["current"], CURRENT, "rust")
    verify_build(engines["previous"], PREVIOUS, "rust")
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
    return {"date": raw["started"][:10], "compiler": compiler.group(), "reps": reps,
            "startup": startup, "rows": rows}


def startup_checks() -> dict:
    startup = homepage_capture(f"{CURRENT}-startup")
    checks = {}
    for suite, native, script in [("php", "php", '<?php echo "ok", PHP_EOL;'),
                                  ("python", "cpython", 'print("ok")')]:
        check = startup[suite]
        engines = homepage_capture(f"{CURRENT}-{suite}")["engines"]
        engines["native"] = engines.pop(native)
        require(check["engines"] == engines and check["source"] == script,
                f"{suite}: startup input or binaries changed")
        samples = check["wallMs"]
        reps = check["reps"]
        require(check["mask"] == "0xff" and reps == 36 and samples.keys() == engines.keys()
                and all(len(run) == reps and all(map(positive, run)) for run in samples.values()),
                f"{suite}: invalid startup samples")
        checks[suite] = {"reps": reps, "zipp": median(samples["zipp"]),
                         "reference": median(samples["native"]), "previous": median(samples["previous"])}
    return checks


def latest_section() -> dict:
    """Use the published Windows releases for both sides of each comparison."""
    capture = json.loads((ROOT / f"bench/comparison/{CURRENT}-apps.json").read_text(encoding="utf-8"))
    node = homepage_capture(f"{CURRENT}-javascript")["engines"]["node"]
    require(capture["engine_sha256"] == {
        "previous": RELEASES[PREVIOUS]["exe"],
        "current": RELEASES[CURRENT]["exe"],
        "node": node["sha256"],
    }, "release app executable hashes changed")
    return {
        "version": CURRENT, "previous": PREVIOUS, "measuredAt": APPS_DATE, "node": node["version"],
        "source": "b23bfba9", "notes": f"docs/releases/{CURRENT}.md", "report": f"bench/comparison/{CURRENT}.md",
        "reps": capture["reps"], "iters": capture["iters"], "apps": app_medians(capture),
        "runtimes": runtime_comparisons(), "rust": rust_comparison(), "startup": startup_checks(),
        # Exact byte sizes from the two GitHub release asset lists, including the served Brotli files.
        "wasm": [
            {"name": "Full", "previous": 4301317, "current": 4302764, "previousBr": 1242528, "currentBr": 1243383},
            {"name": "Lite", "previous": 2582607, "current": 2582881, "previousBr": 786666, "currentBr": 786531},
        ],
    }


def build() -> dict:
    return {
        "_comment": "Generated by landing/scripts/import-benchmarks.py from the captures under bench/; do not edit.",
        "latest": latest_section(),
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
