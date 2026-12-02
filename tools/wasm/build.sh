#!/usr/bin/env bash
#
# Build the wasm payload: the wasm32-unknown-unknown cdylib through
# wasm-pack (target web) for `@interscript/engine-wasm`, plus the
# standalone C-ABI module for non-JS hosts, then the npm package laid out
# around the JS one. This is the ONE build path — CI
# (.github/workflows/wasm-publish.yml) and a local verification run the
# same script, so the tarball a reviewer packs locally is the tarball a
# release publishes.
#
#   tools/wasm/build.sh [OUT_DIR] [VERSION]
#
# OUT_DIR defaults to ./wasm (gitignored: generated payload, never
# committed — it must not leak into a `cargo publish` tarball either).
# VERSION defaults to the crate version in Cargo.toml.
#
# Two modules, one crate, one `Engine`:
#
#   $OUT/engine_bg.wasm        JS: wasm-bindgen glue + the C-ABI exports
#                              (features `wasm,capi`) — the npm payload.
#   $OUT/capi/engine_capi.wasm C-ABI only (feature `capi`): a raw cdylib,
#                              no JS glue — the artifact a wasmtime host
#                              (wasmtime-rb, wasmtime-py) embeds. Not in
#                              the npm `files` set; its channel is the
#                              owner's call (tools/wasm/README.md).
#
# Why the crate-type dance: wasm-pack needs a cdylib, and the crate stays
# rlib-only in the tree because the native release builds are static
# binaries (musl cdylib linking is not something this repo wants to find
# out about in a release job) and because `cargo build`/`cargo test` on
# the host should link exactly what it linked before. The patch is
# applied for this build only and reverted on exit — the same convention
# as parsanol-rs's wasm-publish workflow.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${1:-$ROOT/wasm}"
CRATE_VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$ROOT/Cargo.toml" | head -1)"
VERSION="${2:-$CRATE_VERSION}"
WASM_OPT="${WASM_OPT:-}"

cd "$ROOT"

if ! grep -q 'wasm32-unknown-unknown' <<<"$(rustup target list --installed 2>/dev/null)"; then
  rustup target add wasm32-unknown-unknown
fi

# wasm-opt for the C-ABI module (wasm-pack runs it for the JS one from
# the same binary). PATH first, then the copy wasm-pack downloads into
# its cache on the JS build — set WASM_OPT to pin one.
find_wasm_opt() {
  if [ -n "$WASM_OPT" ]; then
    echo "$WASM_OPT"
    return 0
  fi
  if command -v wasm-opt >/dev/null 2>&1; then
    command -v wasm-opt
    return 0
  fi
  local cached
  for cached in \
    "${XDG_CACHE_HOME:-$HOME/.cache}"/.wasm-pack/wasm-opt-*/bin/wasm-opt \
    "$HOME/Library/Caches/.wasm-pack"/wasm-opt-*/bin/wasm-opt; do
    if [ -x "$cached" ]; then
      echo "$cached"
      return 0
    fi
  done
  return 1
}

sha() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    sha256sum "$1" | cut -d' ' -f1
  fi
}

# --- 1. cdylib, for this build only -------------------------------------
PATCHED=0
restore() {
  if [ "$PATCHED" -eq 1 ]; then
    python3 - "$ROOT/Cargo.toml" <<'PY'
import sys
path = sys.argv[1]
with open(path) as f:
    text = f.read()
text = text.replace('crate-type = ["rlib", "cdylib"]\n', '')
with open(path, "w") as f:
    f.write(text)
PY
  fi
}
trap restore EXIT

python3 - "$ROOT/Cargo.toml" <<'PY'
import sys
path = sys.argv[1]
with open(path) as f:
    text = f.read()
marker = '[lib]\nname = "interscript_rs"\npath = "src/lib.rs"\n'
assert marker in text, "unexpected [lib] section in Cargo.toml"
assert "crate-type" not in text, "Cargo.toml already declares a crate-type"
with open(path, "w") as f:
    f.write(text.replace(marker, marker + 'crate-type = ["rlib", "cdylib"]\n'))
PY
PATCHED=1

# --- 2. the JS module ----------------------------------------------------
# --target web: an ES module + `initSync`/default-`init`, which is the one
# shape that runs unchanged in a browser, a worker isolate, workerd and
# Node (Node uses initSync with pre-read bytes — no fetch for file paths).
# Features `wasm,capi`: the C-ABI exports ride along in the same module,
# so one binary serves JS hosts and any host that reaches the C exports.
wasm-pack build . \
  --target web \
  --out-dir "$OUT" \
  --out-name engine \
  --release \
  --no-default-features \
  --features wasm,capi

# --- 3. the C-ABI module -------------------------------------------------
# Same crate, same Cargo.lock, same window: the `capi` feature alone. A
# plain cargo cdylib — no wasm-bindgen CLI, no glue — then the same
# `wasm-opt -Oz` the JS module gets. A non-JS host loads this file
# directly (`Linker::instantiate` in wasmtime-rb / wasmtime-py); what it
# imports and why is in tools/wasm/README.md ("C ABI").
cargo build --release --target wasm32-unknown-unknown --lib \
  --no-default-features --features capi
WASM_OPT="$(find_wasm_opt)" || {
  echo "wasm-opt not found: install binaryen (brew install binaryen), or set WASM_OPT=/path/to/wasm-opt" >&2
  exit 1
}
mkdir -p "$OUT/capi"
"$WASM_OPT" -Oz "$ROOT/target/wasm32-unknown-unknown/release/interscript_rs.wasm" \
  -o "$OUT/capi/engine_capi.wasm"

restore
PATCHED=0
trap - EXIT

# --- 4. the npm package around the JS module -----------------------------
node "$ROOT/tools/wasm/prepare-pkg.mjs" "$OUT" "$VERSION"

echo
echo "capi module (not in the npm set): $OUT/capi/engine_capi.wasm"
printf '%9s  %s  engine_capi.wasm\n' "$(wc -c <"$OUT/capi/engine_capi.wasm" | tr -d ' ')" "$(sha "$OUT/capi/engine_capi.wasm")"
echo
echo "payload: $OUT"
ls -l "$OUT" "$OUT/capi"
