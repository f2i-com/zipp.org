#!/usr/bin/env bash
# Conservative, measured post-processing. Full builds require raw savings
# without Brotli growth; Lite explicitly opts into a bounded Brotli tradeoff.
# The same pipeline is used by local variants and release packaging.
set -euo pipefail
root="$(cd "$(dirname "$0")" && pwd)"
case "$(wasm-opt --version)" in
  'wasm-opt version 125' | 'wasm-opt version 125 (version_125)') ;;
  *) echo 'Install the measured optimizer: npm install --global binaryen@125.0.0' >&2; exit 1 ;;
esac
input="${1:?usage: optimize-wasm.sh MODULE.wasm [--prefer-raw-size]}"
work="$(mktemp -d "${input}.opt.XXXXXX")"
trap 'rm -rf -- "$work"' EXIT
features=(--enable-bulk-memory --enable-multivalue --enable-mutable-globals
  --enable-nontrapping-float-to-int --enable-reference-types --enable-sign-ext)
# Remove unused arguments before propagating constants. Each fold exposes
# new local assignments and common tails for the following cleanup.
cleanup=(--precompute-propagate --rse --vacuum)
fold=("${cleanup[@]}" --code-folding -O1)
# The full module benefits from sharing similar bodies. Re-run DAE and
# fold after merging to clean up arguments introduced by the new wrappers.
extra=(--merge-similar-functions --dae)
refine=()
single_caller=34
last_level=-Os
levels=(--shrink-level=2 --optimize-level=2)
branches=(--remove-unused-brs --merge-blocks --vacuum)
locals=(--merge-locals --simplify-locals-nostructure --vacuum)
finish=("${levels[@]}" --merge-blocks --simplify-locals-nostructure --rse --vacuum --code-folding)
optimized="$work/optimized.wasm"
if [[ ${2:-} == --prefer-raw-size ]]; then
  # Lite's interpreter is faster without the extra calls from merging.
  extra=(--gufa-optimizing)
  refine=(--dae-optimizing --duplicate-function-elimination --vacuum)
  single_caller=14
  last_level=-O1
  finish+=("${branches[@]}")
fi
finish+=("${locals[@]}" --reorder-locals --optimize-stack-ir)
wasm-opt "$input" --dae "${cleanup[@]}" -O1 "${fold[@]}" "${fold[@]}" "${extra[@]}" "${fold[@]}" --reorder-functions \
  "${features[@]}" -o "$optimized"
# Limit duplication to tiny wrappers. Inlining small single-use helpers
# also exposes common tails. Use -Os for the last Full pass. Lite keeps
# -O1 here to limit the cost of extra function calls.
wasm-opt "$optimized" "${levels[@]}" "${refine[@]}" --inlining --always-inline-max-function-size=1 \
  --one-caller-inline-max-function-size="$single_caller" "${cleanup[@]}" --code-folding "$last_level" --reorder-functions \
  "${features[@]}" -o "$work/refined.wasm"
# The temporary names that carry the order are not kept.
node "$root/tests/node/order-functions.cjs" "$work/refined.wasm" "$work/keyed.wasm" "${@:2}"
wasm-opt "$work/keyed.wasm" --reorder-functions-by-name --strip-debug "${finish[@]}" "${features[@]}" \
  -o "$work/ordered.wasm"
# The emitted stack form exposes more redundant branches in Full. Read
# it back before the last cleanup so the block and local passes see them.
if [[ ${2:-} != --prefer-raw-size ]]; then
  wasm-opt "$work/ordered.wasm" "${levels[@]}" "${branches[@]}" \
    --simplify-locals-nostructure --code-folding --merge-locals --optimize-stack-ir \
    "${features[@]}" -o "$work/cleaned.wasm"
  mv "$work/cleaned.wasm" "$work/ordered.wasm"
fi
# Shorten comparisons, numeric literals and repeated arguments to trap helpers.
node "$root/tests/node/hoist-constants.cjs" "$work/ordered.wasm" "$work/candidate.wasm" "${@:2}"
node "$root/tests/node/select-smaller-wasm.cjs" "$input" "$work/candidate.wasm" "${@:2}"
node "$root/tests/node/check-wasm-memory.cjs" "$input"
