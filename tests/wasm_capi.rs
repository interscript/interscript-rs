//! The C ABI (`src/capi.rs`) instantiated in **wasmtime** — the way a
//! non-JS host embeds it (wasmtime-rb, wasmtime-py: interscript-ruby#886,
//! interscript-py#59). The acceptance test for the ABI: no wasm-bindgen
//! glue, no JS, an engine loaded and driven through raw exports.
//!
//! Two modules, both from `tools/wasm/build.sh`:
//!
//! * `wasm/capi/engine_capi.wasm` (feature `capi`) — the artifact a
//!   wasmtime host embeds.
//! * `wasm/engine_bg.wasm` (features `wasm,capi`) — the shipped JS module,
//!   driven here through its C exports with the JS glue's imports stubbed
//!   by role: proof that one binary serves both host families and that
//!   the C-ABI path reaches none of the glue's JS values.
//!
//! Both modules still import wasm-bindgen's runtime for one reason
//! outside this crate: parsanol enables `getrandom/wasm_js` on wasm32,
//! and the engine's parse path seeds its hashers through it. So the
//! import object a host supplies is SMALL AND FIXED IN KIND — every import
//! is stubbed generically below, by role, and the test records which ones
//! the engine actually calls. The full story, with the fix, is in
//! `tools/wasm/README.md` ("C ABI").
//!
//! Legs:
//!
//! 1. instantiation + the export surface;
//! 2. the vendored corpus (`tests/corpus`), every embedded-test input,
//!    C ABI vs the native engine, byte for byte — hermetic;
//! 3. the status codes and `last_error` across the FFI;
//! 4. a bounded random-input comparison, C ABI vs native (3 000 rows) —
//!    hermetic; the rows are dumped for `tools/wasm-parity/capi-vs-bindgen.mjs`
//!    when `ISCRS_CAPI_DUMP` is set;
//! 5. the frozen golden capture through the C ABI (needs the sibling maps
//!    checkout — skips otherwise, the convention of `tests/engine.rs`);
//! 6. the WO20 edge cases (`.fz-wo20/cases`) through the C ABI vs native
//!    when `ISCRS_FUZZ_CASES` points at them;
//! 7. the shipped JS module, through its C exports, vs the native engine.
//!
//! Missing modules skip loudly: `tools/wasm/build.sh` builds them. Gated
//! on the `capi` feature, like the module it exercises — the default
//! `cargo test` is unchanged.

#![cfg(feature = "capi")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use interscript_rs::engine::{Bundle, Engine as Native};
use wasmtime::{Caller, Config, Engine as WasmEngine, ExternType, Instance, Linker, Memory, Module, Store, Val};

const CORPUS: &str = "tests/corpus";
const GOLDEN: &str = "tests/golden/isc-wf0.jsonl";
const EXPORTS: [&str; 21] = [
    "iscrs_version",
    "iscrs_engine_new",
    "iscrs_engine_free",
    "iscrs_alloc",
    "iscrs_free",
    "iscrs_load_bundle",
    "iscrs_load_compiled_bundle",
    "iscrs_load_map",
    "iscrs_last_load_report",
    "iscrs_transliterate",
    "iscrs_transliterate_lang",
    "iscrs_transliterate_stage",
    "iscrs_transliterate_each",
    "iscrs_transliterate_reverse",
    "iscrs_transliterate_reverse_stage",
    "iscrs_map_count",
    "iscrs_has_map",
    "iscrs_map_names",
    "iscrs_map_info",
    "iscrs_run_map_tests",
    "iscrs_last_error",
];

const OK: i32 = 0;
const PARTIAL: i32 = 1;
const ERR_INVALID_ARGUMENT: i32 = -1;
const ERR_ENGINE: i32 = -2;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn capi_module_path() -> PathBuf {
    std::env::var_os("ISCRS_CAPI_WASM")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir().join("wasm/capi/engine_capi.wasm"))
}

fn js_module_path() -> PathBuf {
    std::env::var_os("ISCRS_WASM_JS")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir().join("wasm/engine_bg.wasm"))
}

fn read_module(path: &Path) -> Option<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            eprintln!("skip: no wasm module at {} ({e}); tools/wasm/build.sh builds it", path.display());
            None
        }
    }
}

// ----------------------------------------------------------------------
// A host, the way wasmtime-rb / wasmtime-py would write one
// ----------------------------------------------------------------------

/// Which imported functions the module called, and how often.
type Calls = Arc<Mutex<BTreeMap<String, usize>>>;

/// One instantiated module: the store, the instance, its memory.
struct Host {
    store: Store<()>,
    instance: Instance,
    memory: Memory,
    calls: Calls,
    imports: Vec<String>,
}

impl Host {
    /// Compile and instantiate `wasm` with every import stubbed by role.
    fn instantiate(wasm: &[u8]) -> Host {
        let mut config = Config::new();
        // The module is already `wasm-opt -Oz`; cranelift at `Speed` costs
        // a few more seconds of compile and buys back far more on the
        // whole-corpus legs.
        config.cranelift_opt_level(wasmtime::OptLevel::Speed);
        // The shipped JS module carries externref (the wasm-bindgen CLI
        // pass leaves them in); the capi-only module does not need it.
        config.wasm_gc(true);
        let engine = WasmEngine::new(&config).expect("wasmtime engine");
        let module = Module::from_binary(&engine, wasm).expect("module compiles");

        let calls: Calls = Arc::new(Mutex::new(BTreeMap::new()));
        let mut linker: Linker<()> = Linker::new(&engine);
        let mut imports = Vec::new();
        for import in module.imports() {
            let ExternType::Func(ty) = import.ty() else {
                panic!("unexpected {} import {}", kind(&import.ty()), import.name());
            };
            imports.push(format!("{}::{} {}", import.module(), import.name(), ty));
            let name = import.name().to_string();
            let role = role_of(&name);
            let counter = Arc::clone(&calls);
            linker
                .func_new(import.module(), import.name(), ty, move |caller, args, results| {
                    *counter.lock().unwrap().entry(name.clone()).or_default() += 1;
                    stub(&role, caller, args, results)
                })
                .expect("define import");
        }

        let mut store = Store::new(&engine, ());
        let instance = linker.instantiate(&mut store, &module).expect("instantiates with the stub object");
        let memory = instance.get_memory(&mut store, "memory").expect("linear memory");
        Host { store, instance, memory, calls, imports }
    }

