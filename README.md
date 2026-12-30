# interscript-rs

Rust runtime for [Interscript](https://github.com/interscript) ISC
maps — slice 1 of WO14 (the rust leg of the runtime matrix
rust+ruby+python+ts on parsanol v2).

Parses `.isc` maps through the canonical parsanol grammar
(`grammar/isc.parg`, vendored verbatim from interscript-ruby) and
executes the standard map subset end-to-end:

- parallel stages — both Ruby paths are mirrored: the constraint-free
  tree path (a last-wins char trie, longest match first) and the
  megaregexp fallback (deterministic max-length ordering, first match
  wins) — plus sequential sub rules,
- sub rules with `before` / `after` / `not_before` / `not_after`
  boundary constraints (`before` = lookbehind, `after` = lookahead —
  Ruby `Interscript::Interpreter` parity, including the empty-constraint
  corner: `before ""` is a no-op, `not_before ""` disables the rule),
- `any(...)` classes: string sets, codepoint ranges, nested
  composition, alias references,
- zero-width primitives: `boundary` (Onigmo Unicode-aware `\b`),
  `line_start`, `line_end`, `word_boundary`, plus ASCII `\w`-class
  aliases,
- `capture(...)` groups with `ref(N)` backreferences, numbered in
  regex order after alias expansion,
- alias/dependency resolution: unaliased dependencies are library
  imports (aliases merge into scope); aliased dependencies are
  stage-run targets (`run map.<dep>.stage.<stage>`),
- ISC-WF-1 workflow extension (docs/isc-wf-1.md): W1 named rulesets
  (`ruleset` / `use`, load-time recursive expansion, cycles are load
  errors), W2 `use <ident> [alias.<ruleset>] override { ... }`
  (child-wins on exact from-equality, kept-in-order then overrides),
  and W3 language conditioning (`languages` declaration, `when`
  guards, `transliterate_lang` / CLI `--language`; guards inert
  without a selection, guard-applicable beats unguarded same-from),
- embedded per-map tests, and the stage funcalls `upcase`, `downcase`,
  `title_case` (with `word_separator:` kwarg), `separate`,
  `compose` / `decompose` (NFC / NFD).

## Layout

```
grammar/isc.parg      vendored grammar (provenance below)
src/grammar.rs        parg compile + parse entry (parsanol portable engine)
src/tree.rs           parslet-shaped value tree (arena resolution)
src/builder.rs        tree -> Document (Normalizer+Transform+DocumentBuilder+NodeAdapter parity)
src/document.rs       Document model (stages, sub rules, dependencies)
src/item.rs           Item model (Node::Item parity)
src/stdlib.rs         Stdlib parity: primitives, boundary, funcalls
src/interpreter.rs    stage executor (parallel / sequential / run / funcall passes)
src/program.rs        compiled rule programs + backtracking VM (no host regex engine)
src/engine.rs         source-string runtime: map SOURCES in, no fs/env/paths
                      (Bundle artifact, Engine, dependency-first loading)
src/wasm.rs           wasm32 facade over the engine (@interscript/engine-wasm,
                      feature `wasm`)
src/locate.rs         map resolution over the load path (+ the bundle packer)
src/reverse.rs        Document#reverse parity (reversed stages / rules / names)
src/detector.rs       Interscript.detect parity (rank maps by Levenshtein distance)
src/bin/iscrs.rs      CLI
tools/wasm/           the npm package: build script, manifest, README
tools/wasm-parity/    cross-host parity harness + cold-start measurement
tests/corpus/         vendored semantics maps (Ruby-verified expectations;
                      rs-wf-*.isc pin the ISC-WF-1 constructs)
tests/semantics.rs    semantics suite
tests/wf1.rs          ISC-WF-1 suite (expansion/merge/guard semantics)
tests/corpus_sweep.rs corpus integration (sibling maps checkout)
tests/engine.rs       the source-string engine vs the filesystem runtime
```

Dependencies: `parsanol` (path pin — the same local checkout the
interscript-ruby `tools/isc-parg-check` harness uses, until a
crates.io release exists), `unicode-normalization` (compose/decompose
= NFC/NFD, 79 corpus maps), `unicode-general-category` (Onigmo's
`\b` word-char table: Word = Alphabetic|Mark|Nd|Pc — `std` exposes no
general categories). Each is justified by a runtime-semantics
requirement, not convenience. Slice 2 adds the IMF v1 layer:
`sha2` (SPEC.md C2/C3 digests), `zip` + `serde`/`serde_yaml` +
`serde_json` (artifact zips, metadata/models.yaml, the frozen JSON
vectors), `ureq` (SPEC §2 download channel; rustls), and `ort`
(ONNX Runtime 2.0.0-rc.15, prebuilt ms@1.31.0 binaries; macOS needs
the `.cargo/config.toml` -U link workaround for CoreML EP symbols —
see that file).

## Grammar provenance

`grammar/isc.parg` is copied verbatim from
`interscript/interscript-ruby@34bd8829` `grammar/isc.parg` (WO13
commit `873caf2`, blob `c9d4ffc8`), then extended in place with the
ISC-WF-1 constructs (ruleset / use / override / languages / when,
spec `docs/isc-wf-1.md` in the maps repo). The extension is
parse-additive: no corpus map uses the four new keywords at bare
identifier positions, verified against the 404-map corpus. The
embedded `test isc { accept ... reject ... }`
suite runs under `iscrs grammar-test` and in `cargo test`.

## CLI

```
iscrs transliterate <map_id> <string> [--stage NAME] [--language LANG]
                                                       # Interscript.transliterate parity
iscrs each <map_id> <string> [--stage NAME] [--language LANG]
                                                       # Interscript.transliterate_each parity:
                                                       # one line per member of the any(..)
                                                       # product (first rule varies slowest)
iscrs reverse <map_id> <string> [--stage NAME]         # run the reversed document (Document#reverse)
iscrs detect <source> <destination> [--pattern GLOB] [--multiple]
                                                       # Interscript.detect: rank maps by
                                                       # Levenshtein distance; --pattern
                                                       # filters ids, --multiple lists all
iscrs test <map_id>...                                 # run embedded tests
iscrs test-all [--root DIR] [--limit N] [--json]       # corpus sweep
iscrs parse <file-or-dir>...                           # parse-only
iscrs parse-all [--root DIR] [--json]                  # parse sweep
iscrs grammar-test                                     # the .parg embedded suite
iscrs infer <artifact_zip_or_model_id> <string> [--preserve]
                                                       # IMF v1 greedy decode (ort);
                                                       # or plane-kind K-pass decode
                                                       # (--preserve pins user marks)
iscrs conformance <fixture_file_or_dir> [<artifact_dir>]  # frozen vectors, byte-exact
iscrs bundle [-o FILE] [--compiled] [map_id...]
                                                       # self-contained map bundle
                                                       # (dependency closure; no ids =
                                                       # the whole load path).
                                                       # --compiled writes built
                                                       # documents instead of ISC sources
```

Load path: `--maps DIR` (repeatable), else `$ISCRS_MAPS`
(colon-separated), else the sibling Interscript checkout
(`../maps/maps` + `../maps/libs`). Resolution order per directory is
`.isc` then `.iml` then `.imp` — `Interscript.locate` parity;
legacy `.imp` maps are rejected with a clear error.

`--compiled FILE` (global option) preloads a precompiled bundle before
resolving maps: the maps it carries skip locate + parse, the rest still
load from the load path.

### Precompiled map bundles (the cold-start fast path)

`iscrs bundle --compiled [-o FILE] [map_id...]` writes the same closure
as `iscrs bundle`, but each map is the parsed + built `Document` model
(`interscript-isc-compiled-bundle`, v1 JSON) instead of its ISC source.
Loading it — `Engine::load_compiled_bundle(_json)`,
`Runtime::preload_compiled(_json)`, wasm `loadCompiledBundle`, C ABI
`iscrs_load_compiled_bundle`, CLI `--compiled FILE` — deserializes the
model directly: no ISC parse, no builder pass, no grammar compile. The
compiled-rule / parallel-plan caches are not serialized; they rebuild
lazily on first use (and the constraint-free parallel tree path
compiles nothing). Dependency links travel by name and stay shared as
one `Rc<Document>` per name.

The parse is the whole cold-start cost today: a 30 KiB map is 20–38 ms
of parser CPU; the Hangul closure parses a 290 KiB source whose
`sub` table has 11,172 rules (11,198 lines) for ~280 ms. The artifact
replaces that with deserialization: the nine non-Hangul competitor
benchmark groups land at 0.18–1.05 ms CPU, Hangul at ~7–9 ms CPU
(read 0.4 + artifact parse/preload 2.7 + first transliterate 3.3–4.8:
trie build for the 11,172-rule jamo table and the 343-rule MR
pipeline), from 9.8–37.7 ms / 317 ms. Measurements and method:
[`examples/coldstart.rs`](examples/coldstart.rs). Side effects: none —
the artifact is written only to the explicit `-o` path; no cache
directory is created anywhere.

## WebAssembly: `@interscript/engine-wasm`

The engine ships as a wasm32-unknown-unknown module behind a
**source-string API** — no fs, no env, no paths — so the same binary runs
in a browser, a worker isolate, workerd and Node. Phase 1 of the core-engine
epic (rs#61): the fast engine (rs#62) made consumable everywhere.

- `src/engine.rs` — `Engine`/`Bundle`: the same `parse_isc` → `build` →
  `execute_stage_pub` pipeline the filesystem `Runtime` runs, over map
  sources instead of a load path. Dependency-first bundle loading, per-map
  tolerant with a report.
- `src/wasm.rs` (feature `wasm`) — the wasm-bindgen facade: `Engine` plus
  module-level `loadBundle` / `loadCompiledBundle` / `transliterate` /
  `transliterateEach` / `transliterateReverse` / `runMapTests` /
  `mapDependencies`. `wasm-opt -Oz`,
  **2.43 MiB** (gzip in [tools/wasm/README.md](tools/wasm/README.md)).
- `src/capi.rs` (feature `capi`) — the same engine behind a **C ABI**
  (`iscrs_*`, `extern "C"`), for hosts that embed the module in wasmtime
  rather than JavaScript: Python (interscript-py#59), and Ruby's wasm engine
  (interscript-ruby#886). Ruby's native path does not go through it: the
  interscript gem carries this crate as a cargo dependency behind a magnus
  binding (`ext/interscript_native` in interscript-ruby), the same engine
  linked natively. Same build produces `capi/engine_capi.wasm`
  (no glue) alongside the JS module, which carries the exports too.
  `tests/wasm_capi.rs` instantiates it in wasmtime and replays the
  golden capture — 16 322 rows, 0 deltas against the native engine.
- `iscrs bundle` packs the artifact (map sources, verbatim) — the
  measured decision to ship sources rather than pre-parsed documents, the
  cold-start numbers and the workerd 128 MB budget arithmetic are in
  [tools/wasm/README.md](tools/wasm/README.md). `iscrs bundle --compiled`
  adds the pre-parsed artifact channel (`CompiledBundle`,
  interscript-rs#87) for hosts that want the cold-start fast path.
- Parity is recorded, not asserted: 200 golden rows through native CLI,
  Node, headless Chromium and workerd — one sha256 on all four
  (`tools/wasm-parity/parity.mjs`); the C ABI in wasmtime joins that
  table (`tools/wasm-parity/capi-vs-bindgen.mjs`).

```
tools/wasm/build.sh                                # build ./wasm (gitignored): JS module + capi/engine_capi.wasm
node tools/wasm-parity/parity.mjs all              # native vs node vs browser vs workerd
node tools/wasm-parity/coldstart.mjs --maps 50     # cold start + linear memory
node tools/wasm-parity/capi-vs-bindgen.mjs random  # the C ABI in wasmtime vs the JS glue, byte for byte
cargo test --release --test engine                 # the engine, natively
cargo test --release --test compiled               # precompiled-bundle parity
cargo test --no-default-features --features capi --test wasm_capi   # the C ABI, in wasmtime
```

## Reviewer commands

```
cargo test                                   # vendored suite (hermetic)
cargo run -- grammar-test                    # parg accept/reject suite
cargo run --release -- parse-all ../maps/maps --json
cargo run --release -- test-all  ../maps/maps --json
cargo run --release -- transliterate alalc-bul-Cyrl-Latn-1997 "Кириллица Latin тест"
cargo run --release -- test alalc-ell-Grek-Latn-1997 alalc-ara-Arab-Latn-1997 din-san-Deva-Latn-33904-2018
```

## Status (slice 2, `feat/interscript-rs-slice2`)

- Slice 1 holds: `grammar-test` 8/8; `parse-all ../maps/maps` 401/401;
  `test-all` 10 772 passed / 29 failed (the same 9 maps fail the same
  tests under interscript-ruby).
- **IMF v1 loader** (`src/imf/loader.rs`): zip member verification per
  SPEC.md §3/C3 — format/tokenizer rejection, every `.onnx` member
  checked against the manifest sha256 map, uncovered members refused.
  `src/imf/registry.rs` implements §1/§2/C1/C2: `models.yaml` index
  (`version: 1`, `SECRYST_INDEX`), WO87 rename aliases, cache hits
  re-verified, downloads (single URL, `file://` mirrors, split parts
  verified as they land) installed atomically into `SECRYST_CACHE`.
- **Inference** (`src/imf/infer.rs`): the single-row greedy contract
  (CONFORMANCE.md) — byte+3 ids with trailing EOS, one-row encoder
  calls, greedy argmax until EOS with the 512-step cap — over the
  mockable `InferenceEngine` trait; `ort` sessions implement it.
- **Plane kind** (`src/imf/plane.rs`): the `kind: plane` artifact
  family (models.yaml plane entries) — one ONNX graph maps
  (input_ids, plane_ids) -> per-position class logits, K-pass
  mask-predict decode, per-character majority vote, `--preserve`
  pins the user's own diacritics byte-exactly. Same zip contract as
  the py/ruby/ts runtimes (members or `sha256` table, classes.json,
  manifest-covered graph member — the int8-dynamic shipgate layout
  included); every member sha256-verified before the session.
- **Conformance harness** (`iscrs conformance`): the frozen fixtures
  in `interscript-models/conformance/` run byte-exact:
  - `khm-phonemic-1.0`: **12/12**
  - `tha-phonemic-1.0`: **12/12**
  - `tha-g2p-lex-1.0`: **12/12** (pre-rename id; same zip, resolved by
    its metadata id)
  - plane kinds (`kind: plane` fixtures) run through the plane runtime
    (`run_plane_conformance`) — the same byte-exact comparison.
  fas/urd fixtures reference fp16/larger artifacts not in the local
  cache; the same command resolves them via the index + cache (and
  would download per §2) — not run here.
- **Reverse chains** (`src/reverse.rs`): `Document#reverse` parity for
  the slice-1 subset — stage/rule order reversal, `to upcase`/`to
  downcase` from-tree case swap, boundary-alias hoisting into `to`,
  capture/ref exchange, kor_maybedash, funcall inversion via
  `reverse_function`, `reverse_name`, empty-from rules marked
  reverse_run and skipped by the executor. Every expectation in
  `tests/reverse.rs` was generated with interscript-ruby origin/main
  (fresh clone); Ruby wins. `upcase` funcall reverse is a clean
  Unsupported (the Ruby map omits it and crashes).
- **Reverse-name lookup**: `DSL.parse` parity — `Runtime` and `Engine`
  resolve a map id that is not on the load path / not loaded through
  `Document.reverse_name` and run the reversed document
  (`alalc-bul-Latn-Cyrl-1997` → the `Cyrl-Latn` map run reversed). A
  name with neither spelling is `MapNotFound` under the requested
  spelling.
- **Detector** (`src/detector.rs`): `Interscript.detect` / TS
  `detectInMaps` parity — every candidate map runs over the source,
  Levenshtein distance to the destination, ranked ascending; a map
  that fails to load or run is skipped. `Runtime::detect(source,
  destination, map_pattern)` scans the load path's system maps `.isc`
  outside `libs`; `Engine::detect` scans the loaded maps.

## Conformance plan

Slice 1 pinned semantics against the Ruby interpreter directly (the
conformance-proven runtime): every vendored test expectation in
`tests/corpus/` was verified against `interscript-ruby` before being
committed, and the corpus sweeps run the maps corpus's own embedded
tests.

Slice 2 binds the runtime to BOTH fixture layers: the frozen ISC-map
semantics (slice 1, `tests/corpus/`) and the frozen IMF model vectors
(`interscript-models/conformance/`, byte-exact through the ort
inference path — counts above). Reviewer commands:

```
cargo run --release -- conformance \
  ../interscript-models/conformance/khm-phonemic-vectors.json \
  ~/.cache/secryst/models
cargo run --release -- conformance \
  ../interscript-models/conformance/tha-phonemic-vectors.json \
  ~/.cache/secryst/models
cargo run --release -- infer \
  ~/.cache/secryst/models/khm-phonemic-1.0/khm-phonemic-1.0.zip "ភាសាវិទូ"
```

Artifacts are never committed; they resolve from `SECRYST_CACHE`
(`~/.cache/secryst`, the shared layout) or an explicit artifact dir,
sha256-verified against `models.yaml` before use.

## Map-level ML: `rababa config:` capability matrix

`rababa config: "<key>"` resolves `<key>` in two steps (the contract in
`interscript-models/SPEC.md` §6):

1. a registered legacy config (`"200"`) runs the CBHG model unchanged;
2. otherwise a key shaped like an IMF model id (`-`-separated,
   `[A-Za-z0-9._-]`) resolves through the `models.yaml` index
   (`SECRYST_INDEX` / `SECRYST_CACHE`, verified cache hit or
   sha256-verified download — never a bare URL). The artifact's
   `metadata.yaml` picks the runtime: `kind: plane` runs the K-pass plane
   model (vocalize from scratch), everything else the IMF v1 greedy
   decode (the `iscrs infer` run). Precision is part of the model id
   (`-fp16`, `int8static`, …); the §3 artifact contract still applies.

Unshaped keys keep the legacy `no rababa config registered under "…"`
error without touching the index.

| build | `rababa config: "200"` | `rababa config: "<model-id>"` | `rababa_reverse` |
|---|---|---|---|
| native default (`ml` + `fetch`, `iscrs` CLI) | yes (provisions the CBHG model) | yes — plane or IMF v1, verified index channel | yes |
| `--no-default-features`, `wasm32` (`wasm`, `capi`), embedded hosts | `Unsupported` (named error) | `Unsupported` (named error) | yes (deterministic, no model) |

## Known gaps (slice 2)

- **Batched/beam decode and KV-cache decode are not implemented** —
  the artifact contract is single-row greedy (WO51), and both fixture
  families are `decoder: plain`; `decoder-kv.onnx` members load but
  decode through the plain graph.
- fp16 artifacts load and verify but the greedy loop reads logits as
  f32; fp16 graph outputs cast on extraction — fas/urd fp16 families
  unrun locally (artifacts not cached).
- `iscrs infer` decodes with the SPEC §4 token table; the conformance
  harness uses the fixture generator's byte rule (`max(0, t-3)`); on
  the proven families the two agree (no pad/unk argmax observed).
- Reverse: sub-rule `priority:` is not modeled (the slice-1 Sub has no
  priority field); reverse of `repeat` items in to-upcase/downcase
  subs and of boundary hoisting that consumes a whole from-group
  raise Unsupported where Ruby crashes (NoMethodError).
- `rababa config: "200"` runs the Rababa Arabic diacritizer
  (`imf::rababa`, a port of the `rababa` gem 0.1.1 — the encoder,
  haraqat and reconcile tables, the fixed-shape `[batch_size, max_len]`
  model, the `each_with_index.max` tie-break). The ONNX model is
  provisioned the way the Ruby runtime provisions it (`RABABA_DATA`,
  then the system share directories, as `model-<config>.onnx`) and is
  verified against a pinned sha256 (the release carries no sidecar).
  Any other config key shaped like an IMF model id (`ara-vocalized-2.0`,
  `ara-vocalized-small-int8static-2.1`, …) resolves through the
  models.yaml registry (`SECRYST_INDEX` / `SECRYST_CACHE`): the
  verified artifact loads once per process and runs as its kind — plane
  models through the K-pass plane runtime, IMF v1 encoder-decoders
  through the same greedy decode as `iscrs infer`.
  Without the `ml` feature it is a clean `Unsupported`. The reversed
  document's `rababa_reverse` (harakat stripping) is deterministic.
  `secryst` is not an ISC stage directive.
- The `upcase` stage directive parses (the grammar accepts it) but is
  rejected at runtime — the Ruby runtime crashes on it too
  (`Stdlib::Functions` has no `upcase`).
- Metadata is extracted best-effort (it is inert for
  transliteration).
- Legacy `.imp` maps (Ruby-DSL) are out of scope; `.isc`/`.iml` only.
- `--stage` runs a whole named stage; the `each:` enumerator mode of
  the Ruby interpreter (Fiber-based ambiguity enumeration) is not
  implemented.
