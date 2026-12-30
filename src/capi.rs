//! The C ABI — the same [`crate::engine::Engine`] behind `extern "C"`.
//!
//! `src/wasm.rs` projects the engine to JavaScript through wasm-bindgen;
//! this module projects it to every OTHER host (Ruby through wasmtime-rb,
//! Python through wasmtime-py, any C-ABI caller) through plain exported
//! functions. One engine, two facades: every export here delegates to the
//! same `Engine` methods the wasm-bindgen facade calls — no second engine,
//! no logic of its own — so the byte-parity the JS surface is recorded
//! against (`tools/wasm/README.md`, Parity) is this surface's parity too.
//! `tests/wasm_capi.rs` records it: the module instantiated in wasmtime,
//! the golden capture replayed through these exports, zero deltas.
//!
//! # Why a C ABI
//!
//! wasm-bindgen's compiled module imports its own runtime
//! (`__wbindgen_throw`, `__wbindgen_init_externref_table`, externref
//! table handles, a per-build hash in every import name). A non-JS host
//! calling that surface re-implements wasm-bindgen internals, coupled to
//! its version — twice (Ruby, Python). A C ABI over the same engine is
//! the open/closed extension: a new host family needs no engine change.
//!
//! # The contract
//!
//! * **Handles.** An engine is an opaque pointer from [`iscrs_engine_new`],
//!   released with [`iscrs_engine_free`]. Every other export takes one,
//!   except [`iscrs_version`], [`iscrs_alloc`] and [`iscrs_free`]. The host
//!   may hold several engines; they share nothing.
//! * **Memory.** All pointers are offsets into the module's linear memory
//!   (32-bit on wasm32), and all lengths are in BYTES. The host writes
//!   input bytes into memory it obtained from [`iscrs_alloc`]; the module
//!   never retains an input after the call returns (inputs are borrowed
//!   for the call only). Allocations may grow linear memory — do not cache
//!   the memory base pointer across calls.
//! * **Returned buffers.** Every export that returns a string writes a
//!   `(pointer, length)` pair through its last two parameters, into a
//!   buffer the module allocated. The buffer is valid until the host
//!   releases it with [`iscrs_free`] and must be released exactly once,
//!   with the length it came with. An empty string is returned as a null
//!   pointer with length 0 (nothing to free). The out-parameter cell must
//!   be writable memory owned by the host — one 8-byte [`iscrs_alloc`]
//!   block serves both parameters (`p` and `p + 4` on wasm32).
//! * **Strings.** UTF-8 in, UTF-8 out. Invalid input bytes are replaced
//!   with U+FFFD on the way in — the replacement a JS host's `TextEncoder`
//!   performs on the wasm-bindgen path, so the engine sees the same text
//!   from either facade. Well-formed input is byte-exact.
//! * **Status codes.** Every export returns an `i32`: `0` on success,
//!   [`ISCRS_PARTIAL`] when `load_bundle` loaded a valid bundle in which
//!   some maps did not build, a negative code on failure. The message of
//!   the last failed call on an engine is read with [`iscrs_last_error`].
//! * **Errors, not panics.** Every engine error is a `Result` and becomes
//!   a code. A panic is a bug in the engine; the boundary catches it with
//!   [`std::panic::catch_unwind`] where unwinding is available (a native
//!   build) and returns [`ISCRS_ERR_PANIC`]. The wasm32-unknown-unknown
//!   target aborts on panic, so there a panic is a trap — wasmtime-rb and
//!   wasmtime-py surface it as a trap error and the instance should be
//!   dropped. No export returns garbage after a failure.
//! * **Threads.** None: the engine is single-threaded (`Rc` inside), and
//!   a wasm instance is single-threaded. One engine per thread at most;
//!   never call one engine from two threads.
//! * **Optional language.** A null `lang_ptr` is "no language selection"
//!   (the ISC-WF-1 §5.1 default); a non-null pointer selects that
//!   language. An undeclared language is inert, exactly as in the JS API.
//!
//! # Exports
//!
//! | export | allocates (free with `iscrs_free`) |
//! | --- | --- |
//! | [`iscrs_version`] | the version string |
//! | [`iscrs_engine_new`] / [`iscrs_engine_free`] | the engine handle (freed by `engine_free`, not `iscrs_free`) |
//! | [`iscrs_alloc`] / [`iscrs_free`] | a host scratch buffer |
//! | [`iscrs_load_bundle`] | nothing |
//! | [`iscrs_load_map`] | nothing |
//! | [`iscrs_last_load_report`] | the JSON `LoadReport` |
//! | [`iscrs_transliterate`] / [`iscrs_transliterate_lang`] / [`iscrs_transliterate_stage`] | the output text |
//! | [`iscrs_transliterate_each`] | a JSON array of every result |
//! | [`iscrs_transliterate_reverse`] / [`iscrs_transliterate_reverse_stage`] | the output text of the reversed document |
//! | [`iscrs_map_count`] / [`iscrs_has_map`] | nothing |
//! | [`iscrs_map_names`] | a JSON array of names |
//! | [`iscrs_map_info`] | the JSON `MapInfo` |
//! | [`iscrs_run_map_tests`] | the JSON `TestReport` |
//! | [`iscrs_last_error`] | the error message |
//!
//! The JSON shapes are `crate::engine`'s own serde forms (`MapInfo`,
//! `LoadReport`, `TestReport`) — the same records the JS facade exposes
//! through getters, so a host that logs or forwards one value gets the
//! same fields.

use crate::engine::{Bundle, Engine as Core, LoadReport};
use std::borrow::Cow;
use std::cell::RefCell;
use std::ffi::c_int;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Success.
pub const ISCRS_OK: c_int = 0;
/// `load_bundle`: the bundle document was valid and loaded, but one or
/// more maps did not build (themselves and their importers). The rest of
/// the bundle is loaded; [`iscrs_last_load_report`] says which and why.
/// This is the `LoadReport.ok == false` outcome, not a failure of the
/// document.
pub const ISCRS_PARTIAL: c_int = 1;
/// A null or invalid argument: a null engine handle, a null input
/// pointer with a non-zero length, or a null out-parameter.
pub const ISCRS_ERR_INVALID_ARGUMENT: c_int = -1;
/// The engine returned an error (map not found, parse failure, an
/// invalid bundle document, ...). The message is in
/// [`iscrs_last_error`] — the same text the JS facade throws.
pub const ISCRS_ERR_ENGINE: c_int = -2;
/// A panic crossed the boundary and was caught (unwinding builds only —
/// see the module docs for the wasm32 abort case).
pub const ISCRS_ERR_PANIC: c_int = -3;

/// An engine handle: the one [`Core`] engine plus the per-handle
/// diagnostics the C ABI reports through. Opaque to the host.
pub struct Handle {
    core: RefCell<Core>,
    /// The message of the last failed call on this handle.
    last_error: String,
    /// The JSON `LoadReport` of the last `iscrs_load_bundle`, if any.
    last_report: Option<String>,
}

impl Handle {
    fn new() -> Handle {
        Handle {
            core: RefCell::new(Core::new()),
            last_error: String::new(),
            last_report: None,
        }
    }

    fn fail(&mut self, message: impl Into<String>) -> c_int {
        self.last_error = message.into();
        ISCRS_ERR_ENGINE
    }