    fn func(&mut self, name: &str) -> wasmtime::Func {
        self.instance.get_func(&mut self.store, name).unwrap_or_else(|| panic!("export {name}"))
    }

    /// How often each import was called so far.
    fn call_counts(&self) -> BTreeMap<String, usize> {
        self.calls.lock().unwrap().clone()
    }

    /// `iscrs_alloc(len)`, then the bytes written in — the input protocol.
    fn put(&mut self, bytes: &[u8]) -> (i32, i32) {
        let ptr = self.alloc(bytes.len() as i32);
        if !bytes.is_empty() {
            self.memory.write(&mut self.store, ptr as usize, bytes).expect("write input");
        }
        (ptr, bytes.len() as i32)
    }

    fn alloc(&mut self, len: i32) -> i32 {
        let f: wasmtime::TypedFunc<i32, i32> = self.func("iscrs_alloc").typed(&self.store).unwrap();
        f.call(&mut self.store, len).expect("iscrs_alloc")
    }

    fn free(&mut self, ptr: i32, len: i32) {
        let f: wasmtime::TypedFunc<(i32, i32), ()> = self.func("iscrs_free").typed(&self.store).unwrap();
        f.call(&mut self.store, (ptr, len)).expect("iscrs_free");
    }

    /// Read a `(ptr, len)` pair the module wrote into `cell` and copy
    /// the bytes out, then release the buffer. Memory is re-read after
    /// the call that may have grown it — never cached.
    fn take(&mut self, cell: i32) -> String {
        let ptr = self.read_u32(cell);
        let len = self.read_u32(cell + 4);
        if ptr == 0 {
            assert_eq!(len, 0, "a null pointer is only ever returned with length 0");
            return String::new();
        }
        let bytes = self.read(ptr as usize, len as usize).to_vec();
        self.free(ptr, len as i32);
        String::from_utf8(bytes).expect("outputs are UTF-8")
    }

    fn read(&self, offset: usize, len: usize) -> &[u8] {
        &self.memory.data(&self.store)[offset..offset + len]
    }

    fn read_u32(&self, offset: i32) -> i32 {
        i32::from_le_bytes(self.read(offset as usize, 4).try_into().unwrap())
    }

    // --- typed exports -------------------------------------------------

