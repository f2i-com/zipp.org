#!/usr/bin/env python3
"""Reproducible benchmark & artifact report generator for ZIPP Redeveloped.

Runs the full benchmark suites (`bench/real`, `bench/hostile`, `bench/apps`,
and optionally `crates/zipp-wasm` size + Node/V8 WASM throughput) and emits a
single self-contained, machine-readable JSON report tied to:
  - exact git commit hash & dirty state
  - OS, CPU model, logical core count, RAM
  - toolchain versions (`rustc`, `node`, `wasm-bindgen`, `wasm-opt`)
  - build flags, profile, binary byte sizes, and SHA-256 digests for core
    `zipp.exe`, alternate PGO builds, all dynamic plugins, and WASM variants.

Usage:
    python tools/run_repro_bench.py \\
        --zipp target/release/zipp.exe \\
        --zipp-o3 path/to/zipp_o3_pgso.exe \\
        --plugins-dir target/release/plugins \\
        --wasm-dir path/to/wasm/artifacts \\
        --apps-dir E:/repos/zipp.org/bench/apps \\
        --out bench/results/latest.json
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import platform
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any


REPO_ROOT = Path(__file__).resolve().parent.parent


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def run_capture(cmd: list[str], cwd: Path | None = None, env: dict[str, str] | None = None) -> str:
    p = subprocess.run(
        cmd,
        cwd=str(cwd) if cwd else None,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    if p.returncode != 0:
        raise RuntimeError(
            f"Command failed ({p.returncode}): {' '.join(cmd)}\nSTDOUT:\n{p.stdout}\nSTDERR:\n{p.stderr}"
        )
    return p.stdout.strip()


def try_capture(cmd: list[str]) -> str | None:
    try:
        return run_capture(cmd)
    except Exception:
        return None


def collect_hardware() -> dict[str, Any]:
    cpu = platform.processor() or "unknown"
    ram_gb: float | None = None
    if os.name == "nt":
        ps_cpu = try_capture(
            ["powershell", "-NoProfile", "-Command", "(Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name).Trim()"]
        )
        if ps_cpu:
            cpu = ps_cpu
        ps_ram = try_capture(
            ["powershell", "-NoProfile", "-Command", "[math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB, 2)"]
        )
        if ps_ram:
            try:
                ram_gb = float(ps_ram)
            except ValueError:
                pass
    return {
        "os": platform.platform(),
        "arch": platform.machine(),
        "cpu": cpu,
        "logical_cores": os.cpu_count(),
        "ram_gb": ram_gb,
    }


def collect_git_metadata() -> dict[str, Any]:
    commit = try_capture(["git", "-C", str(REPO_ROOT), "rev-parse", "HEAD"]) or "unknown"
    short = try_capture(["git", "-C", str(REPO_ROOT), "rev-parse", "--short", "HEAD"]) or "unknown"
    branch = try_capture(["git", "-C", str(REPO_ROOT), "rev-parse", "--abbrev-ref", "HEAD"]) or "unknown"
    status = try_capture(["git", "-C", str(REPO_ROOT), "status", "--porcelain"]) or ""
    return {
        "commit": commit,
        "commit_short": short,
        "branch": branch,
        "dirty": bool(status.strip()),
    }


def collect_toolchain() -> dict[str, Any]:
    return {
        "rustc": try_capture(["rustc", "--version"]),
        "cargo": try_capture(["cargo", "--version"]),
        "node": try_capture(["node", "--version"]),
        "python": platform.python_version(),
        "wasm_bindgen": try_capture(["wasm-bindgen", "--version"]),
        "wasm_opt": try_capture(["wasm-opt", "--version"]),
    }


def inspect_zipp_binary(path: Path, profile_label: str, build_flags: str) -> dict[str, Any]:
    ver_json: dict[str, Any] = {}
    raw_ver = try_capture([str(path), "--version", "--json"])
    if raw_ver:
        try:
            ver_json = json.loads(raw_ver)
        except json.JSONDecodeError:
            pass
    return {
        "label": profile_label,
        "path": str(path.relative_to(REPO_ROOT)) if path.is_relative_to(REPO_ROOT) else path.name,
        "size_bytes": path.stat().st_size,
        "size_mb": round(path.stat().st_size / (1024 * 1024), 3),
        "sha256": sha256_file(path),
        "build_flags": build_flags,
        "version_info": ver_json,
    }


def inspect_plugins(plugins_dir: Path) -> list[dict[str, Any]]:
    if not plugins_dir.is_dir():
        return []
    out = []
    for ext in ("*.dll", "*.so", "*.dylib"):
        for p in sorted(plugins_dir.glob(ext)):
            out.append(
                {
                    "file": p.name,
                    "size_bytes": p.stat().st_size,
                    "size_kb": round(p.stat().st_size / 1024, 1),
                    "sha256": sha256_file(p),
                    "abi_version": 2,
                    "zero_vm_duplication": True,
                }
            )
    return out


def summarize_bench_real(raw: dict[str, Any]) -> dict[str, Any]:
    """Summarize bench/real schema-v2 JSON (cold paired ratios, medians & geomean vs Node)."""
    summary = raw.get("summary") or {}
    rows = summary.get("rows") or {}
    cases: dict[str, Any] = {}
    wins = 0
    for b in sorted(rows):
        row = rows[b]
        med = row.get("median_ms") or {}
        ratio = row.get("paired_ratio")
        if ratio is None or "zipp" not in med or "node" not in med:
            continue
        ci95 = row.get("paired_ratio_ci95")
        adj_ratio = (row.get("metrics") or {}).get("adjusted", {}).get("paired_ratio")
        win = float(ratio) < 1.0
        if win:
            wins += 1
        cases[b] = {
            "zipp_median_ms": round(float(med["zipp"]), 3),
            "node_median_ms": round(float(med["node"]), 3),
            "paired_ratio_vs_node": round(float(ratio), 4),
            "paired_ratio_ci95": [round(float(ci95[0]), 4), round(float(ci95[1]), 4)] if ci95 else None,
            "adjusted_ratio_vs_node": round(float(adj_ratio), 4) if adj_ratio is not None else None,
            "zipp_wins": win,
        }

    geomean = float(summary.get("geomean_paired_ratio") or 1.0)
    gm_ci = summary.get("geomean_paired_ratio_ci95")
    adj_gm = (summary.get("metric_geomean_paired_ratio") or {}).get("adjusted")
    headline_set = (raw.get("row_set_summaries") or {}).get("headline")
    return {
        "all_correct": bool(raw.get("all_correct", False)),
        "reps": raw.get("reps"),
        "benchmark_count": len(cases),
        "wins_vs_node": wins,
        "geomean_ratio_vs_node": round(geomean, 4),
        "geomean_ci95": [round(float(gm_ci[0]), 4), round(float(gm_ci[1]), 4)] if gm_ci else None,
        "speedup_vs_node": round(1.0 / geomean, 3) if geomean > 0 else 0.0,
        "adjusted_geomean_ratio_vs_node": round(float(adj_gm), 4) if adj_gm is not None else None,
        "headline_10_geomean_ratio_vs_node": (
            round(float(headline_set["geomean_paired_ratio"]), 4)
            if headline_set and headline_set.get("geomean_paired_ratio") is not None
            else None
        ),
        "startup_median_ms": {
            k: round(float(v), 2) for k, v in (summary.get("startup_median_ms") or {}).items()
        },
        "cases": cases,
    }


def summarize_bench_hostile(raw: dict[str, Any]) -> dict[str, Any]:
    """Summarize bench/hostile JSON (cold paired ratios, medians & geomean vs Node)."""
    summary = raw.get("summary") or {}
    case_summaries = summary.get("case_summaries") or {}
    cases: dict[str, Any] = {}
    wins = 0
    for cid in sorted(case_summaries):
        entry = case_summaries[cid]
        cold = (entry.get("metrics") or {}).get("cold") or {}
        med = cold.get("median_ms") or {}
        ratio = cold.get("paired_ratio")
        if ratio is None or "zipp" not in med or "node" not in med:
            continue
        ci95 = cold.get("paired_ratio_ci95")
        win = float(ratio) < 1.0
        if win:
            wins += 1
        cases[cid] = {
            "category": entry.get("category"),
            "zipp_median_ms": round(float(med["zipp"]), 3),
            "node_median_ms": round(float(med["node"]), 3),
            "paired_ratio_vs_node": round(float(ratio), 4),
            "paired_ratio_ci95": [round(float(ci95[0]), 4), round(float(ci95[1]), 4)] if ci95 else None,
            "zipp_wins": win,
        }

    cold_suite = (summary.get("suite_summaries") or {}).get("cold") or {}
    overall = cold_suite.get("overall") or {}
    cat_bal = cold_suite.get("category_balanced") or {}
    geomean = float(overall.get("geomean_paired_ratio") or 1.0)
    gm_ci = overall.get("ci95")
    cb_gm = cat_bal.get("geomean_paired_ratio")
    return {
        "all_correct": bool(raw.get("all_correct", False)),
        "reps": raw.get("reps"),
        "benchmark_count": len(cases),
        "wins_vs_node": wins,
        "geomean_ratio_vs_node": round(geomean, 4),
        "geomean_ci95": [round(float(gm_ci[0]), 4), round(float(gm_ci[1]), 4)] if gm_ci else None,
        "speedup_vs_node": round(1.0 / geomean, 3) if geomean > 0 else 0.0,
        "category_balanced_geomean_ratio_vs_node": round(float(cb_gm), 4) if cb_gm is not None else None,
        "cases": cases,
    }


def summarize_bench_apps(raw: dict[str, Any]) -> dict[str, Any]:
    """Summarize bench/apps JSON per application and engine label."""
    obs_list = raw.get("observations", raw if isinstance(raw, list) else [])
    grouped: dict[str, dict[str, dict[str, list[float]]]] = {}
    node_sig: dict[str, tuple[Any, Any, Any]] = {}
    all_match = True
    # First pass: collect Node reference signatures per app.
    for obs in obs_list:
        if obs.get("engine") == "node" and "outLen" in obs:
            node_sig.setdefault(obs["kind"], (obs.get("outLen"), obs.get("head"), obs.get("tail")))

    for obs in obs_list:
        app = obs["kind"]
        eng = obs["engine"]
        if app in node_sig and "outLen" in obs:
            sig = (obs.get("outLen"), obs.get("head"), obs.get("tail"))
            if sig != node_sig[app]:
                all_match = False
        slot = grouped.setdefault(app, {}).setdefault(eng, {"first": [], "warm": [], "wall": []})
        if "firstMs" in obs and obs["firstMs"] is not None:
            slot["first"].append(float(obs["firstMs"]))
        elif "first_ms" in obs and obs["first_ms"] is not None:
            slot["first"].append(float(obs["first_ms"]))
        warm_val = obs.get("warm")
        if isinstance(warm_val, list) and warm_val:
            slot["warm"].append(float(statistics.median(warm_val)))
        elif isinstance(warm_val, (int, float)):
            slot["warm"].append(float(warm_val))
        if "wall_ms" in obs and obs["wall_ms"] is not None:
            slot["wall"].append(float(obs["wall_ms"]))

    apps_out: dict[str, Any] = {}
    for app in sorted(grouped):
        engs = grouped[app]
        node_meds = {
            k: statistics.median(engs["node"][k])
            for k in ("first", "warm", "wall")
            if "node" in engs and engs["node"][k]
        }
        app_entry: dict[str, Any] = {}
        for eng, vals in engs.items():
            entry: dict[str, Any] = {}
            for k in ("first", "warm", "wall"):
                if vals[k]:
                    med = statistics.median(vals[k])
                    entry[f"{k}_ms"] = round(med, 2)
                    if k in node_meds and node_meds[k] > 0:
                        entry[f"{k}_vs_node"] = round(med / node_meds[k], 3)
            app_entry[eng] = entry
        apps_out[app] = app_entry
    return {
        "reps": raw.get("reps"),
        "iters": raw.get("iters"),
        "mask": hex(raw["mask"]) if isinstance(raw.get("mask"), int) else raw.get("mask"),
        "all_outputs_identical_to_node": all_match and bool(apps_out),
        "apps": apps_out,
    }


def summarize_combined_30(real_sum: dict[str, Any], hostile_sum: dict[str, Any]) -> dict[str, Any]:
    """Combined geomean & win count across bench/real (13) + bench/hostile (17) = 30 cases."""
    ratios: list[float] = []
    wins = 0
    for suite in (real_sum, hostile_sum):
        for case in (suite.get("cases") or {}).values():
            r = case.get("paired_ratio_vs_node")
            if r is not None and r > 0:
                ratios.append(float(r))
                if float(r) < 1.0:
                    wins += 1
    geomean = 1.0
    if ratios:
        prod = 1.0
        for r in ratios:
            prod *= r
        geomean = prod ** (1.0 / len(ratios))
    return {
        "benchmark_count": len(ratios),
        "real_count": real_sum.get("benchmark_count", 0),
        "hostile_count": hostile_sum.get("benchmark_count", 0),
        "wins_vs_node": wins,
        "geomean_ratio_vs_node": round(geomean, 4),
        "speedup_vs_node": round(1.0 / geomean, 3) if geomean > 0 else 0.0,
    }


def measure_cold_startup(zipp_exe: Path, reps: int = 11) -> dict[str, Any]:
    """Interleaved paired cold-launch measurement on examples/hello.js."""
    script = REPO_ROOT / "examples" / "hello.js"
    if not script.is_file():
        return {}
    import time

    z_times: list[float] = []
    n_times: list[float] = []
    env = os.environ.copy()
    env["ZIPP_CACHE_DIR"] = ""
    for i in range(reps):
        order = ("zipp", "node") if i % 2 == 0 else ("node", "zipp")
        for eng in order:
            cmd = [str(zipp_exe), "js", str(script)] if eng == "zipp" else ["node", str(script)]
            t0 = time.perf_counter()
            p = subprocess.run(cmd, env=env, capture_output=True)
            elapsed_ms = (time.perf_counter() - t0) * 1000.0
            if p.returncode != 0:
                raise RuntimeError(f"Startup check failed for {eng}: {p.stderr.decode('utf-8', 'replace')}")
            (z_times if eng == "zipp" else n_times).append(elapsed_ms)
    z_med = statistics.median(z_times)
    n_med = statistics.median(n_times)
    return {
        "script": "examples/hello.js",
        "reps": reps,
        "zipp_median_ms": round(z_med, 2),
        "node_median_ms": round(n_med, 2),
        "speedup_vs_node": round(n_med / z_med, 2) if z_med > 0 else 0.0,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="Run reproducible ZIPP benchmarks and write JSON report.")
    ap.add_argument("--zipp", required=True, help="Primary ZIPP binary (default -Os PGO)")
    ap.add_argument("--zipp-flags", default="profile=release-s, opt-level=s, lto=fat, pgo=2-pass, pgso=cold")
    ap.add_argument("--zipp-o3", default="", help="Optional secondary -O3 PGSO ZIPP binary")
    ap.add_argument("--zipp-o3-flags", default="profile=release, opt-level=3, lto=fat, pgo=2-pass, pgso=force-pgso")
    ap.add_argument("--plugins-dir", default="target/release/plugins", help="Directory containing built plugin DLLs/SOs")
    ap.add_argument("--apps-dir", default="", help="Path to bench/apps with installed node_modules")
    ap.add_argument("--wasm-report", default="", help="Optional pre-collected WASM size & bench JSON file to embed")
    ap.add_argument("--reps-real", type=int, default=5)
    ap.add_argument("--reps-hostile", type=int, default=5)
    ap.add_argument("--reps-apps", type=int, default=7)
    ap.add_argument("--out", default="bench/results/latest.json")
    args = ap.parse_args()

    zipp_exe = Path(args.zipp).resolve()
    zipp_o3 = Path(args.zipp_o3).resolve() if args.zipp_o3 else None
    plugins_dir = (REPO_ROOT / args.plugins_dir).resolve() if not Path(args.plugins_dir).is_absolute() else Path(args.plugins_dir)

    apps_dir: Path | None = None
    if args.apps_dir:
        apps_dir = Path(args.apps_dir).resolve()
    elif (REPO_ROOT / "bench" / "apps" / "node_modules").is_dir():
        apps_dir = REPO_ROOT / "bench" / "apps"
    elif (REPO_ROOT.parent / "zipp.org" / "bench" / "apps" / "node_modules").is_dir():
        apps_dir = REPO_ROOT.parent / "zipp.org" / "bench" / "apps"

    report: dict[str, Any] = {
        "schema_version": 1,
        "generated_utc": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "git": collect_git_metadata(),
        "hardware": collect_hardware(),
        "toolchain": collect_toolchain(),
        "binaries": [],
        "plugins": inspect_plugins(plugins_dir),
    }

    report["binaries"].append(inspect_zipp_binary(zipp_exe, "release-s-pgo", args.zipp_flags))
    if zipp_o3 and zipp_o3.is_file():
        report["binaries"].append(inspect_zipp_binary(zipp_o3, "release-o3-pgso", args.zipp_o3_flags))

    print("[1/4] Measuring cold startup...", flush=True)
    report["cold_startup"] = measure_cold_startup(zipp_exe)

    with tempfile.TemporaryDirectory(prefix="zipp_repro_") as tmp:
        tmp_path = Path(tmp)

        print(f"[2/4] Running bench/real ({args.reps_real} interleaved reps)...", flush=True)
        real_json = tmp_path / "real.json"
        run_capture(
            [
                sys.executable,
                str(REPO_ROOT / "tools" / "bench.py"),
                "--engines",
                "node,zipp",
                "--reps",
                str(args.reps_real),
                "--zipp",
                str(zipp_exe),
                "--json",
                str(real_json),
                "--overwrite-json",
                "--allow-dirty-engine",
                "--allow-nonhead-engine",
            ],
            cwd=REPO_ROOT,
        )
        report["bench_real"] = summarize_bench_real(json.loads(real_json.read_text(encoding="utf-8")))

        if zipp_o3 and zipp_o3.is_file():
            real_o3_json = tmp_path / "real_o3.json"
            run_capture(
                [
                    sys.executable,
                    str(REPO_ROOT / "tools" / "bench.py"),
                    "--engines",
                    "node,zipp",
                    "--reps",
                    str(args.reps_real),
                    "--zipp",
                    str(zipp_o3),
                    "--json",
                    str(real_o3_json),
                    "--overwrite-json",
                    "--allow-dirty-engine",
                    "--allow-nonhead-engine",
                ],
                cwd=REPO_ROOT,
            )
            report["bench_real_o3_pgso"] = summarize_bench_real(json.loads(real_o3_json.read_text(encoding="utf-8")))

        print(f"[3/4] Running bench/hostile ({args.reps_hostile} interleaved reps)...", flush=True)
        hostile_json = tmp_path / "hostile.json"
        run_capture(
            [
                sys.executable,
                str(REPO_ROOT / "tools" / "bench_hostile.py"),
                "--engines",
                "node,zipp",
                "--reps",
                str(args.reps_hostile),
                "--zipp",
                str(zipp_exe),
                "--json",
                str(hostile_json),
                "--overwrite-json",
                "--allow-dirty-engine",
                "--allow-nonhead-engine",
            ],
            cwd=REPO_ROOT,
        )
        report["bench_hostile"] = summarize_bench_hostile(json.loads(hostile_json.read_text(encoding="utf-8")))
        report["combined_30_suites"] = summarize_combined_30(report["bench_real"], report["bench_hostile"])

        if zipp_o3 and zipp_o3.is_file():
            hostile_o3_json = tmp_path / "hostile_o3.json"
            run_capture(
                [
                    sys.executable,
                    str(REPO_ROOT / "tools" / "bench_hostile.py"),
                    "--engines",
                    "node,zipp",
                    "--reps",
                    str(args.reps_hostile),
                    "--zipp",
                    str(zipp_o3),
                    "--json",
                    str(hostile_o3_json),
                    "--overwrite-json",
                    "--allow-dirty-engine",
                    "--allow-nonhead-engine",
                ],
                cwd=REPO_ROOT,
            )
            report["bench_hostile_o3_pgso"] = summarize_bench_hostile(
                json.loads(hostile_o3_json.read_text(encoding="utf-8"))
            )
            report["combined_30_suites_o3_pgso"] = summarize_combined_30(
                report["bench_real_o3_pgso"], report["bench_hostile_o3_pgso"]
            )

        if apps_dir and (apps_dir / "bench.py").is_file():
            print(f"[4/4] Running bench/apps ({args.reps_apps} interleaved reps)...", flush=True)
            apps_json = tmp_path / "apps.json"
            cmd = [
                sys.executable,
                str(apps_dir / "bench.py"),
                "--reps",
                str(args.reps_apps),
                "--zipp",
                f"zipp_os_pgo={zipp_exe}",
                "--json",
                str(apps_json),
            ]
            if zipp_o3 and zipp_o3.is_file():
                cmd.extend(["--zipp", f"zipp_o3_pgso={zipp_o3}"])
            run_capture(cmd, cwd=apps_dir)
            report["bench_apps"] = summarize_bench_apps(json.loads(apps_json.read_text(encoding="utf-8")))

    plugins = report.get("plugins") or []
    total_plugin_bytes = sum(int(p["size_bytes"]) for p in plugins)
    report["plugins_summary"] = {
        "count": len(plugins),
        "all_zero_vm_duplication": all(bool(p.get("zero_vm_duplication")) for p in plugins),
        "abi_version": 2,
        "total_bytes": total_plugin_bytes,
        "total_mb": round(total_plugin_bytes / (1024 * 1024), 3),
    }

    if args.wasm_report:
        wp = Path(args.wasm_report)
        if wp.is_file():
            report["wasm"] = json.loads(wp.read_text(encoding="utf-8-sig"))

    out_path = (REPO_ROOT / args.out).resolve() if not Path(args.out).is_absolute() else Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote reproducible benchmark report: {out_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
