# `interscript-native` — the magnus binding (spike)

The native Ruby extension for the engine: magnus 0.9 over the same
`interscript` core the C ABI (`src/capi.rs`) and the wasm module use. The
owner's decision (2026-12-04): Ruby reaches the engine through this
binding; the `.wasm` module stays the artifact for Python, Node/browser
and the Cloudflare worker.

Ruby face (module `InterscriptNative`):

```ruby
engine = InterscriptNative::Engine.new
engine.load_map("iso-rus-Cyrl-Latn-9-1995", File.read(path, encoding: "UTF-8"))
engine.transliterate("iso-rus-Cyrl-Latn-9-1995", "Кириллица")   # => "Kirillica"
engine.map_names
engine.has_map?("iso-rus-Cyrl-Latn-9-1995")
engine.info("iso-rus-Cyrl-Latn-9-1995")  # MapInfo as a Hash (7 fields)
engine.transliterate_stage(name, stage, input)
engine.transliterate_lang(name, input, language)
InterscriptNative.version                 # the engine crate version
InterscriptNative.map_dependencies(src)   # { name => alias | nil }
```

Errors are the typed hierarchy: `InterscriptNative::Error < StandardError`
with `ParseError`, `MapNotFoundError`, `DependencyCycleError`,
`UnsupportedError`, `MapLogicError`, `ModelError`, `IoError`.

## Build

```sh
# macOS: Ruby symbols resolve at load time
RUSTFLAGS="-C link-arg=-Wl,-undefined,dynamic_lookup" cargo build --release
cp target/release/libinterscript_native.dylib interscript_native.bundle
ruby magnus_spike.rb <maps_dir> <libs_dir> <rows.jsonl>
```

Linux builds do not need the link flag. Packaging (precompiled platform
gems, rb-sys cross builds) is interscript/interscript-rs#66; the Ruby-side
engine class is interscript/interscript-ruby#892.

## Spike results (2026-12-04, Apple M1 Max, the maps benchmark protocol)

Closure load of the 457-map corpus and replay of the golden capture
(16,322 rows), against the numbers the site's `/benchmarks` page carries
for the same machine and corpus:

| path | corpus load | golden replay | steady RSS |
|---|---|---|---|
| **magnus (this extension)** | **16.9 s** (456/457 — the ML-funcall map, as everywhere) | **63 ms** — 258,000 rows/s, 16,322/16,322 byte-exact | **539 MB** |
| pure-Ruby engine (3.8.5 default) | 131.9 s | 6,631 ms | 1,525 MB |
| wasm-in-Python (the shipped py engine) | 17.6 s | 3,017 ms | 451 MB |
| wasm-in-Ruby (opt-in, not in the matrix) | — | — | — |

The binding is ~7.8× faster than the pure-Ruby parser on the corpus and
~100× on replay, at a third of its steady memory. `var-ara-Arab-Arab-rababa`
loads in none of the engine hosts (an ML funcall map the host serves
through `transliterateAsync`) — same carve-out the benchmark data records.

## Notes for the reviewers

- `unsafe impl Send for Engine` — the engine keeps parsed documents behind
  `Rc`; magnus's typed-data bound requires `Send`, and a Ruby object is only
  reachable with the GVL held, so the impl satisfies the bound without
  permitting cross-thread use.
- The binding calls the Rust API directly (`interscript_rs::Engine`), not
  the C ABI — same core, two binding layers, no marshalling through bytes.
