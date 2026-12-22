#!/usr/bin/env bash
# pgo-build.sh TARGET_DIR RUSTFLAG...: build ZIPP Lite with profile-guided
# optimization, as releases ship it. The module is left where
#
#   cargo build --locked --profile lite --features lite \
#     --target wasm32-unknown-unknown --target-dir TARGET_DIR
#
# leaves the plain one, with RUSTFLAG... applied to it the same way, for the
# same post-processing (optimize-wasm.sh).
#
#   1. an instrumented build of the same source, features and flags, plus the
#      function that hands its counters over (src/pgo_capture.rs);
#   2. the PGO training corpus, bench/pgo-training, run by that module under
#      Node (pgo-train.mjs), each program checked against its expected output;
#   3. the counters indexed by the toolchain's llvm-profdata;
#   4. the build with that profile.
#
# Lite is compiled for size, so the interpreter's small helpers (reading a
# register, an object of the heap, an inline cache's version) are calls. The
# profile names the few that are hot, and LLVM inlines those.
#
# Every build makes its profile from the source it compiles, and none is
# checked in: LLVM finds a function's counters by its name and control flow
# and ignores the ones it cannot match, so a profile of older source would
# cost the speed and say nothing. For the same reason stage 4 fails when a
# function of this repository's crates has no counters or ones that disagree.
#
# Needs Rust 1.92.0's llvm-tools component (rustup component add llvm-tools
# --toolchain 1.92.0) and Node. `./build-variants.sh lite-plain` builds Lite
# without either, and without the profile.
set -euo pipefail
cd "$(dirname "$0")"

if [[ $# -lt 1 ]]; then
  echo "usage: bash pgo-build.sh TARGET_DIR RUSTFLAG..." >&2
  exit 2
fi
target_dir=$1
shift
rustflags=("$@")
target=wasm32-unknown-unknown
manifest=../../bench/pgo-training/expected-output.json

# Git Bash on Windows: rustc and llvm-profdata take Windows paths, the shell
# takes POSIX ones.
native_path() {
  if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else printf '%s\n' "$1"; fi
}
shell_path() {
  if command -v cygpath >/dev/null 2>&1; then cygpath -u "$1"; else printf '%s\n' "$1"; fi
}
fail() {
  echo "error: $*" >&2
  exit 1
}

sysroot=$(shell_path "$(rustc +1.92.0 --print sysroot | tr -d '\r')")
host=$(rustc +1.92.0 -vV | tr -d '\r' | awk '$1 == "host:" { print $2 }')
profdata="$sysroot/lib/rustlib/$host/bin/llvm-profdata"
[[ -x $profdata ]] || profdata="$profdata.exe"
[[ -x $profdata ]] || fail "llvm-profdata not found in $sysroot
       rustup component add llvm-tools --toolchain 1.92.0
       or build Lite without a profile: ./build-variants.sh lite-plain"

# A run that fails leaves no module behind, neither its own nor an older one.
module="$target_dir/$target/lite/zipp_wasm.wasm"
rm -f "$module"
work="$target_dir/pgo"
rm -rf "$work"
mkdir -p "$work"
work=$(native_path "$(cd "$work" && pwd)")

# Both builds need these. LLVM's inliner before the instrumentation does not
# know that Lite is compiled for size: with it Lite grew 16% after Brotli and
# without it 5% (0.0.51's source, 22 December 2026). Value profiling (the
# targets of indirect calls) would need LLVM's own runtime, which is C.
both=(-Cllvm-args=-disable-preinline -Cllvm-args=-disable-vp)

echo "== stage 1/4: instrumented build =="
# RUSTC_BOOTSTRAP for `-Zno-profiler-runtime` alone: rustc has no profiler
# runtime for wasm32 to link. The build that is kept is not given it. The
# flags are set on a line of their own so that a failure to make them stops
# the script, which a failure inside the command's environment would not.
flags="$(bash ./remap-paths.sh +1.92.0 ${rustflags[@]+"${rustflags[@]}"} "${both[@]}" \
  -Cprofile-generate -Zno-profiler-runtime --cfg zipp_pgo_capture)"
RUSTC_BOOTSTRAP=1 CARGO_ENCODED_RUSTFLAGS="$flags" \
  cargo +1.92.0 build --locked --profile lite --features lite --target "$target" --target-dir "$work/target"
wasm-bindgen --target web --out-dir "$work/pkg" "$work/target/$target/lite/zipp_wasm.wasm"

echo "== stage 2/4: training =="
node pgo-train.mjs "$work/pkg" "$manifest" "$work/lite.profraw"

echo "== stage 3/4: index =="
"$profdata" merge -o "$work/lite.profdata" "$work/lite.profraw"
summary=$("$profdata" show "$work/lite.profdata" | tr -d '\r')
printf '%s\n' "$summary"
hottest=$(sed -n 's/^Maximum function count: //p' <<<"$summary")
[[ $hottest =~ ^[1-9][0-9]*$ ]] || fail "the training run counted nothing"
echo "profile sha256 $(sha256sum "$work/lite.profdata" | awk '{ print $1 }')"

echo "== stage 4/4: profile-guided build =="
# -vv for the warnings of every crate, not of the repository's alone; LLVM's
# start with the name of the compilation unit. Functions that only the other
# crates have may lack counters: the instrumented module's link drops a few
# hundred that nothing uses.
log="$work/build.log"
flags="$(bash ./remap-paths.sh +1.92.0 ${rustflags[@]+"${rustflags[@]}"} "${both[@]}" \
  "-Cprofile-use=$work/lite.profdata" -Cllvm-args=-pgo-warn-missing-function)"
if ! CARGO_TERM_COLOR=never CARGO_ENCODED_RUSTFLAGS="$flags" \
  cargo +1.92.0 build -vv --locked --profile lite --features lite --target "$target" --target-dir "$target_dir" \
  >"$log" 2>&1; then
  cat "$log" >&2
  fail "the profile-guided build failed"
fi
tail -n 1 "$log"
mismatched=$(tr -d '\r' <"$log" | awk '
  /^warning: [^ ]+-cgu\.[0-9]+: / &&
    (/^warning: (zipp_[a-z_]+|regress)\./ || !/: no profile data available for function /)')
if [[ -n $mismatched ]]; then
  head -n 20 <<<"$mismatched" >&2
  rm -f "$module"
  fail "$(wc -l <<<"$mismatched") functions do not match the profile (all of them in $log)"
fi
if grep -aqE '__llvm_prf|pgoCapture' "$module"; then
  rm -f "$module"
  fail "$module still carries the instrumentation"
fi