    fn version(&mut self) -> String {
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32), i32> =
            self.func("iscrs_version").typed(&self.store).unwrap();
        assert_eq!(f.call(&mut self.store, (cell, cell + 4)).unwrap(), OK);
        self.take(cell)
    }

    fn engine_new(&mut self) -> i32 {
        let f: wasmtime::TypedFunc<(), i32> = self.func("iscrs_engine_new").typed(&self.store).unwrap();
        f.call(&mut self.store, ()).expect("engine")
    }

    fn engine_free(&mut self, engine: i32) {
        let f: wasmtime::TypedFunc<i32, ()> = self.func("iscrs_engine_free").typed(&self.store).unwrap();
        f.call(&mut self.store, engine).expect("free engine");
    }

    fn load_bundle(&mut self, engine: i32, json: &[u8]) -> i32 {
        let (ptr, len) = self.put(json);
        let f: wasmtime::TypedFunc<(i32, i32, i32), i32> =
            self.func("iscrs_load_bundle").typed(&self.store).unwrap();
        let rc = f.call(&mut self.store, (engine, ptr, len)).expect("no trap");
        self.free(ptr, len);
        rc
    }

    fn load_map(&mut self, engine: i32, name: &[u8], src: &[u8]) -> i32 {
        let (np, nl) = self.put(name);
        let (sp, sl) = self.put(src);
        let f: wasmtime::TypedFunc<(i32, i32, i32, i32, i32), i32> =
            self.func("iscrs_load_map").typed(&self.store).unwrap();
        let rc = f.call(&mut self.store, (engine, np, nl, sp, sl)).expect("no trap");
        self.free(np, nl);
        self.free(sp, sl);
        rc
    }

    fn last_load_report(&mut self, engine: i32) -> String {
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32), i32> =
            self.func("iscrs_last_load_report").typed(&self.store).unwrap();
        assert_eq!(f.call(&mut self.store, (engine, cell, cell + 4)).unwrap(), OK);
        self.take(cell)
    }

    fn map_count(&mut self, engine: i32) -> i32 {
        let f: wasmtime::TypedFunc<i32, i32> = self.func("iscrs_map_count").typed(&self.store).unwrap();
        f.call(&mut self.store, engine).expect("count")
    }

    fn has_map(&mut self, engine: i32, name: &[u8]) -> i32 {
        let (np, nl) = self.put(name);
        let f: wasmtime::TypedFunc<(i32, i32, i32), i32> =
            self.func("iscrs_has_map").typed(&self.store).unwrap();
        let rc = f.call(&mut self.store, (engine, np, nl)).expect("no trap");
        self.free(np, nl);
        rc
    }

    fn map_names(&mut self, engine: i32) -> String {
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32), i32> =
            self.func("iscrs_map_names").typed(&self.store).unwrap();
        assert_eq!(f.call(&mut self.store, (engine, cell, cell + 4)).unwrap(), OK);
        self.take(cell)
    }

    fn map_info(&mut self, engine: i32, name: &[u8]) -> Result<String, i32> {
        let (np, nl) = self.put(name);
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32, i32, i32), i32> =
            self.func("iscrs_map_info").typed(&self.store).unwrap();
        let rc = f.call(&mut self.store, (engine, np, nl, cell, cell + 4)).expect("no trap");
        self.free(np, nl);
        if rc == OK {
            Ok(self.take(cell))
        } else {
            Err(rc)
        }
    }

    fn last_error(&mut self, engine: i32) -> String {
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32), i32> =
            self.func("iscrs_last_error").typed(&self.store).unwrap();
        assert_eq!(f.call(&mut self.store, (engine, cell, cell + 4)).unwrap(), OK);
        self.take(cell)
    }

    /// The out-parameter protocol around the three transliteration
    /// exports: inputs in, `(ptr, len)` out, the bytes copied out and
    /// the buffer released. `Err(code)` carries the status; the message
    /// is then read with [`Host::last_error`].
    fn transliterate(&mut self, engine: i32, map: &[u8], text: &[u8]) -> Result<String, i32> {
        let (mp, ml) = self.put(map);
        let (tp, tl) = self.put(text);
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32, i32, i32, i32, i32), i32> =
            self.func("iscrs_transliterate").typed(&self.store).unwrap();
        let rc = f
            .call(&mut self.store, (engine, mp, ml, tp, tl, cell, cell + 4))
            .expect("no trap");
        self.free(mp, ml);
        self.free(tp, tl);
        if rc == OK {
            Ok(self.take(cell))
        } else {
            Err(rc)
        }
    }

    /// `iscrs_transliterate_stage` with a language selection: the full
    /// signature, every pointer pair exercised.
    fn transliterate_stage(
        &mut self,
        engine: i32,
        map: &[u8],
        stage: &[u8],
        text: &[u8],
        language: Option<&[u8]>,
    ) -> Result<String, i32> {
        let (mp, ml) = self.put(map);
        let (sp, sl) = self.put(stage);
        let (tp, tl) = self.put(text);
        let (lp, ll) = match language {
            Some(lang) => self.put(lang),
            None => (0, 0),
        };
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32), i32> =
            self.func("iscrs_transliterate_stage").typed(&self.store).unwrap();
        let rc = f
            .call(&mut self.store, (engine, mp, ml, sp, sl, tp, tl, lp, ll, cell, cell + 4))
            .expect("no trap");
        for (p, l) in [(mp, ml), (sp, sl), (tp, tl), (lp, ll)] {
            self.free(p, l);
        }
        if rc == OK {
            Ok(self.take(cell))
        } else {
            Err(rc)
        }
    }

    /// `iscrs_transliterate_each`: a JSON array of strings through the
    /// out-parameter cell.
    fn transliterate_each(
        &mut self,
        engine: i32,
        map: &[u8],
        stage: &[u8],
        text: &[u8],
        language: Option<&[u8]>,
    ) -> Result<String, i32> {
        let (mp, ml) = self.put(map);
        let (sp, sl) = self.put(stage);
        let (tp, tl) = self.put(text);
        let (lp, ll) = match language {
            Some(lang) => self.put(lang),
            None => (0, 0),
        };
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32), i32> =
            self.func("iscrs_transliterate_each").typed(&self.store).unwrap();
        let rc = f
            .call(&mut self.store, (engine, mp, ml, sp, sl, tp, tl, lp, ll, cell, cell + 4))
            .expect("no trap");
        for (p, l) in [(mp, ml), (sp, sl), (tp, tl), (lp, ll)] {
            self.free(p, l);
        }
        if rc == OK {
            Ok(self.take(cell))
        } else {
            Err(rc)
        }
    }

    /// `iscrs_transliterate_reverse`: stage `main`, no language.
    fn transliterate_reverse(&mut self, engine: i32, map: &[u8], text: &[u8]) -> Result<String, i32> {
        let (mp, ml) = self.put(map);
        let (tp, tl) = self.put(text);
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32, i32, i32, i32, i32), i32> =
            self.func("iscrs_transliterate_reverse").typed(&self.store).unwrap();
        let rc = f
            .call(&mut self.store, (engine, mp, ml, tp, tl, cell, cell + 4))
            .expect("no trap");
        self.free(mp, ml);
        self.free(tp, tl);
        if rc == OK {
            Ok(self.take(cell))
        } else {
            Err(rc)
        }
    }

    /// `iscrs_transliterate_reverse_stage`: the full signature.
    fn transliterate_reverse_stage(
        &mut self,
        engine: i32,
        map: &[u8],
        stage: &[u8],
        text: &[u8],
        language: Option<&[u8]>,
    ) -> Result<String, i32> {
        let (mp, ml) = self.put(map);
        let (sp, sl) = self.put(stage);
        let (tp, tl) = self.put(text);
        let (lp, ll) = match language {
            Some(lang) => self.put(lang),
            None => (0, 0),
        };
        let cell = self.alloc(8);
        let f: wasmtime::TypedFunc<(i32, i32, i32, i32, i32, i32, i32, i32, i32, i32, i32), i32> =
            self.func("iscrs_transliterate_reverse_stage").typed(&self.store).unwrap();
        let rc = f
            .call(&mut self.store, (engine, mp, ml, sp, sl, tp, tl, lp, ll, cell, cell + 4))
            .expect("no trap");
        for (p, l) in [(mp, ml), (sp, sl), (tp, tl), (lp, ll)] {
            self.free(p, l);
        }
        if rc == OK {
            Ok(self.take(cell))
        } else {
            Err(rc)
        }
    }
}

/// A transliteration through the ABI as a value: the text, or — for an
/// engine error — the `\0error:<message>` convention of
/// tests/golden_capture.rs, so error paths compare like outputs do.
impl Host {
    fn norm(&mut self, engine: i32, result: Result<String, i32>) -> String {
    match result {
        Ok(text) => text,
        Err(ERR_ENGINE) => {
            let message = self.last_error(engine);
            format!("\u{0}error:{message}")
        }
        Err(code) => panic!("unexpected status {code}"),
    }
    }
}