    fn invalid(&mut self, message: impl Into<String>) -> c_int {
        self.last_error = message.into();
        ISCRS_ERR_INVALID_ARGUMENT
    }

    fn ok(&mut self) -> c_int {
        self.last_error.clear();
        ISCRS_OK
    }
}

// ----------------------------------------------------------------------
// Reading inputs, writing outputs
// ----------------------------------------------------------------------

/// The bytes at `ptr`: empty for a zero length, `None` for a null pointer
/// with a non-zero length (an invalid argument, not a crash). The
/// lifetime is the caller's to uphold — the borrow lasts the call.
///
/// # Safety
///
/// `ptr` must be valid for reads of `len` bytes when `len > 0`.
unsafe fn input<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if ptr.is_null() {
        return None;
    }
    Some(std::slice::from_raw_parts(ptr, len))
}

/// An input as text: UTF-8, invalid bytes replaced with U+FFFD (the
/// `TextEncoder` replacement the wasm-bindgen path applies). Borrowed
/// when the input is well-formed.
///
/// # Safety
///
/// As [`input`].
unsafe fn input_str<'a>(ptr: *const u8, len: usize) -> Option<Cow<'a, str>> {
    input(ptr, len).map(String::from_utf8_lossy)
}

/// Allocate `len` bytes in the module's memory for the host to write
/// into. Zero length is a null pointer.
///
/// Ownership passes to the host as a raw pointer through [`Box::into_raw`];
/// `iscrs_free` takes it back with `Vec::from_raw_parts(ptr, len, len)`,
/// the documented inverse of a `Box<[u8]>` from `into_boxed_slice`
/// (capacity == length).
fn alloc_bytes(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::null_mut();
    }
    Box::into_raw(vec![0u8; len].into_boxed_slice()) as *mut u8
}

/// Write a returned string through the out-parameter pair, as a module
/// allocation the host releases with `iscrs_free`.
///
/// The null check is INTRINSIC: a null `ptr_out` or `len_out` writes
/// nothing and returns [`ISCRS_ERR_INVALID_ARGUMENT`]. Callers still
/// pre-check through [`require_out`] so no work is done before the
/// refusal — this is the backstop every path goes through, whatever the
/// caller checked.
///
/// # Safety
///
/// Non-null out-parameters must be valid for writes (the host's own
/// memory); nothing else is dereferenced.
unsafe fn write_out(ptr_out: *mut *mut u8, len_out: *mut usize, text: &str) -> c_int {
    if ptr_out.is_null() || len_out.is_null() {
        return ISCRS_ERR_INVALID_ARGUMENT;
    }
    let bytes = text.as_bytes();
    let ptr = alloc_bytes(bytes.len());
    if !ptr.is_null() {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    }
    *ptr_out = ptr;
    *len_out = bytes.len();
    ISCRS_OK
}

/// True when the out-parameter pair is writable (non-null).
fn out_ok(ptr_out: *const *mut u8, len_out: *const usize) -> bool {
    !ptr_out.is_null() && !len_out.is_null()
}

/// JSON of a serde record. Serialization of these records cannot fail
/// (plain strings and numbers); the fallback keeps the boundary
/// panic-free if one ever did.
fn json(value: &impl serde::Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|e| format!("{{\"error\":{e:?}}}"))
}

// ----------------------------------------------------------------------
// The panic boundary
// ----------------------------------------------------------------------

/// Run `f` on the handle behind `engine`, with every failure converted
/// to a code: a null handle is `ISCRS_ERR_INVALID_ARGUMENT`, a panic is
/// `ISCRS_ERR_PANIC` (where unwinding exists). `f` returns the code.
fn guarded(engine: *mut Handle, f: impl FnOnce(&mut Handle) -> c_int) -> c_int {
    let Some(handle) = (unsafe { engine.as_mut() }) else {
        return ISCRS_ERR_INVALID_ARGUMENT;
    };
    match catch_unwind(AssertUnwindSafe(|| f(handle))) {
        Ok(code) => code,
        Err(payload) => {
            handle.last_error = format!("panic: {}", panic_message(payload.as_ref()));
            ISCRS_ERR_PANIC
        }
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

// ----------------------------------------------------------------------
// Exports
// ----------------------------------------------------------------------

/// The crate version that built this module — the value to record next
/// to a parity sha.
///
/// Writes the version string through the out-parameter pair (allocated;
/// free with [`iscrs_free`]).
///
/// # Safety
///
/// `ptr_out` / `len_out`, when non-null, must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_version(ptr_out: *mut *mut u8, len_out: *mut usize) -> c_int {
    // Checked here and again inside `write_out`: the backstop stands even
    // if a future export forgets the pre-check.
    if !out_ok(ptr_out, len_out) {
        return ISCRS_ERR_INVALID_ARGUMENT;
    }
    unsafe { write_out(ptr_out, len_out, crate::VERSION) }
}

/// An empty engine. Maps arrive through [`iscrs_load_bundle`] /
/// [`iscrs_load_map`]. Null only if the allocation failed (it cannot).
/// Release with [`iscrs_engine_free`].
#[no_mangle]
pub extern "C" fn iscrs_engine_new() -> *mut Handle {
    Box::into_raw(Box::new(Handle::new()))
}

/// Release an engine and every map it holds. Null is a no-op.
///
/// # Safety
///
/// `engine` must come from [`iscrs_engine_new`] and not have been freed
/// already; no other call may be in flight on it.
#[no_mangle]
pub unsafe extern "C" fn iscrs_engine_free(engine: *mut Handle) {
    if !engine.is_null() {
        drop(Box::from_raw(engine));
    }
}

/// Allocate `len` zeroed bytes the host may write into (an input
/// buffer, or an out-parameter cell). Release with [`iscrs_free`]. Zero
/// length is a null pointer.
#[no_mangle]
pub extern "C" fn iscrs_alloc(len: usize) -> *mut u8 {
    alloc_bytes(len)
}

/// Release a buffer the module allocated: a returned string, or a
/// scratch buffer from [`iscrs_alloc`]. Pass the length it came with —
/// exactly once. Null (an empty string) is a no-op.
///
/// # Safety
///
/// `ptr` must be a module allocation that has not been freed, and `len`
/// must be the length it was returned with.
#[no_mangle]
pub unsafe extern "C" fn iscrs_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        drop(Vec::from_raw_parts(ptr, len, len));
    }
}

/// Load a self-contained map bundle (`iscrs bundle` output, or any
/// `{"format":"interscript-isc-bundle","version":1,"maps":{...}}`
/// document), dependency-first. Per-map tolerant like the JS
/// `loadBundle`: returns [`ISCRS_PARTIAL`] when some maps did not build
/// and the rest loaded; [`iscrs_last_load_report`] carries the report.
/// Only a malformed bundle document is an error.
///
/// # Safety
///
/// `json_ptr` must be valid for reads of `json_len` bytes when non-zero.
#[no_mangle]
pub unsafe extern "C" fn iscrs_load_bundle(
    engine: *mut Handle,
    json_ptr: *const u8,
    json_len: usize,
) -> c_int {
    guarded(engine, |handle| {
        let Some(text) = (unsafe { input_str(json_ptr, json_len) }) else {
            return handle.invalid("null bundle pointer with a non-zero length");
        };
        let bundle = match Bundle::parse(&text) {
            Ok(bundle) => bundle,
            Err(e) => return handle.fail(e.to_string()),
        };
        let report: LoadReport = handle.core.borrow_mut().load_bundle(&bundle);
        let code = if report.is_ok() { handle.ok() } else { ISCRS_PARTIAL };
        handle.last_report = Some(json(&report));
        code
    })
}

