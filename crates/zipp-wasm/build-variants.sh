#!/usr/bin/env bash
# Build the zipp-wasm artifacts with the README's exact post-processing, and
# print their raw and Brotli sizes side by side:
#
#   lite        JavaScript core without Intl, Temporal, Python or Torch, built
#               with a profile (pgo-build.sh), as releases ship it
#   lite-plain  the same without the profile: smaller and slower, one build
#               instead of two, and no llvm-tools component needed
#   javascript  JavaScript only (the shipped default)
#   typescript  JavaScript + TypeScript (types read and dropped)
#   python      JavaScript + Python, without the torch package
#   torch       the torch package for `python`: zipp_torch.wasm + its loader
#   all         JavaScript + Python with torch built in (python + torch in one)
#   interop     `all` plus the trusted Python/JavaScript interop
#
#   cd crates/zipp-wasm
#   ./build-variants.sh              # javascript and all, into dist/<variant>/
#   ./build-variants.sh python torch # any of the above
#
# Each engine variant is built in its own target directory so the feature
# switch does not thrash one incremental cache, and each `dist/<variant>/` is
# a complete `wasm-bindgen --target web` package plus a `.wasm.br` for
# `Content-Encoding: br` serving. `dist/torch/` holds zipp_torch.wasm (+ .br)
# and zipp_torch.js. Requires the pinned wasm-bindgen CLI (see README.md);
# Binaryen 125 is required (`npm install -g binaryen@125.0.0`); `brotli` is
# optional (sizes fall back to node's zlib).
set -euo pipefail
cd "$(dirname "$0")"

TARGET=wasm32-unknown-unknown
RUSTFLAGS="${RUSTFLAGS:--C link-arg=--max-memory=1073741824 -C link-arg=-zstack-size=16777216}"
# The same flags, plus the source-path remapping that keeps this machine's
# directories out of the module (see remap-paths.sh). cargo reads the encoded
# variable in preference to RUSTFLAGS.
# shellcheck disable=SC2086
ENGINE_RUSTFLAGS="$(bash ./remap-paths.sh +1.92.0 $RUSTFLAGS)"
# pgo-build.sh takes the flags themselves: it adds its own to them.
LITE_RUSTFLAGS="$RUSTFLAGS"
TORCH_RUSTFLAGS="$(bash ./remap-paths.sh +1.92.0 -C link-arg=--strip-all)"
unset RUSTFLAGS

declare -A FEATURES=(
  [lite]="--features lite"
  [lite-plain]="--features lite"
  [javascript]=""
  [typescript]="--features typescript"
  [python]="--features python-base"
  [php]="--features php"
  [rust]="--features rust"
  [all]="--features python"
  [interop]="--features python-js-interop"
  [torch]=""
)
variants=("$@")
[ ${#variants[@]} -eq 0 ] && variants=(javascript all)

for v in "${variants[@]}"; do
  [ -n "${FEATURES[$v]+x}" ] || { echo "unknown variant '$v' (lite | lite-plain | javascript | typescript | python | torch | all | interop)" >&2; exit 2; }
done

compress() {
  if command -v brotli >/dev/null 2>&1; then
    brotli -q 11 -f -o "$1.br" "$1"
  else
    node -e 'const z=require("zlib"),f=require("fs");f.writeFileSync(process.argv[2],z.brotliCompressSync(f.readFileSync(process.argv[1]),{params:{[z.constants.BROTLI_PARAM_QUALITY]:11}}))' \
      "$1" "$1.br"
  fi
}

sizes=()
for v in "${variants[@]}"; do
  out="dist/$v"
  if [ "$v" = torch ]; then
    # The package module: no wasm-bindgen (it has no imports); the linker
    # strips every custom section (names, producers, target_features).
    echo "=== torch: cargo build --release --target $TARGET (torch/)"
    CARGO_ENCODED_RUSTFLAGS="$TORCH_RUSTFLAGS" \
      cargo +1.92.0 build --locked --release --target "$TARGET" --manifest-path torch/Cargo.toml --target-dir torch/target
    rm -rf "$out"
    mkdir -p "$out"
    cp "torch/target/$TARGET/release/zipp_torch.wasm" "$out/zipp_torch.wasm"
    cp torch/zipp_torch.js "$out/zipp_torch.js"
    compress "$out/zipp_torch.wasm"
    sizes+=("$v $(wc -c < "$out/zipp_torch.wasm") $(wc -c < "$out/zipp_torch.wasm.br")")
    continue
  fi
  profile=release
  opt_flags=()
  case "$v" in lite | lite-plain) profile=lite opt_flags=(--prefer-raw-size) ;; esac
  if [ "$v" = lite ]; then
    echo "=== $v: pgo-build.sh"
    # shellcheck disable=SC2086
    bash ./pgo-build.sh "target/variants/$v" $LITE_RUSTFLAGS
  else
    echo "=== $v: cargo build --profile $profile --target $TARGET ${FEATURES[$v]}"
    # shellcheck disable=SC2086
    CARGO_ENCODED_RUSTFLAGS="$ENGINE_RUSTFLAGS" \
      cargo +1.92.0 build --locked --profile "$profile" --target "$TARGET" --target-dir "target/variants/$v" ${FEATURES[$v]}
  fi
  rm -rf "$out"
  wasm-bindgen --target web --out-dir "$out" \
    --remove-name-section --remove-producers-section \
    "target/variants/$v/$TARGET/$profile/zipp_wasm.wasm"
  node tests/node/strip-target-features.cjs "$out/zipp_wasm_bg.wasm" "$out/zipp_wasm_bg.stripped.wasm"
  mv "$out/zipp_wasm_bg.stripped.wasm" "$out/zipp_wasm_bg.wasm"
  ZIPP_WASM_PRECOMPRESS=1 bash optimize-wasm.sh "$out/zipp_wasm_bg.wasm" "${opt_flags[@]}"
  node tests/node/check-wasm-memory.cjs "$out/zipp_wasm_bg.wasm"
  sizes+=("$v $(wc -c < "$out/zipp_wasm_bg.wasm") $(wc -c < "$out/zipp_wasm_bg.wasm.br")")
done

echo
printf '%-12s %14s %14s\n' variant raw brotli-11
for s in "${sizes[@]}"; do
  # shellcheck disable=SC2086
  set -- $s
  printf '%-12s %14s %14s\n' "$1" "$2" "$3"
done