fn kind(ty: &ExternType) -> &'static str {
    match ty {
        ExternType::Func(_) => "function",
        ExternType::Global(_) => "global",
        ExternType::Table(_) => "table",
        ExternType::Memory(_) => "memory",
        ExternType::Tag(_) => "tag",
    }
}

/// The role an imported function plays for THIS module. The names are
/// wasm-bindgen's, some with a per-build hash; the host matches the
/// stable part.
fn role_of(name: &str) -> &'static str {
    if name.contains("getRandomValues") {
        "random"
    } else if name.contains("__wbindgen_throw") {
        "throw"
    } else if name.contains("externref_table_grow") {
        "table_grow"
    } else {
        "noop"
    }
}

/// A trap with a message, from a host that has no `anyhow` of its own:
/// `io::Error` is a real error and converts into wasmtime's.
fn host_error(message: impl Into<String>) -> wasmtime::Error {
    std::io::Error::other(message.into()).into()
}

/// One stub implementation per role. Everything the engine path needs is
/// `random` (parsanol's hasher seeding); the rest are inert for a host
/// that never hands the module a JS value.
fn stub(role: &&'static str, mut caller: Caller<'_, ()>, args: &[Val], results: &mut [Val]) -> wasmtime::Result<()> {
    match *role {
        "random" => {
            // `crypto.getRandomValues(view)` over wasm memory: the last
            // two arguments are (ptr, len) in every wasm-bindgen shape.
            let [.., Val::I32(ptr), Val::I32(len)] = args else {
                return Err(host_error("getRandomValues: unexpected signature"));
            };
            let (ptr, len) = (*ptr, *len);
            let memory = caller.get_export("memory").and_then(|e| e.into_memory()).expect("memory");
            // Deterministic bytes: the engine's outputs must not depend
            // on them (they seed hashers, and the model's orderings are
            // BTreeMap-driven) — the parity legs below hold that line.
            let mut buf = vec![0u8; len as usize];
            let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
            for b in buf.iter_mut() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
            memory.write(&mut caller, ptr as usize, &buf)?;
            // `Result<(), JsValue>` through wasm-bindgen's `catch`: 0 is Ok.
            if let Some(result) = results.first_mut() {
                *result = Val::I32(0);
            }
            Ok(())
        }
        "throw" => {
            // `__wbindgen_throw(ptr, len)`: a JS `throw new Error(...)`.
            let [Val::I32(ptr), Val::I32(len)] = args else {
                return Err(host_error("throw: unexpected signature"));
            };
            let memory = caller.get_export("memory").and_then(|e| e.into_memory()).expect("memory");
            let mut message = vec![0u8; *len as usize];
            memory.read(&mut caller, *ptr as usize, &mut message)?;
            let text = String::from_utf8_lossy(&message).into_owned();
            Err(host_error(format!("wasm-bindgen throw: {text}")))
        }
        // externref bookkeeping: a host that never passes a JS value has
        // nothing to grow or clear.
        "table_grow" => {
            if let Some(result) = results.first_mut() {
                *result = Val::I32(-1);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

// ----------------------------------------------------------------------
// Fixtures
// ----------------------------------------------------------------------

/// The whole vendored corpus as one bundle.
fn vendored_bundle() -> Bundle {
    let mut bundle = Bundle::new();
    let mut entries: Vec<PathBuf> = std::fs::read_dir(CORPUS)
        .expect("vendored corpus")
        .into_iter()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "isc"))
        .collect();
    entries.sort();
    for path in entries {
        let stem = path.file_stem().unwrap().to_str().unwrap().to_string();
        bundle.insert(&stem, &std::fs::read_to_string(&path).unwrap());
    }
    bundle
}

fn vendored(name: &str) -> String {
    let path = format!("{CORPUS}/{name}.isc");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// A native engine over the same bundle — the reference the C ABI is
/// compared against (itself pinned to the golden capture by
/// `tests/engine.rs`).
fn native(bundle: &Bundle) -> Native {
    let mut engine = Native::new();
    let report = engine.load_bundle(bundle);
    assert!(report.is_ok(), "{:?}", report.failed);
    engine
}

/// An error as a value, so error paths compare too.
fn norm(result: interscript_rs::Result<String>) -> String {
    result.unwrap_or_else(|e| format!("\u{0}error:{e}"))
}

/// A tiny deterministic generator — xorshift64*, seeded, no deps.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Random BYTES over an alphabet of scripts, controls, combining marks,
/// NUL, and deliberately invalid UTF-8 — whatever a host might hand the
/// module. Expected output is the native engine on the lossy decoding.
fn random_input(rng: &mut Rng) -> Vec<u8> {
    let pieces: &[&[u8]] = &[
        b"a", b"Z", b" ", b"\n", b"\0", b"\r\n", b"'", b"\"", b"\\", b"{", b"~",
        "\u{0410}\u{044F}".as_bytes(),
        "\u{0627}\u{0644}\u{0639}\u{0631}\u{0628}\u{064A}\u{0629}".as_bytes(),
        "\u{0301}\u{0308}\u{0323}".as_bytes(),
        "\u{4E2D}\u{6587}\u{12A0}\u{1300}".as_bytes(),
        "\u{FFFD}".as_bytes(),
        &[0xFF, 0xFE, 0xC0, 0x80],
        "\u{10FFFF}".as_bytes(),
    ];
    let n = rng.below(24);
    let mut out = Vec::new();
    for _ in 0..n {
        out.extend_from_slice(pieces[rng.below(pieces.len())]);
    }
    out
}

// ----------------------------------------------------------------------
// 1. The export surface and the import object
// ----------------------------------------------------------------------

#[test]
fn capi_module_instantiates_and_exposes_the_abi() {
    let Some(wasm) = read_module(&capi_module_path()) else { return };
    let mut host = Host::instantiate(&wasm);
    for name in EXPORTS {
        host.func(name);
    }
    eprintln!("capi module imports ({}):", host.imports.len());
    for import in &host.imports {
        eprintln!("  {import}");
    }
    // The one import the engine path exercises, and it is not a JS
    // value: see the module docs for the parsanol/getrandom reason.
    let engine = host.engine_new();
    assert!(engine != 0, "a handle");
    assert_eq!(host.version(), env!("CARGO_PKG_VERSION"));
    assert_eq!(host.map_count(engine), 0);
    assert_eq!(host.has_map(engine, b"x"), 0);
    assert_eq!(host.map_names(engine), "[]");
    let called: Vec<_> = host.call_counts().into_iter().filter(|(_, n)| *n > 0).collect();
    eprintln!("imports called by the engine path: {called:?}");
    // Nothing that needs a JS object is ever reached from the C ABI.
    for (name, _) in &called {
        assert!(
            name.contains("getRandomValues"),
            "the C-ABI path must not need JS values, but called {name}"
        );
    }
    host.engine_free(engine);
}

// ----------------------------------------------------------------------
// 2. The vendored corpus, C ABI vs native, byte for byte
// ----------------------------------------------------------------------

#[test]
fn capi_matches_the_native_engine_on_the_vendored_corpus() {
    let Some(wasm) = read_module(&capi_module_path()) else { return };
    let bundle = vendored_bundle();
    let json = bundle.to_json().unwrap();
    let native = native(&bundle);

    let mut host = Host::instantiate(&wasm);
    let engine = host.engine_new();
    assert_eq!(host.load_bundle(engine, json.as_bytes()), OK, "{}", host.last_load_report(engine));
    assert_eq!(host.map_count(engine) as usize, native.len());

    let mut checked = 0usize;
    let mut deltas: Vec<String> = Vec::new();
    for name in native.map_names() {
        let Some(doc) = native.document(&name) else { continue };
        let inputs: Vec<(String, String)> = doc.tests.data.clone();
        for (input, _) in inputs {
            let got = host.transliterate(engine, name.as_bytes(), input.as_bytes());
            let got = host.norm(engine, got);
            let want = norm(native.transliterate(&name, &input));
            if got != want {
                deltas.push(format!("{name}: {input:?} -> {got:?} (native {want:?})"));
            }
            checked += 1;
        }
    }
    assert!(deltas.is_empty(), "{} deltas of {checked}: {}", deltas.len(), deltas.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
    assert!(checked > 20, "expected a real corpus, got {checked} rows");
    eprintln!("vendored corpus through the C ABI: {checked} rows byte-identical to native");
    eprintln!("imports reached: {:?}", host.call_counts().into_iter().filter(|(_, n)| *n > 0).collect::<Vec<_>>());
    assert_no_js_value_import(&host);
    host.engine_free(engine);
}

/// Every import the module reached must be the random-bytes one: the C
/// ABI never needs a JS value.
fn assert_no_js_value_import(host: &Host) {
    for (name, _) in host.call_counts().into_iter().filter(|(_, n)| *n > 0) {
        assert!(name.contains("getRandomValues"), "the C-ABI path must not need JS values, but called {name}");
    }
}

// ----------------------------------------------------------------------
// 3. Status codes, last_error and the report across the FFI
// ----------------------------------------------------------------------

#[test]
fn capi_status_codes_and_last_error_cross_the_ffi() {
    let Some(wasm) = read_module(&capi_module_path()) else { return };
    let mut host = Host::instantiate(&wasm);
    let engine = host.engine_new();

    // A null engine is an argument error, not a trap.
    assert_eq!(host.transliterate(0, b"x", b"y"), Err(ERR_INVALID_ARGUMENT));
    assert_eq!(host.map_count(0), 0);

    // An unknown map: the engine's own message.
    assert_eq!(host.transliterate(engine, b"nope", b"a"), Err(ERR_ENGINE));
    assert_eq!(host.last_error(engine), "couldn't locate map \"nope\"");

    // A broken source names the map and the parse offset.
    assert_eq!(host.load_map(engine, b"broken", br#"system "T:broken:1" {"#), ERR_ENGINE);
    assert!(host.last_error(engine).contains("parse failed in broken"));
    assert_eq!(host.map_count(engine), 0);

    // A partial bundle: PARTIAL, the good map loaded, the report names both failures.
    let mut bundle = Bundle::new();
    bundle.insert("rs-parallel", &vendored("rs-parallel"));
    bundle.insert("rs-libdep", &vendored("rs-libdep"));
    bundle.insert("broken", "system \"T:broken:1\" {");
    assert_eq!(host.load_bundle(engine, bundle.to_json().unwrap().as_bytes()), PARTIAL);
    assert_eq!(host.map_count(engine), 1);
    let report: serde_json::Value = serde_json::from_str(&host.last_load_report(engine)).unwrap();
    assert_eq!(report["loaded"][0]["name"], "rs-parallel");
    assert_eq!(report["failed"].as_array().unwrap().len(), 2);

    // A malformed bundle document: an engine error, and no new report.
    assert_eq!(host.load_bundle(engine, b"{\"format\":\"nope\",\"version\":1,\"maps\":{}}"), ERR_ENGINE);
    assert!(host.last_error(engine).contains("expected format"));

    // load_map, dependency first, then introspection.
    assert_eq!(host.load_map(engine, b"tlib-chars", vendored("tlib-chars").as_bytes()), OK);
    assert_eq!(host.load_map(engine, b"rs-libdep", vendored("rs-libdep").as_bytes()), OK);
    assert_eq!(host.has_map(engine, b"rs-libdep"), 1);
    assert_eq!(host.transliterate(engine, b"rs-libdep", b"aA 7").unwrap(), "aU #");
    let names: Vec<String> = serde_json::from_str(&host.map_names(engine)).unwrap();
    assert_eq!(names, vec!["rs-libdep", "rs-parallel", "tlib-chars"]);
    let info: serde_json::Value = serde_json::from_str(&host.map_info(engine, b"rs-libdep").unwrap()).unwrap();
    assert_eq!(info["dependencies"], serde_json::json!(["tlib-chars"]));
    assert_eq!(host.map_info(engine, b"nope"), Err(ERR_ENGINE));

    // Stage and language selection through the full signature.
    assert_eq!(host.transliterate_stage(engine, b"rs-libdep", b"main", b"aA 7", None).unwrap(), "aU #");
    assert_eq!(host.transliterate_stage(engine, b"rs-libdep", b"main", b"aA 7", Some(b"und")).unwrap(), "aU #");
    assert_eq!(host.transliterate_stage(engine, b"rs-libdep", b"nope", b"a", None), Err(ERR_ENGINE));
    assert_eq!(host.last_error(engine), native_unknown_stage_message());

    // Invalid UTF-8 in, U+FFFD out — the TextEncoder replacement, and
    // the native engine on that replaced text agrees.
    let got = host.transliterate(engine, b"rs-libdep", &[b'a', 0xFF, b'7']).unwrap();
    let mut native = Native::new();
    native.load_map("tlib-chars", &vendored("tlib-chars")).unwrap();
    native.load_map("rs-libdep", &vendored("rs-libdep")).unwrap();
    assert_eq!(got, native.transliterate("rs-libdep", "a\u{FFFD}7").unwrap());
    assert_eq!(got, "a\u{FFFD}#");
    host.engine_free(engine);
}

#[test]
fn capi_each_and_reverse_cross_the_ffi() {
    let Some(wasm) = read_module(&capi_module_path()) else { return };
    let mut host = Host::instantiate(&wasm);
    let engine = host.engine_new();

    // transliterate_each: the to-side any() product, Ruby order, a JSON
    // array across the boundary.
    const EACH: &str = r#"system "T:capi-each:1" {
stage main {
  sub "X" any(["a", "b"])
  sub "Y" any(["c", "d"])
}
}"#;
    assert_eq!(host.load_map(engine, b"capi-each", EACH.as_bytes()), OK);
    assert_eq!(
        host.transliterate_each(engine, b"capi-each", b"main", b"XY", None).unwrap(),
        r#"["ac","ad","bc","bd"]"#
    );
    // An undeclared language selection is inert.
    assert_eq!(
        host.transliterate_each(engine, b"capi-each", b"main", b"XY", Some(b"und")).unwrap(),
        r#"["ac","ad","bc","bd"]"#
    );
    let mut native = Native::new();
    native.load_map("capi-each", EACH).unwrap();
    let mut want = Vec::new();
    native.transliterate_each("capi-each", "XY", &mut |s| want.push(s.to_string())).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<String>>(
            &host.transliterate_each(engine, b"capi-each", b"main", b"XY", None).unwrap()
        )
        .unwrap(),
        want
    );
    assert_eq!(
        host.transliterate_each(engine, b"capi-each", b"nope", b"XY", None),
        Err(ERR_ENGINE)
    );
    assert_eq!(
        host.last_error(engine),
        native
            .transliterate_each_stage("capi-each", "nope", "XY", None, &mut |_| {})
            .unwrap_err()
            .to_string()
    );

    // Reverse mode: the loaded forward map run reversed, a named stage
    // with the full signature, and the reverse-name lookup through the
    // ordinary exports (DSL.parse parity).
    const REV: &str = r#"system "T:capi-rev-Cyrl-Latn:1" {
stage main { sub "а" "a" }
stage alt { sub "б" "b" }
}"#;
    assert_eq!(host.load_map(engine, b"capi-rev-Cyrl-Latn-1", REV.as_bytes()), OK);
    assert_eq!(
        host.transliterate(engine, b"capi-rev-Cyrl-Latn-1", "а".as_bytes()).unwrap(),
        "a"
    );
    assert_eq!(
        host.transliterate(engine, b"capi-rev-Latn-Cyrl-1", b"a").unwrap(),
        "а"
    );
    assert_eq!(
        host.transliterate_reverse(engine, b"capi-rev-Cyrl-Latn-1", b"a").unwrap(),
        "а"
    );
    assert_eq!(
        host.transliterate_reverse_stage(engine, b"capi-rev-Cyrl-Latn-1", b"alt", b"b", None)
            .unwrap(),
        "б"
    );
    native.load_map("capi-rev-Cyrl-Latn-1", REV).unwrap();
    assert_eq!(
        host.transliterate_reverse(engine, b"capi-rev-Cyrl-Latn-1", b"a").unwrap(),
        native.reverse_stage("capi-rev-Cyrl-Latn-1", "main", "a", None).unwrap()
    );
    assert_eq!(
        host.transliterate_reverse_stage(engine, b"capi-rev-Cyrl-Latn-1", b"alt", b"b", None)
            .unwrap(),
        native.reverse_stage("capi-rev-Cyrl-Latn-1", "alt", "b", None).unwrap()
    );
    // Reverse mode on the reversed code: resolve reverses the forward
    // document, reverse mode reverses it back (the CLI's load + reverse).
    assert_eq!(
        host.transliterate_reverse(engine, b"capi-rev-Latn-Cyrl-1", "а".as_bytes()).unwrap(),
        "a"
    );
    assert_eq!(
        host.transliterate_reverse(engine, b"nope", b"a"),
        Err(ERR_ENGINE)
    );
    assert_eq!(host.last_error(engine), native.reverse_stage("nope", "main", "a", None).unwrap_err().to_string());

    host.engine_free(engine);
}

fn native_unknown_stage_message() -> String {
    let mut native = Native::new();
    native.load_map("tlib-chars", &vendored("tlib-chars")).unwrap();
    native.load_map("rs-libdep", &vendored("rs-libdep")).unwrap();
    native.transliterate_stage("rs-libdep", "nope", "a", None).unwrap_err().to_string()
}

// ----------------------------------------------------------------------
// 4. Random inputs, C ABI vs native
// ----------------------------------------------------------------------

#[test]
fn capi_matches_the_native_engine_on_random_inputs() {
    let Some(wasm) = read_module(&capi_module_path()) else { return };
    let bundle = vendored_bundle();
    let json = bundle.to_json().unwrap();
    let native = native(&bundle);
    let maps = native.map_names();

    let mut host = Host::instantiate(&wasm);
    let engine = host.engine_new();
    assert_eq!(host.load_bundle(engine, json.as_bytes()), OK);

    // Deterministic: the same seed, the same rows, every run.
    let mut rng = Rng(0x15C_4B1_2026_1202 % (1 << 48));
    let mut rows: Vec<(String, Vec<u8>, String)> = Vec::new();
    let mut deltas: Vec<String> = Vec::new();
    for i in 0..3_000 {
        let map = &maps[rng.below(maps.len())];
        let input = random_input(&mut rng);
        let got = host.transliterate(engine, map.as_bytes(), &input);
        let got = host.norm(engine, got);
        let want = norm(native.transliterate(map, &String::from_utf8_lossy(&input)));
        if i < 2_000 {
            // The first 2 000 rows are the record the bindgen leg replays.
            rows.push((map.clone(), input.clone(), got.clone()));
        }
        if got != want {
            deltas.push(format!("{map}: {input:?} -> {got:?} (native {want:?})"));
        }
    }
    assert!(deltas.is_empty(), "{} deltas: {}", deltas.len(), deltas.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
    eprintln!("random inputs through the C ABI: 3 000 rows byte-identical to native");

    if std::env::var_os("ISCRS_CAPI_DUMP").is_some() {
        let path = manifest_dir().join("target/iscrs-capi-random-rows.jsonl");
        let text: String = rows.iter().map(|(m, i, o)| {
            format!("{}\n", serde_json::json!({"map": m, "src": String::from_utf8_lossy(i), "out": o}))
        }).collect();
        std::fs::write(&path, text).unwrap();
        eprintln!("dumped {} rows for the bindgen leg: {}", rows.len(), path.display());
    }
    host.engine_free(engine);
}

// ----------------------------------------------------------------------
// 5. The frozen golden capture's rows through the C ABI
// ----------------------------------------------------------------------

/// Every row of the frozen golden capture (`tests/golden/isc-wf0.jsonl`),
/// through the C ABI in wasmtime, against the NATIVE engine on the same
/// corpus bundle: the parity claim of this surface is "same engine, same
/// bytes", and the native engine is the leg already pinned across the
/// JS hosts. How many of those rows equal the frozen bytes is reported
/// too — that count is the native engine's own against this checkout
/// (the capture is frozen; the maps move), and the two must agree.
///
/// Skips when the golden file or the sibling maps checkout is absent.
#[test]
fn capi_replays_the_frozen_golden_rows() {
    let Some(wasm) = read_module(&capi_module_path()) else { return };
    let Ok(golden) = std::fs::read_to_string(GOLDEN) else {
        eprintln!("skip: no golden capture at {GOLDEN}");
        return;
    };
    let maps_dir = Path::new("../maps/maps");
    if !maps_dir.is_dir() {
        eprintln!("skip: no sibling maps checkout");
        return;
    }

    // The whole corpus as one bundle, exactly as `iscrs bundle` packs it
    // from the load path (tests/engine.rs does the same for the native
    // leg).
    let load_path = vec![PathBuf::from("../maps/maps"), PathBuf::from("../maps/libs")];
    let bundle = interscript_rs::locate::collect_bundle(&load_path, &[]).expect("corpus bundle");
    let json = bundle.to_json().expect("serializes");

    let mut host = Host::instantiate(&wasm);
    let engine = host.engine_new();
    assert_eq!(host.load_bundle(engine, json.as_bytes()), PARTIAL, "the corpus carries maps no runtime can build");
    let report: serde_json::Value = serde_json::from_str(&host.last_load_report(engine)).unwrap();
    let loaded = report["loaded"].as_array().unwrap().len();
    let failed = report["failed"].as_array().unwrap().len();
    assert!(loaded > 400, "expected the corpus to load, got {loaded}");
    eprintln!("corpus bundle through the C ABI: {loaded} maps loaded, {failed} reported");
    // The same load verdict as the native engine, map for map: the C ABI
    // reports which maps built, and the two reports must carry the same
    // names (an execution difference would be a parity delta below; a
    // LOAD difference would be one here).
    let mut native = Native::new();
    let native_report = native.load_bundle(&bundle);
    let capi_names = report["loaded"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let native_names = native_report.loaded.iter().map(|i| i.name.clone()).collect::<Vec<_>>();
    assert_eq!(capi_names, native_names, "the same maps build through the C ABI and natively");
    let capi_failed = report["failed"].as_array().unwrap().iter().map(|f| f[0].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(capi_failed, native_report.failed.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>());

    let mut rows = 0usize;
    let mut deltas: Vec<String> = Vec::new();
    let mut golden_matches = 0usize;
    let mut native_golden_matches = 0usize;
    let mut stream = String::new();
    for line in golden.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line).expect("golden row is json");
        let map = v["map"].as_str().expect("map field");
        let src = v["src"].as_str().expect("src field");
        let frozen = v["out"].as_str().expect("out field");

        // The convention of tests/golden_capture.rs: an execution error is
        // a value, compared like an output.
        let got = host.transliterate(engine, map.as_bytes(), src.as_bytes());
        let got = host.norm(engine, got);
        let want = norm(native.transliterate(map, src));
        rows += 1;
        golden_matches += usize::from(got == frozen);
        native_golden_matches += usize::from(want == frozen);
        if got != want {
            deltas.push(format!("{map}: {src:?} -> {got:?} (native {want:?})"));
        }
        stream.push_str(&format!("{map}\t{src}\t{got}\n"));
    }
    assert!(deltas.is_empty(), "{} deltas of {rows} rows: {}", deltas.len(), deltas.iter().take(5).cloned().collect::<Vec<_>>().join("\n"));
    assert_eq!(golden_matches, native_golden_matches, "the C ABI and native must score the same against the frozen bytes");
    assert!(rows > 10_000, "expected the full golden capture, got {rows} rows");
    eprintln!(
        "golden rows through the C ABI in wasmtime: {rows} rows, 0 deltas vs native; \
         {golden_matches} equal the frozen bytes (native: {native_golden_matches})"
    );
    eprintln!("imports reached: {:?}", host.call_counts().into_iter().filter(|(_, n)| *n > 0).collect::<Vec<_>>());
    assert_no_js_value_import(&host);

    // The same `map \t src \t out \n` stream tools/wasm-parity/parity.mjs
    // hashes over its 200-row subset — dumped for the cross-host record.
    if std::env::var_os("ISCRS_CAPI_DUMP").is_some() {
        let path = manifest_dir().join("target/iscrs-capi-golden.tsv");
        std::fs::write(&path, stream).unwrap();
        eprintln!("dumped the golden row stream: {}", path.display());
    }
    host.engine_free(engine);
}

// ----------------------------------------------------------------------
// 6. The WO20 edge cases through the C ABI
// ----------------------------------------------------------------------

/// Each edge case is a bare map: `load_map` reproduces the accept/reject
/// bucket natively and through the ABI, and every input's output is
/// compared. `ISCRS_FUZZ_CASES=/path/to/.fz-wo20/cases` opts in.
#[test]
fn capi_agrees_with_native_on_the_wo20_edge_cases() {
    let Some(dir) = std::env::var_os("ISCRS_FUZZ_CASES").map(PathBuf::from) else {
        eprintln!("skip: set ISCRS_FUZZ_CASES to the WO20 case directory");
        return;
    };
    let Some(wasm) = read_module(&capi_module_path()) else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        eprintln!("skip: no case directory at {}", dir.display());
        return;
    };
    let inputs: [&[u8]; 6] = [b"", b"ab", b"a\0b", b"\xFF\xFE", "\u{0410}\u{0301}".as_bytes(), b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"];

    let mut host = Host::instantiate(&wasm);
    let mut cases = 0usize;
    let mut rows = 0usize;
    let mut deltas: Vec<String> = Vec::new();
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "isc")).collect();
    paths.sort();
    for path in paths {
        let stem = path.file_stem().unwrap().to_str().unwrap().to_string();
        let source = std::fs::read_to_string(&path).unwrap();
        cases += 1;
        let engine = host.engine_new();
        let mut native = Native::new();
        let got = host.load_map(engine, stem.as_bytes(), source.as_bytes());
        let want = native.load_map(&stem, &source);
        match (got, want) {
            (OK, Ok(_)) => {
                for input in inputs {
                    let got = host.transliterate(engine, stem.as_bytes(), input);
                    let got = host.norm(engine, got);
                    let want = norm(native.transliterate(&stem, &String::from_utf8_lossy(input)));
                    if got != want {
                        deltas.push(format!("{stem}: {input:?} -> {got:?} (native {want:?})"));
                    }
                    rows += 1;
                }
            }
            (ERR_ENGINE, Err(e)) => {
                // The same rejection, the same message.
                assert_eq!(host.last_error(engine), e.to_string(), "{stem}");
            }
            (g, w) => deltas.push(format!("{stem}: load status {g:?} vs native {w:?}")),
        }
        host.engine_free(engine);
    }
    assert!(deltas.is_empty(), "{} deltas over {cases} cases / {rows} rows: {deltas:?}", deltas.len());
    eprintln!("WO20 edge cases through the C ABI: {cases} cases, {rows} transliterations, 0 deltas");
}

// ----------------------------------------------------------------------
// 7. The shipped JS module, through its C exports
// ----------------------------------------------------------------------

#[test]
fn the_shipped_js_module_serves_the_c_abi_without_its_glue() {
    let Some(wasm) = read_module(&js_module_path()) else { return };
    let mut js = Host::instantiate(&wasm);
    eprintln!("js module imports ({}):", js.imports.len());
    for import in &js.imports {
        eprintln!("  {import}");
    }
    let engine = js.engine_new();
    assert_eq!(js.version(), env!("CARGO_PKG_VERSION"));

    // The same vendored rows as leg 2, from the module that also serves
    // the JS glue: outputs must be identical to the capi module's.
    let bundle = vendored_bundle();
    let json = bundle.to_json().unwrap();
    let native = native(&bundle);
    assert_eq!(js.load_bundle(engine, json.as_bytes()), OK);

    let mut checked = 0usize;
    let mut deltas: Vec<String> = Vec::new();
    for name in native.map_names() {
        let Some(doc) = native.document(&name) else { continue };
        for (input, _) in doc.tests.data.clone() {
            let got = js.transliterate(engine, name.as_bytes(), input.as_bytes());
            let got = js.norm(engine, got);
            let want = norm(native.transliterate(&name, &input));
            if got != want {
                deltas.push(format!("{name}: {input:?} -> {got:?} (native {want:?})"));
            }
            checked += 1;
        }
    }
    assert!(deltas.is_empty(), "{} deltas of {checked}: {deltas:?}", deltas.len());
    eprintln!("vendored corpus through the shipped JS module's C exports: {checked} rows byte-identical");

    // The glue's imports were never reached from the C-ABI path: none of
    // the JS-only stubs ran.
    let called: Vec<_> = js.call_counts().into_iter().filter(|(_, n)| *n > 0).collect();
    eprintln!("imports called through the JS module's C exports: {called:?}");
    for (name, _) in &called {
        assert!(name.contains("getRandomValues"), "the C-ABI path touched the JS glue: {name}");
    }
    js.engine_free(engine);
}