/// Load a PRECOMPILED map bundle (`iscrs bundle --compiled` output, or
/// any `{"format":"interscript-isc-compiled-bundle","version":1,"maps":{...}}`
/// document), dependency-first. Same contract as [`iscrs_load_bundle`]:
/// returns [`ISCRS_PARTIAL`] when some maps did not resolve and the rest
/// loaded; [`iscrs_last_load_report`] carries the report. Only a
/// malformed document is an error.
///
/// # Safety
///
/// `json_ptr` must be valid for reads of `json_len` bytes when non-zero.
#[no_mangle]
pub unsafe extern "C" fn iscrs_load_compiled_bundle(
    engine: *mut Handle,
    json_ptr: *const u8,
    json_len: usize,
) -> c_int {
    guarded(engine, |handle| {
        let Some(text) = (unsafe { input_str(json_ptr, json_len) }) else {
            return handle.invalid("null bundle pointer with a non-zero length");
        };
        let loaded = handle.core.borrow_mut().load_compiled_bundle_json(&text);
        let report: LoadReport = match loaded {
            Ok(report) => report,
            Err(e) => return handle.fail(e.to_string()),
        };
        let code = if report.is_ok() { handle.ok() } else { ISCRS_PARTIAL };
        handle.last_report = Some(json(&report));
        code
    })
}

/// Load one map source under `name` (the address transliteration uses).
/// Its dependencies must already be loaded — the error names every one
/// that is not. Loading an existing name replaces it.
///
/// # Safety
///
/// Input pointers must be valid for reads of their lengths when non-zero.
#[no_mangle]
pub unsafe extern "C" fn iscrs_load_map(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    src_ptr: *const u8,
    src_len: usize,
) -> c_int {
    guarded(engine, |handle| {
        let (Some(name), Some(src)) = (unsafe {
            (input_str(name_ptr, name_len), input_str(src_ptr, src_len))
        }) else {
            return handle.invalid("null map name or source pointer with a non-zero length");
        };
        let result = handle.core.borrow_mut().load_map(&name, &src);
        match result {
            Ok(_) => handle.ok(),
            Err(e) => handle.fail(e.to_string()),
        }
    })
}

/// The JSON `LoadReport` of the last [`iscrs_load_bundle`] on this
/// engine: `{"loaded":[<MapInfo>...],"failed":[["<map>","<error>"],...]}`.
/// An engine that has not loaded a bundle yet returns `null` with
/// length 0.
///
/// # Safety
///
/// Out-parameters, when non-null, must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_last_load_report(
    engine: *mut Handle,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let report = handle.last_report.clone().unwrap_or_default();
        finish(handle, ptr_out, len_out, &report)
    })
}

/// `Interscript.transliterate(map, string)` — stage `main`, no language
/// selection. The output is a module allocation (free with
/// [`iscrs_free`]).
///
/// # Safety
///
/// Input pointers must be valid for reads of their lengths when non-zero;
/// out-parameters must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_transliterate(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    text_ptr: *const u8,
    text_len: usize,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let (Some(name), Some(text)) = (unsafe {
            (input_str(name_ptr, name_len), input_str(text_ptr, text_len))
        }) else {
            return handle.invalid("null map name or text pointer with a non-zero length");
        };
        let result = handle.core.borrow().transliterate(&name, &text);
        match result {
            Ok(out) => finish(handle, ptr_out, len_out, &out),
            Err(e) => handle.fail(e.to_string()),
        }
    })
}

/// ISC-WF-1 W3: transliterate with a language selection. A null
/// `lang_ptr` is no selection; selecting a language the map does not
/// declare behaves like no selection (§5.1).
///
/// # Safety
///
/// Input pointers must be valid for reads of their lengths when non-zero;
/// out-parameters must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_transliterate_lang(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    text_ptr: *const u8,
    text_len: usize,
    lang_ptr: *const u8,
    lang_len: usize,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let (Some(name), Some(text), Some(lang)) = (unsafe {
            (
                input_str(name_ptr, name_len),
                input_str(text_ptr, text_len),
                input_str(lang_ptr, lang_len),
            )
        }) else {
            return handle.invalid("null map name, text or language pointer with a non-zero length");
        };
        let lang = if lang_ptr.is_null() { None } else { Some(lang.as_ref()) };
        let result = handle.core.borrow().transliterate_lang(&name, &text, lang);
        match result {
            Ok(out) => finish(handle, ptr_out, len_out, &out),
            Err(e) => handle.fail(e.to_string()),
        }
    })
}

/// Run one named stage of a loaded map, with an optional language (a
/// null `lang_ptr` is no selection).
///
/// # Safety
///
/// Input pointers must be valid for reads of their lengths when non-zero;
/// out-parameters must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_transliterate_stage(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    stage_ptr: *const u8,
    stage_len: usize,
    text_ptr: *const u8,
    text_len: usize,
    lang_ptr: *const u8,
    lang_len: usize,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let (Some(name), Some(stage), Some(text), Some(lang)) = (unsafe {
            (
                input_str(name_ptr, name_len),
                input_str(stage_ptr, stage_len),
                input_str(text_ptr, text_len),
                input_str(lang_ptr, lang_len),
            )
        }) else {
            return handle.invalid("null map name, stage, text or language pointer with a non-zero length");
        };
        let lang = if lang_ptr.is_null() { None } else { Some(lang.as_ref()) };
        let result = handle.core.borrow().transliterate_stage(&name, &stage, &text, lang);
        match result {
            Ok(out) => finish(handle, ptr_out, len_out, &out),
            Err(e) => handle.fail(e.to_string()),
        }
    })
}

/// `Interscript.transliterate_each(map, string)` — every result of the
/// to-side `any(...)` alternatives, in Ruby's enumeration order, as a
/// JSON array of strings (allocated; free with [`iscrs_free`]). A null
/// `lang_ptr` is no language selection.
///
/// # Safety
///
/// Input pointers must be valid for reads of their lengths when non-zero;
/// out-parameters must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_transliterate_each(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    stage_ptr: *const u8,
    stage_len: usize,
    text_ptr: *const u8,
    text_len: usize,
    lang_ptr: *const u8,
    lang_len: usize,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let (Some(name), Some(stage), Some(text), Some(lang)) = (unsafe {
            (
                input_str(name_ptr, name_len),
                input_str(stage_ptr, stage_len),
                input_str(text_ptr, text_len),
                input_str(lang_ptr, lang_len),
            )
        }) else {
            return handle.invalid("null map name, stage, text or language pointer with a non-zero length");
        };
        let lang = if lang_ptr.is_null() { None } else { Some(lang.as_ref()) };
        let mut out: Vec<String> = Vec::new();
        let result = handle
            .core
            .borrow()
            .transliterate_each_stage(&name, &stage, &text, lang, &mut |s| out.push(s.to_string()));
        match result {
            Ok(()) => finish(handle, ptr_out, len_out, &json(&out)),
            Err(e) => handle.fail(e.to_string()),
        }
    })
}

