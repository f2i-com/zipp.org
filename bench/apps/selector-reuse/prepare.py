"""Build isolated ESM projects for the LinkeDOM selector reuse experiment."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil


HERE = Path(__file__).resolve().parent
APPS = HERE.parent
MODULES = APPS / "node_modules"
MATCHES = Path("linkedom/esm/shared/matches.js")
SOURCE_HASH = "c06d154c4265158aa9829fb1855e3b6feb32e8d17bb50bbed90d8c6872b1cd9f"
MODES = ("stock", "parsed", "compiled")


def check_install():
    for name, version in (("linkedom", "0.18.15"), ("css-select", "7.0.0"), ("css-what", "8.1.0")):
        package = MODULES / name / "package.json"
        if not package.exists() or json.loads(package.read_bytes())["version"] != version:
            raise SystemExit(f"Expected {name} {version}. Run npm ci in bench/apps.")
    # The private adapter must resolve the same parser as css-select.
    for parent, name in (("linkedom", "css-select"), ("linkedom", "css-what"),
                         ("css-select", "css-what")):
        if (MODULES / parent / "node_modules" / name).exists():
            raise SystemExit(f"Unexpected nested {name} under {parent}. Run npm ci in bench/apps.")
    source = (MODULES / MATCHES).read_bytes().replace(b"\r\n", b"\n")
    if hashlib.sha256(source).hexdigest() != SOURCE_HASH:
        raise SystemExit("Unrecognized LinkeDOM selector adapter. Review the integration first.")
    return source.decode("utf-8")


def install(project, mode, source, stats=False):
    if mode not in MODES:
        raise ValueError(mode)
    project = project.resolve()
    if project.is_relative_to(MODULES.resolve()):
        raise ValueError("Choose an output directory outside node_modules")
    project.mkdir(parents=True, exist_ok=False)
    modules = project / "node_modules"
    shutil.copytree(MODULES, modules, ignore=shutil.ignore_patterns(".bin"))
    for name in ("run.mjs", "workloads.mjs"):
        shutil.copyfile(APPS / name, project / name)
    shutil.copyfile(HERE / "extract.mjs", project / "extract.mjs")
    if mode == "stock":
        return

    # Keep the original traversal, adapter, options and method signatures.
    # Only redirect the two compiler calls in this private copy.
    target = modules / MATCHES
    shutil.copyfile(HERE / "selector-cache.js", target.with_name("selector-cache.js"))
    prelude = "import { createSelectorCache } from './selector-cache.js';\n"
    if stats:
        prelude += "export const counts = { hits: 0, inserts: 0, bypasses: 0, clears: 0 };\n"
    parsed = "true" if mode == "parsed" else "false"
    observer = "counts" if stats else "undefined"
    setup = f"const cache = createSelectorCache(CSSselect, adapter, {parsed}, {observer});\n"
    source = source.replace("CSSselect.compile(", "cache.prepare(element,")
    source = source.replace("CSSselect.is(", "cache.is(")
    target.write_bytes((prelude + source + setup).encode("utf-8"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="New directory for the isolated project")
    parser.add_argument("--mode", choices=MODES, default="compiled")
    args = parser.parse_args()
    install(args.output, args.mode, check_install())
