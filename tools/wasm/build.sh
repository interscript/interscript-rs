#!/usr/bin/env bash
#
# Build the `@interscript/engine-wasm` payload: the wasm32-unknown-unknown
# cdylib through wasm-pack (target web), then the npm package laid out
# around it. This is the ONE build path — CI (.github/workflows/
# wasm-publish.yml) and a local verification run the same script, so the
# tarball a reviewer packs locally is the tarball a release publishes.
#
#   tools/wasm/build.sh [OUT_DIR] [VERSION]
#
# OUT_DIR defaults to ./wasm (gitignored: generated payload, never
# committed — it must not leak into a `cargo publish` tarball either).
# VERSION defaults to the crate version in Cargo.toml.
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

cd "$ROOT"

if ! grep -q 'wasm32-unknown-unknown' <<<"$(rustup target list --installed 2>/dev/null)"; then
  rustup target add wasm32-unknown-unknown
fi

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

# --- 2. the wasm module --------------------------------------------------
# --target web: an ES module + `initSync`/default-`init`, which is the one
# shape that runs unchanged in a browser, a worker isolate, workerd and
# Node (Node uses initSync with pre-read bytes — no fetch for file paths).
wasm-pack build . \
  --target web \
  --out-dir "$OUT" \
  --out-name engine \
  --release \
  --no-default-features \
  --features wasm

restore
PATCHED=0
trap - EXIT

# --- 3. the npm package around it ---------------------------------------
node "$ROOT/tools/wasm/prepare-pkg.mjs" "$OUT" "$VERSION"

echo
echo "payload: $OUT"
ls -l "$OUT"