/// `iscrs reverse` on stage `main`, no language selection: run the
/// loaded map's document REVERSED (`Document#reverse` parity;
/// dependency documents reverse with it).
///
/// # Safety
///
/// Input pointers must be valid for reads of their lengths when non-zero;
/// out-parameters must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_transliterate_reverse(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    text_ptr: *const u8,
    text_len: usize,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let (Some(name), Some(text)) = (unsafe {
            (input_str(name_ptr, name_len), input_str(text_ptr, text_len))
        }) else {
            return handle.invalid("null map name or text pointer with a non-zero length");
        };
        let result = handle.core.borrow().reverse_stage(&name, "main", &text, None);
        match result {
            Ok(out) => finish(handle, ptr_out, len_out, &out),
            Err(e) => handle.fail(e.to_string()),
        }
    })
}

/// `iscrs reverse` with a named stage and an optional language selection
/// (a null `lang_ptr` is no selection): run the loaded map's document
/// REVERSED.
///
/// # Safety
///
/// Input pointers must be valid for reads of their lengths when non-zero;
/// out-parameters must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_transliterate_reverse_stage(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    stage_ptr: *const u8,
    stage_len: usize,
    text_ptr: *const u8,
    text_len: usize,
    lang_ptr: *const u8,
    lang_len: usize,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let (Some(name), Some(stage), Some(text), Some(lang)) = (unsafe {
            (
                input_str(name_ptr, name_len),
                input_str(stage_ptr, stage_len),
                input_str(text_ptr, text_len),
                input_str(lang_ptr, lang_len),
            )
        }) else {
            return handle.invalid("null map name, stage, text or language pointer with a non-zero length");
        };
        let lang = if lang_ptr.is_null() { None } else { Some(lang.as_ref()) };
        let result = handle.core.borrow().reverse_stage(&name, &stage, &text, lang);
        match result {
            Ok(out) => finish(handle, ptr_out, len_out, &out),
            Err(e) => handle.fail(e.to_string()),
        }
    })
}

/// Hand a result to the host once the out-parameters were validated:
/// the text is copied into a module allocation and the handle's error
/// slot is cleared.
fn finish(handle: &mut Handle, ptr_out: *mut *mut u8, len_out: *mut usize, text: &str) -> c_int {
    match unsafe { write_out(ptr_out, len_out, text) } {
        ISCRS_OK => handle.ok(),
        ISCRS_ERR_INVALID_ARGUMENT => handle.invalid("null out-parameter"),
        // `write_out` returns nothing else; an arm that names the code
        // keeps the match total without inventing a status for it.
        code => handle.fail(format!("internal: write_out returned {code}")),
    }
}

/// Refuse null out-parameters before any work is done.
fn require_out(handle: &mut Handle, ptr_out: *const *mut u8, len_out: *const usize) -> bool {
    if out_ok(ptr_out, len_out) {
        true
    } else {
        handle.invalid("null out-parameter");
        false
    }
}

/// How many maps are loaded (dependencies included). A null engine is 0.
#[no_mangle]
pub unsafe extern "C" fn iscrs_map_count(engine: *const Handle) -> usize {
    match unsafe { engine.as_ref() } {
        Some(handle) => handle.core.borrow().len(),
        None => 0,
    }
}

/// 1 when a map is loaded under `name`, 0 when not, a negative code on
/// an invalid argument.
///
/// # Safety
///
/// `name_ptr` must be valid for reads of `name_len` bytes when non-zero.
#[no_mangle]
pub unsafe extern "C" fn iscrs_has_map(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
) -> c_int {
    guarded(engine, |handle| {
        let Some(name) = (unsafe { input_str(name_ptr, name_len) }) else {
            return handle.invalid("null map name pointer with a non-zero length");
        };
        handle.ok();
        i32::from(handle.core.borrow().contains(name.as_ref()))
    })
}

/// Loaded map names, sorted, as a JSON array of strings (allocated;
/// free with [`iscrs_free`]).
///
/// # Safety
///
/// Out-parameters, when non-null, must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_map_names(
    engine: *mut Handle,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let names = handle.core.borrow().map_names();
        finish(handle, ptr_out, len_out, &json(&names))
    })
}

/// The JSON `MapInfo` of a loaded map — `{"name","system_code","stages",
/// "rulesets","dependencies","languages","tests"}` (serde's snake_case
/// field names), the record the JS facade exposes through its getters.
///
/// # Safety
///
/// `name_ptr` must be valid for reads of `name_len` bytes when non-zero;
/// out-parameters must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_map_info(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let Some(name) = (unsafe { input_str(name_ptr, name_len) }) else {
            return handle.invalid("null map name pointer with a non-zero length");
        };
        let result = handle.core.borrow().info(&name);
        match result {
            Some(info) => finish(handle, ptr_out, len_out, &json(&info)),
            None => handle.fail(format!("map {name:?} is not loaded (load_bundle / load_map first)")),
        }
    })
}

/// Run a loaded map's embedded tests. The JSON `TestReport` is
/// `{"passed":n,"failed":n,"failures":[...]}`.
///
/// # Safety
///
/// `name_ptr` must be valid for reads of `name_len` bytes when non-zero;
/// out-parameters must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_run_map_tests(
    engine: *mut Handle,
    name_ptr: *const u8,
    name_len: usize,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let Some(name) = (unsafe { input_str(name_ptr, name_len) }) else {
            return handle.invalid("null map name pointer with a non-zero length");
        };
        let result = handle.core.borrow().run_tests(&name);
        match result {
            Ok(report) => finish(handle, ptr_out, len_out, &json(&report)),
            Err(e) => handle.fail(e.to_string()),
        }
    })
}

/// The message of the last failed call on this engine (allocated; free
/// with [`iscrs_free`]). After a successful call it is empty — a null
/// pointer with length 0.
///
/// # Safety
///
/// Out-parameters, when non-null, must be writable.
#[no_mangle]
pub unsafe extern "C" fn iscrs_last_error(
    engine: *mut Handle,
    ptr_out: *mut *mut u8,
    len_out: *mut usize,
) -> c_int {
    guarded(engine, |handle| {
        if !require_out(handle, ptr_out, len_out) {
            return ISCRS_ERR_INVALID_ARGUMENT;
        }
        let message = handle.last_error.clone();
        finish(handle, ptr_out, len_out, &message)
    })
}

#[cfg(test)]
mod tests {
    //! The ABI, exercised natively through its own raw functions: the
    //! status codes, the out-parameter protocol, the ownership rules and
    //! the panic boundary — none of which need a wasm runtime. The
    //! module-in-wasmtime proof is `tests/wasm_capi.rs`.

    use super::*;
    use std::ffi::CString;

    const MAP: &str = r#"system "T:capi:1" { stage main { parallel { sub "a" "b" } } }"#;
    const NEEDS_LIB: &str = r#"system "T:capi-dep:1" { dependency "capi-lib" stage main { parallel { sub "x" "y" } } }"#;

    fn engine() -> *mut Handle {
        let engine = iscrs_engine_new();
        assert!(!engine.is_null());
        engine
    }

    /// A module allocation as a typed, checked pointer. `iscrs_alloc`
    /// hands out a raw pointer; every test-side dereference goes through
    /// this, so non-nullness is established once, here, and the pointer
    /// that reaches the dereference is a `NonNull`'s.
    fn checked(ptr: *mut u8, what: &str) -> std::ptr::NonNull<u8> {
        if ptr.is_null() {
            panic!("{what}: iscrs_alloc returned null");
        }
        // SAFETY: non-null, checked immediately above.
        unsafe { std::ptr::NonNull::new_unchecked(ptr) }
    }

