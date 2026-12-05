# `interscript-native` — the magnus binding

The native Ruby extension for the engine: magnus 0.9 over the same
`interscript` core the wasm module and the C ABI use. The owner's decision
(2026-12-04): Ruby reaches the engine through this binding; the `.wasm`
module stays the artifact for Python, Node/browser and the Cloudflare
worker. The Ruby-side engine class is `Interscript::NativeEngine`
(interscript-ruby#892).

## Installing

```sh
gem install interscript-native      # a precompiled gem for the platform, or the source
```

`gem install interscript` does not pull it; the Ruby gem's native engine is
selected by name (interscript-ruby#893 flips the default).

## Packaging

The gemspec is at the repository root (`interscript-native.gemspec`): a
source install compiles the binding AND the core it wraps, so the gem ships
both crates' sources and the workspace lock — and a gem cannot package
files above its gemspec.

- `extconf.rb` (this directory) builds through `rb_sys/mkmf`: cargo builds
  `Cargo.toml` here against `../Cargo.toml`, nothing else.
- The crate is a workspace member, so the kernel has ONE `Cargo.lock`: the
  binding builds the engine's own dependency set (the first build had
  resolved a different parsanol from a lock of its own), and `cargo
  metadata` at the root finds the crate — what the cross build asks for.
  Root builds are unchanged; `cargo package` strips the workspace table and
  the member directory from the published crate.
- `Cargo.toml` takes the core with `default-features = false`, as the wasm
  module builds it: `ml` (ONNX Runtime) and `fetch` are CLI-only, and ort
  has no prebuilt binaries for every platform gem.
- `.github/workflows/native-gem.yml` cross-builds one gem per platform with
  `oxidize-rb/actions/cross-gem` (`rake native:<platform> gem`, defined by
  `RbSys::ExtensionTask` in the root Rakefile). Each platform gem carries
  ONE BINARY PER RUBY MINOR (`ruby/lib/3.3/`, `/3.4/`, `/4.0/`): measured,
  a binary built against Ruby 3.3 loaded on 3.4 but failed on 4.0 (and on
  3.4 under Windows), so the stable API does not carry one binary across
  the majors. rake-compiler stamps each gem with the Ruby range it was
  built for, and the smoke matrix installs every gem on each of its Rubies
  on the platform's own runner. `ruby/lib/interscript_native.rb` picks the
  binary for the running Ruby; a source install has a single binary.
  `smoke.rb` is a dependency pair from `tests/corpus`, with the expected
  output stated in the script. A tag `interscript-native-v<version>` (the
  owner's) releases every gem through rubygems.org trusted publishing.

```sh
bundle exec rake build      # the source gem into pkg/
bundle exec rake compile    # the extension into ruby/lib/ (needs cargo)
bundle exec rake smoke      # the installed gem through the corpus pair
```

## Ruby face (module `InterscriptNative`)

```ruby
engine = InterscriptNative::Engine.new
engine.load_map("iso-rus-Cyrl-Latn-9-1995", File.read(path, encoding: "UTF-8"))
engine.transliterate("iso-rus-Cyrl-Latn-9-1995", "Кириллица")   # => "Kirillica"
engine.map_names
engine.has_map?("iso-rus-Cyrl-Latn-9-1995")
engine.info("iso-rus-Cyrl-Latn-9-1995")  # MapInfo as a Hash (7 fields)
engine.transliterate_stage(name, stage, input, language)
engine.transliterate_lang(name, input, language)
engine.run_map_tests(name)               # { "passed" => n, "failed" => n, "failures" => [] }
InterscriptNative.version                 # the engine crate version
InterscriptNative.map_dependencies(src)   # { name => alias | nil }
```

Errors are the typed hierarchy: `InterscriptNative::Error < StandardError`
with `ParseError`, `MapNotFoundError`, `DependencyCycleError`,
`UnsupportedError`, `MapLogicError`, `ModelError`, `IoError`.

## Measured (interscript-rs#67 — Apple M1 Max, Ruby 4.0.7, 465 maps, 16,322 golden rows)

| path | corpus load | golden replay | steady RSS | first call, cold |
|---|---|---|---|---|
| **native (this extension)** | **21.3 s** | **76 ms** — 215,000 rows/s, byte-exact | 541 MB | **50 ms** |
| wasm module (wasmtime-rb) | 20.6 s | 163 ms — 100,000 rows/s | **442 MB** | 380 ms |
| Regexp executor (pure Ruby) | 170.6 s | 12,857 ms — 1,270 rows/s | 1,064 MB | 133 ms |

Corpus parse ties (both run parsanol); the binding replays 2.1× faster than
wasm-in-Ruby and starts 7.6× faster (wasmtime boots for 330 ms before the
first map is read), at 100 MB more steady memory. `var-ara-Arab-Arab-rababa`
(an ML funcall map) loads in none of the engine hosts — the host serves it.

## Notes for the reviewers

- `unsafe impl Send for Engine` — the engine keeps parsed documents behind
  `Rc`; magnus's typed-data bound requires `Send`, and a Ruby object is only
  reachable with the GVL held, so the impl satisfies the bound without
  permitting cross-thread use.
- The binding calls the Rust API directly (`interscript_rs::Engine`), not
  the C ABI — same core, two binding layers, no marshalling through bytes.
- `magnus_spike.rb` is the first measurement script; `smoke.rb` is the test
  every built gem passes.