    /// Write `bytes` into module memory the way a host does. An empty
    /// input needs no allocation (null, 0 is the empty input).
    fn put(bytes: &[u8]) -> (*const u8, usize) {
        let ptr = iscrs_alloc(bytes.len());
        if bytes.is_empty() {
            return (ptr, 0);
        }
        let ptr = checked(ptr, "input buffer");
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.as_ptr(), bytes.len()) };
        (ptr.as_ptr(), bytes.len())
    }

    /// The out-parameter cell: one 8-byte allocation carrying the
    /// pointer at offset 0 and the length at `size_of::<*mut u8>()`,
    /// held as a checked `NonNull`; every read still guards the derived
    /// addresses before dereferencing them.
    struct Cell {
        ptr: std::ptr::NonNull<u8>,
    }

    impl Cell {
        fn new() -> Cell {
            let size = std::mem::size_of::<*mut u8>() + std::mem::size_of::<usize>();
            Cell { ptr: checked(iscrs_alloc(size), "out-parameter cell") }
        }
        /// The out-parameter pair a host passes: `(p, p + 4)` on wasm32.
        fn out(&self) -> (*mut *mut u8, *mut usize) {
            let base = self.ptr.as_ptr();
            unsafe {
                (
                    base as *mut *mut u8,
                    base.add(std::mem::size_of::<*mut u8>()) as *mut usize,
                )
            }
        }
        /// Read back the `(ptr, len)` the module wrote.
        fn read(&self) -> (*mut u8, usize) {
            let (out_ptr, out_len) = self.out();
            if out_ptr.is_null() || out_len.is_null() {
                panic!("the out-parameter cell addresses are null");
            }
            // SAFETY: both addresses checked non-null immediately above;
            // they point into the cell's own allocation.
            unsafe { (*out_ptr, *out_len) }
        }
        /// Read back the `(ptr, len)` the module wrote, as the text a
        /// host reads from linear memory (null with length 0 is "").
        fn take(&self) -> String {
            let (ptr, len) = self.read();
            let text = if ptr.is_null() {
                assert_eq!(len, 0, "a null pointer is only ever returned with length 0");
                String::new()
            } else {
                unsafe { String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned() }
            };
            unsafe { iscrs_free(ptr, len) };
            text
        }
    }

    fn release(input: (*const u8, usize)) {
        unsafe { iscrs_free(input.0 as *mut u8, input.1) };
    }

    #[test]
    fn version_is_the_crate_version_and_is_freed() {
        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_version(p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn null_out_parameters_are_an_invalid_argument() {
        assert_eq!(unsafe { iscrs_version(std::ptr::null_mut(), std::ptr::null_mut()) },
            ISCRS_ERR_INVALID_ARGUMENT);
        // Checked before any work: an engine with no maps still reports
        // the argument, not the missing map.
        let engine = engine();
        let (name, name_len) = put(b"capi");
        let (text, text_len) = put(b"a");
        assert_eq!(
            unsafe { iscrs_transliterate(engine, name, name_len, text, text_len, std::ptr::null_mut(), std::ptr::null_mut()) },
            ISCRS_ERR_INVALID_ARGUMENT
        );
        let cell = Cell::new();
        let (p, l) = cell.out();
        unsafe { iscrs_last_error(engine, p, l) };
        assert_eq!(cell.take(), "null out-parameter");
        assert_eq!(unsafe { iscrs_map_names(engine, std::ptr::null_mut(), l) }, ISCRS_ERR_INVALID_ARGUMENT);
        release((name, name_len));
        release((text, text_len));
        unsafe { iscrs_engine_free(engine) };
    }

    /// The backstop itself, independent of any export's pre-check: a
    /// null pointer on either side of the out-parameter pair writes
    /// nothing through the other, and a valid pair still writes.
    #[test]
    fn write_out_refuses_a_null_out_parameter_by_itself() {
        let cell = Cell::new();
        let (ptr_out, len_out) = cell.out();
        let empty = (std::ptr::null_mut::<u8>(), 0usize);
        unsafe {
            assert_eq!(write_out(std::ptr::null_mut(), len_out, "text"), ISCRS_ERR_INVALID_ARGUMENT);
            assert_eq!(cell.read(), empty, "nothing written through the non-null side");
            assert_eq!(write_out(ptr_out, std::ptr::null_mut(), "text"), ISCRS_ERR_INVALID_ARGUMENT);
            assert_eq!(cell.read(), empty, "nothing written through the non-null side");
            assert_eq!(write_out(ptr_out, len_out, "text"), ISCRS_OK);
        }
        assert_eq!(cell.take(), "text");
    }

    #[test]
    fn a_null_engine_is_an_invalid_argument_not_a_crash() {
        let (name, name_len) = put(b"capi");
        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(
            unsafe { iscrs_transliterate(std::ptr::null_mut(), name, name_len, name, name_len, p, l) },
            ISCRS_ERR_INVALID_ARGUMENT
        );
        assert_eq!(unsafe { iscrs_map_count(std::ptr::null()) }, 0);
        // Nothing was written through the out-parameters.
        assert_eq!(cell.read(), (std::ptr::null_mut(), 0));
        unsafe { iscrs_engine_free(std::ptr::null_mut()) };
        release((name, name_len));
    }

    #[test]
    fn null_pointer_with_a_length_is_an_invalid_argument() {
        let engine = engine();
        let cell = Cell::new();
        let (p, l) = cell.out();
        // A null pointer with a zero length is the empty string — a map
        // lookup under "", which is the engine's own error ...
        assert_eq!(unsafe { iscrs_transliterate(engine, std::ptr::null(), 0, std::ptr::null(), 0, p, l) }, ISCRS_ERR_ENGINE);
        unsafe { iscrs_last_error(engine, p, l) };
        assert_eq!(cell.take(), "couldn't locate map \"\"");
        // ... but a null pointer with a non-zero length is refused before
        // the engine runs.
        assert_eq!(unsafe { iscrs_transliterate(engine, std::ptr::null(), 3, std::ptr::null(), 0, p, l) },
            ISCRS_ERR_INVALID_ARGUMENT);
        unsafe { iscrs_last_error(engine, p, l) };
        assert_eq!(cell.take(), "null map name or text pointer with a non-zero length");
        assert_eq!(unsafe { iscrs_load_bundle(engine, std::ptr::null(), 7) }, ISCRS_ERR_INVALID_ARGUMENT);
        assert_eq!(unsafe { iscrs_has_map(engine, std::ptr::null(), 1) }, ISCRS_ERR_INVALID_ARGUMENT);
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn load_map_then_transliterate_round_trips_bytes() {
        let engine = engine();
        let (name, name_len) = put("capi".as_bytes());
        let (src, src_len) = put(MAP.as_bytes());
        assert_eq!(unsafe { iscrs_load_map(engine, name, name_len, src, src_len) }, ISCRS_OK);
        assert_eq!(unsafe { iscrs_map_count(engine) }, 1);
        assert_eq!(unsafe { iscrs_has_map(engine, name, name_len) }, 1);

        let (text, text_len) = put("aaa".as_bytes());
        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_transliterate(engine, name, name_len, text, text_len, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "bbb");

        // Empty in, empty out: a null pointer with length 0, nothing to free.
        assert_eq!(unsafe { iscrs_transliterate(engine, name, name_len, std::ptr::null(), 0, p, l) }, ISCRS_OK);
        assert_eq!(cell.read(), (std::ptr::null_mut(), 0));
        unsafe { iscrs_free(std::ptr::null_mut(), 0) };

        // The same bytes as the engine produces natively.
        let mut core = Core::new();
        core.load_map("capi", MAP).unwrap();
        assert_eq!(core.transliterate("capi", "aaa").unwrap(), "bbb");

        for (ptr, len) in [(name, name_len), (src, src_len), (text, text_len)] {
            release((ptr, len));
        }
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn an_unknown_map_is_an_engine_error_with_a_message() {
        let engine = engine();
        let (name, name_len) = put(b"nope");
        let (text, text_len) = put(b"a");
        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_transliterate(engine, name, name_len, text, text_len, p, l) }, ISCRS_ERR_ENGINE);
        let (pp, ll) = cell.out();
        unsafe { iscrs_last_error(engine, pp, ll) };
        let message = cell.take();
        assert!(message.contains("nope"), "{message}");
        // The message the JS facade throws for the same call.
        assert_eq!(message, crate::Error::MapNotFound("nope".to_string()).to_string());
        // A success clears it.
        assert_eq!(unsafe { iscrs_has_map(engine, name, name_len) }, 0);
        unsafe { iscrs_last_error(engine, pp, ll) };
        assert_eq!(cell.read(), (std::ptr::null_mut(), 0));
        release((name, name_len));
        release((text, text_len));
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn a_broken_source_fails_with_the_parse_error_and_loads_nothing() {
        let engine = engine();
        let (name, name_len) = put(b"broken");
        let (src, src_len) = put(br#"system "T:broken:1" {"#);
        assert_eq!(unsafe { iscrs_load_map(engine, name, name_len, src, src_len) }, ISCRS_ERR_ENGINE);
        let cell = Cell::new();
        let (p, l) = cell.out();
        unsafe { iscrs_last_error(engine, p, l) };
        assert!(cell.take().contains("parse failed in broken"));
        assert_eq!(unsafe { iscrs_map_count(engine) }, 0);
        release((name, name_len));
        release((src, src_len));
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn load_bundle_reports_partial_and_keeps_the_report() {
        let engine = engine();
        let mut bundle = Bundle::new();
        bundle.insert("capi", MAP);
        bundle.insert("capi-dep", NEEDS_LIB);
        bundle.insert("capi-broken", "system \"T:capi-broken:1\" {");
        let (json, json_len) = put(bundle.to_json().unwrap().as_bytes());
        // Two maps cannot build: the one with the missing library and the
        // unparseable one. The good one loaded.
        assert_eq!(unsafe { iscrs_load_bundle(engine, json, json_len) }, ISCRS_PARTIAL);
        assert_eq!(unsafe { iscrs_map_count(engine) }, 1);

        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_last_load_report(engine, p, l) }, ISCRS_OK);
        let report: serde_json::Value = serde_json::from_str(&cell.take()).unwrap();
        assert_eq!(report["loaded"][0]["name"], "capi");
        let failed: Vec<&str> = report["failed"].as_array().unwrap().iter().map(|f| f[0].as_str().unwrap()).collect();
        assert_eq!(failed, vec!["capi-broken", "capi-dep"]);

        // A clean bundle is OK.
        let mut clean = Bundle::new();
        clean.insert("capi", MAP);
        let (json, json_len) = put(clean.to_json().unwrap().as_bytes());
        assert_eq!(unsafe { iscrs_load_bundle(engine, json, json_len) }, ISCRS_OK);
        release((json, json_len));
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn load_compiled_bundle_round_trips_and_reports_partial() {
        const LIB: &str = r#"system "T:capi-lib:1" { stage main { parallel { sub "z" "w" } } }"#;
        let mut sources = Bundle::new();
        sources.insert("capi", MAP);
        sources.insert("capi-lib", LIB);
        sources.insert("capi-dep", NEEDS_LIB);
        let (compiled, report) = crate::compiled::CompiledBundle::compile(&sources);
        assert!(report.is_ok(), "{:?}", report.failed);

        // A compiled bundle missing its dependency is PARTIAL: the map
        // that builds loads, the dependent one is named in the report.
        let mut partial = compiled.clone();
        partial.maps.remove("capi-lib");
        let engine = engine();
        let (json, json_len) = put(partial.to_json().unwrap().as_bytes());
        assert_eq!(unsafe { iscrs_load_compiled_bundle(engine, json, json_len) }, ISCRS_PARTIAL);
        assert_eq!(unsafe { iscrs_map_count(engine) }, 1);
        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_last_load_report(engine, p, l) }, ISCRS_OK);
        let report: serde_json::Value = serde_json::from_str(&cell.take()).unwrap();
        assert_eq!(report["loaded"][0]["name"], "capi");
        assert_eq!(report["failed"][0][0], "capi-dep");
        release((json, json_len));

        // The full bundle loads OK over the same engine (the shared
        // "capi" document is reused, the dependency now resolves).
        let (json, json_len) = put(compiled.to_json().unwrap().as_bytes());
        assert_eq!(unsafe { iscrs_load_compiled_bundle(engine, json, json_len) }, ISCRS_OK);
        assert_eq!(unsafe { iscrs_map_count(engine) }, 3);
        let (name, name_len) = put(b"capi");
        let (text, text_len) = put(b"a");
        assert_eq!(unsafe { iscrs_transliterate(engine, name, name_len, text, text_len, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "b");
        let (dep, dep_len) = put(b"capi-dep");
        assert_eq!(unsafe { iscrs_transliterate(engine, dep, dep_len, text, text_len, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "a");
        release((json, json_len));
        release((name, name_len));
        release((dep, dep_len));
        release((text, text_len));

        // A wrong discriminator is a document error, not a half-load.
        let (json, json_len) = put(br#"{"format":"nope","version":1,"maps":{}}"#);
        assert_eq!(unsafe { iscrs_load_compiled_bundle(engine, json, json_len) }, ISCRS_ERR_ENGINE);
        unsafe { iscrs_last_error(engine, p, l) };
        assert!(cell.take().contains("expected format"));
        release((json, json_len));
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn a_malformed_bundle_is_an_error_and_sets_no_report() {
        let engine = engine();
        let (json, json_len) = put(b"{\"format\":\"nope\",\"version\":1,\"maps\":{}}");
        assert_eq!(unsafe { iscrs_load_bundle(engine, json, json_len) }, ISCRS_ERR_ENGINE);
        let cell = Cell::new();
        let (p, l) = cell.out();
        unsafe { iscrs_last_error(engine, p, l) };
        assert!(cell.take().contains("expected format"));
        // No bundle was loaded: no report (an empty string).
        assert_eq!(unsafe { iscrs_last_load_report(engine, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "");
        release((json, json_len));
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn introspection_is_json() {
        let engine = engine();
        let mut bundle = Bundle::new();
        bundle.insert("capi", MAP);
        bundle.insert("capi-dep", NEEDS_LIB);
        // Load the map with the missing dependency through load_map so the
        // engine holds exactly one map.
        let (name, name_len) = put(b"capi");
        let (src, src_len) = put(MAP.as_bytes());
        assert_eq!(unsafe { iscrs_load_map(engine, name, name_len, src, src_len) }, ISCRS_OK);

        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_map_names(engine, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), r#"["capi"]"#);

        assert_eq!(unsafe { iscrs_map_info(engine, name, name_len, p, l) }, ISCRS_OK);
        let info: serde_json::Value = serde_json::from_str(&cell.take()).unwrap();
        assert_eq!(info["name"], "capi");
        assert_eq!(info["system_code"], "T:capi:1");
        assert_eq!(info["stages"], serde_json::json!(["main"]));
        assert_eq!(info["tests"], 0);

        assert_eq!(unsafe { iscrs_run_map_tests(engine, name, name_len, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), r#"{"passed":0,"failed":0,"failures":[]}"#);

        // An unknown map's info is an error naming it.
        let (nope, nope_len) = put(b"nope");
        assert_eq!(unsafe { iscrs_map_info(engine, nope, nope_len, p, l) }, ISCRS_ERR_ENGINE);
        unsafe { iscrs_last_error(engine, p, l) };
        assert_eq!(cell.take(), "map \"nope\" is not loaded (load_bundle / load_map first)");

        for (ptr, len) in [(name, name_len), (src, src_len), (nope, nope_len)] {
            release((ptr, len));
        }
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn invalid_utf8_is_replaced_not_rejected() {
        let engine = engine();
        let (name, name_len) = put(b"capi");
        let (src, src_len) = put(MAP.as_bytes());
        assert_eq!(unsafe { iscrs_load_map(engine, name, name_len, src, src_len) }, ISCRS_OK);
        // "a", a lone 0xFF byte, "a".
        let (text, text_len) = put(&[b'a', 0xFF, b'a']);
        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_transliterate(engine, name, name_len, text, text_len, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "b\u{FFFD}b");
        // What a JS host sends for the same bytes: `TextEncoder` applies
        // the same replacement, and the engine is byte-exact on that text.
        let mut core = Core::new();
        core.load_map("capi", MAP).unwrap();
        assert_eq!(core.transliterate("capi", "a\u{FFFD}a").unwrap(), "b\u{FFFD}b");
        for (ptr, len) in [(name, name_len), (src, src_len), (text, text_len)] {
            release((ptr, len));
        }
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn embedded_nul_survives_the_boundary() {
        // ptr+len inputs are binary-safe: an interior NUL is a character.
        let engine = engine();
        let (name, name_len) = put("capi".as_bytes());
        let (src, src_len) = put(MAP.as_bytes());
        assert_eq!(unsafe { iscrs_load_map(engine, name, name_len, src, src_len) }, ISCRS_OK);
        let (text, text_len) = put(b"a\0a");
        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_transliterate(engine, name, name_len, text, text_len, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "b\0b");
        for (ptr, len) in [(name, name_len), (src, src_len), (text, text_len)] {
            release((ptr, len));
        }
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn language_and_stage_selection_thread_through() {
        let engine = engine();
        let (name, name_len) = put("capi".as_bytes());
        let (src, src_len) = put(MAP.as_bytes());
        assert_eq!(unsafe { iscrs_load_map(engine, name, name_len, src, src_len) }, ISCRS_OK);
        let (text, text_len) = put(b"a");
        let (lang, lang_len) = put(b"und");
        let (stage, stage_len) = put(b"main");
        let cell = Cell::new();
        let (p, l) = cell.out();

        // No language selection: a null pointer.
        assert_eq!(unsafe { iscrs_transliterate_lang(engine, name, name_len, text, text_len, std::ptr::null(), 0, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "b");
        // A selection the map does not declare is inert.
        assert_eq!(unsafe { iscrs_transliterate_lang(engine, name, name_len, text, text_len, lang, lang_len, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "b");
        assert_eq!(unsafe { iscrs_transliterate_stage(engine, name, name_len, stage, stage_len, text, text_len, lang, lang_len, p, l) }, ISCRS_OK);
        assert_eq!(cell.take(), "b");
        // An unknown stage is an engine error, with the engine's message.
        let (nope, nope_len) = put(b"nope");
        assert_eq!(unsafe { iscrs_transliterate_stage(engine, name, name_len, nope, nope_len, text, text_len, std::ptr::null(), 0, p, l) }, ISCRS_ERR_ENGINE);
        unsafe { iscrs_last_error(engine, p, l) };
        let message = cell.take();
        let mut core = Core::new();
        core.load_map("capi", MAP).unwrap();
        assert_eq!(message, core.transliterate_stage("capi", "nope", "a", None).unwrap_err().to_string());

        for (ptr, len) in [(name, name_len), (src, src_len), (text, text_len), (lang, lang_len), (stage, stage_len), (nope, nope_len)] {
            release((ptr, len));
        }
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn each_returns_the_alternatives_as_a_json_array() {
        const EACH: &str = r#"system "T:capi-each:1" {
stage main {
  sub "X" any(["a", "b"])
  sub "Y" any(["c", "d"])
}
stage alt { sub "X" "z" }
}"#;
        let engine = engine();
        let (name, name_len) = put(b"capi-each");
        let (src, src_len) = put(EACH.as_bytes());
        assert_eq!(unsafe { iscrs_load_map(engine, name, name_len, src, src_len) }, ISCRS_OK);
        let (text, text_len) = put(b"XY");
        let (stage, stage_len) = put(b"main");
        let cell = Cell::new();
        let (p, l) = cell.out();

        // Ruby order: the first choice varies slowest.
        assert_eq!(
            unsafe {
                iscrs_transliterate_each(
                    engine, name, name_len, stage, stage_len, text, text_len,
                    std::ptr::null(), 0, p, l,
                )
            },
            ISCRS_OK
        );
        assert_eq!(cell.take(), r#"["ac","ad","bc","bd"]"#);

        // A different stage, with a language that is not declared (inert).
        let (alt, alt_len) = put(b"alt");
        let (lang, lang_len) = put(b"und");
        assert_eq!(
            unsafe {
                iscrs_transliterate_each(
                    engine, name, name_len, alt, alt_len, text, text_len, lang, lang_len, p, l,
                )
            },
            ISCRS_OK
        );
        assert_eq!(cell.take(), r#"["zY"]"#);

        // The same enumeration as the native engine.
        let mut core = Core::new();
        core.load_map("capi-each", EACH).unwrap();
        let mut want = Vec::new();
        core.transliterate_each("capi-each", "XY", &mut |s| want.push(s.to_string())).unwrap();
        assert_eq!(want, ["ac", "ad", "bc", "bd"]);

        // Unknown stage: the engine's own error message.
        let (nope, nope_len) = put(b"nope");
        assert_eq!(
            unsafe {
                iscrs_transliterate_each(
                    engine, name, name_len, nope, nope_len, text, text_len,
                    std::ptr::null(), 0, p, l,
                )
            },
            ISCRS_ERR_ENGINE
        );
        unsafe { iscrs_last_error(engine, p, l) };
        assert_eq!(
            cell.take(),
            core.transliterate_each_stage("capi-each", "nope", "XY", None, &mut |_| {})
                .unwrap_err()
                .to_string()
        );

        for (ptr, len) in [
            (name, name_len), (src, src_len), (text, text_len), (stage, stage_len),
            (alt, alt_len), (lang, lang_len), (nope, nope_len),
        ] {
            release((ptr, len));
        }
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn reverse_runs_the_reversed_document() {
        const REV: &str = r#"system "T:capi-rev-Cyrl-Latn:1" {
stage main { sub "а" "a" }
stage alt { sub "б" "b" }
}"#;
        let engine = engine();
        let (name, name_len) = put(b"capi-rev-Cyrl-Latn-1");
        let (src, src_len) = put(REV.as_bytes());
        assert_eq!(unsafe { iscrs_load_map(engine, name, name_len, src, src_len) }, ISCRS_OK);
        let cell = Cell::new();
        let (p, l) = cell.out();

        // Forward: а -> a.
        let (a_cyr, a_cyr_len) = put("а".as_bytes());
        assert_eq!(
            unsafe { iscrs_transliterate(engine, name, name_len, a_cyr, a_cyr_len, p, l) },
            ISCRS_OK
        );
        assert_eq!(cell.take(), "a");

        // Reverse mode: a -> а (`iscrs reverse`).
        let (a_lat, a_lat_len) = put(b"a");
        assert_eq!(
            unsafe { iscrs_transliterate_reverse(engine, name, name_len, a_lat, a_lat_len, p, l) },
            ISCRS_OK
        );
        assert_eq!(cell.take(), "а");

        // A named stage through the full signature, no language selection.
        let (stage, stage_len) = put(b"alt");
        let (b_lat, b_lat_len) = put(b"b");
        assert_eq!(
            unsafe {
                iscrs_transliterate_reverse_stage(
                    engine, name, name_len, stage, stage_len, b_lat, b_lat_len,
                    std::ptr::null(), 0, p, l,
                )
            },
            ISCRS_OK
        );
        assert_eq!(cell.take(), "б");

        // Reverse-name lookup through the ordinary exports: the reversed
        // code runs the loaded forward map reversed (DSL.parse parity).
        let (rev_name, rev_len) = put(b"capi-rev-Latn-Cyrl-1");
        assert_eq!(
            unsafe { iscrs_transliterate(engine, rev_name, rev_len, a_lat, a_lat_len, p, l) },
            ISCRS_OK
        );
        assert_eq!(cell.take(), "а");
        // Reverse mode on the reversed code resolves the forward document
        // reversed and then reverses it back: the CLI's load + reverse.
        assert_eq!(
            unsafe { iscrs_transliterate_reverse(engine, rev_name, rev_len, a_cyr, a_cyr_len, p, l) },
            ISCRS_OK
        );
        assert_eq!(cell.take(), "a");

        // Unknown map: the engine's own message.
        let (nope, nope_len) = put(b"capi-rev-nope");
        assert_eq!(
            unsafe { iscrs_transliterate_reverse(engine, nope, nope_len, a_lat, a_lat_len, p, l) },
            ISCRS_ERR_ENGINE
        );
        unsafe { iscrs_last_error(engine, p, l) };
        let mut core = Core::new();
        core.load_map("capi-rev-Cyrl-Latn-1", REV).unwrap();
        assert_eq!(
            cell.take(),
            core.reverse_stage("capi-rev-nope", "main", "a", None).unwrap_err().to_string()
        );
        // Null out-parameters are refused before any work.
        assert_eq!(
            unsafe {
                iscrs_transliterate_reverse(
                    engine, name, name_len, a_lat, a_lat_len,
                    std::ptr::null_mut(), std::ptr::null_mut(),
                )
            },
            ISCRS_ERR_INVALID_ARGUMENT
        );
        assert_eq!(
            unsafe {
                iscrs_transliterate_each(
                    engine, name, name_len, stage, stage_len, a_lat, a_lat_len,
                    std::ptr::null(), 0, std::ptr::null_mut(), std::ptr::null_mut(),
                )
            },
            ISCRS_ERR_INVALID_ARGUMENT
        );

        for (ptr, len) in [
            (name, name_len), (src, src_len), (a_cyr, a_cyr_len), (a_lat, a_lat_len),
            (stage, stage_len), (b_lat, b_lat_len), (rev_name, rev_len), (nope, nope_len),
        ] {
            release((ptr, len));
        }
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn engines_are_isolated() {
        let a = engine();
        let b = engine();
        let (name, name_len) = put(b"capi");
        let (src, src_len) = put(MAP.as_bytes());
        assert_eq!(unsafe { iscrs_load_map(a, name, name_len, src, src_len) }, ISCRS_OK);
        assert_eq!(unsafe { iscrs_map_count(a) }, 1);
        assert_eq!(unsafe { iscrs_map_count(b) }, 0);
        assert_eq!(unsafe { iscrs_has_map(b, name, name_len) }, 0);
        // Freeing one leaves the other whole.
        unsafe { iscrs_engine_free(b) };
        assert_eq!(unsafe { iscrs_map_count(a) }, 1);
        release((name, name_len));
        release((src, src_len));
        unsafe { iscrs_engine_free(a) };
    }

    #[test]
    fn alloc_and_free_round_trip() {
        assert!(iscrs_alloc(0).is_null(), "zero length is null");
        let ptr = checked(iscrs_alloc(16), "16-byte buffer");
        // SAFETY: `ptr` is a checked non-null allocation of 16 bytes,
        // valid for the duration of this block.
        unsafe {
            std::ptr::write_bytes(ptr.as_ptr(), 0xAB, 16);
            assert_eq!(std::slice::from_raw_parts(ptr.as_ptr(), 16), [0xAB; 16]);
            iscrs_free(ptr.as_ptr(), 16);
        }
    }

    #[test]
    fn the_boundary_turns_a_panic_into_a_code() {
        // Through the real exports: a null out-parameter inside the
        // guarded region exercises the same path a panic takes (the
        // closure returns a code; nothing escapes). Then the boundary
        // itself, with a closure that panics.
        let engine = engine();
        let cell = Cell::new();
        let (p, l) = cell.out();
        let code = guarded(engine, |_| panic!("boom \u{1F916}"));
        assert_eq!(code, ISCRS_ERR_PANIC);
        unsafe { iscrs_last_error(engine, p, l) };
        assert_eq!(cell.take(), "panic: boom \u{1F916}");

        // A String payload too.
        assert_eq!(guarded(engine, |_| panic!("{}", String::from("owned"))), ISCRS_ERR_PANIC);
        unsafe { iscrs_last_error(engine, p, l) };
        assert_eq!(cell.take(), "panic: owned");
        // The handle is still usable afterwards.
        assert_eq!(unsafe { iscrs_map_count(engine) }, 0);
        unsafe { iscrs_engine_free(engine) };
    }

    #[test]
    fn c_strings_are_not_the_protocol() {
        // ptr+len, not NUL-terminated: a trailing NUL is part of the input.
        let name = CString::new("capi").unwrap();
        let engine = engine();
        let cell = Cell::new();
        let (p, l) = cell.out();
        assert_eq!(unsafe { iscrs_has_map(engine, name.as_ptr() as *const u8, name.count_bytes() + 1) }, 0);
        unsafe { iscrs_last_error(engine, p, l) };
        assert_eq!(cell.read(), (std::ptr::null_mut(), 0));
        unsafe { iscrs_engine_free(engine) };
    }
}
