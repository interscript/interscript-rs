//! interscript-rs — Rust runtime for Interscript ISC maps.
//!
//! Parses `.isc` maps through the canonical parsanol grammar
//! (`grammar/isc.parg`) and executes the standard map subset
//! end-to-end: parallel stages, sub rules with before/after boundary
//! constraints, any() classes, boundary anchors, aliased map/stage
//! dependencies (`.isc`/`.iml` libraries), and the embedded per-map
//! tests. Semantics mirror `interscript-ruby`'s
//! `Interscript::Interpreter` (the conformance-proven runtime).
//!
//! Two entry points, one pipeline:
//!
//! * [`Runtime`] — maps resolved over a filesystem load path
//!   (`Interscript.locate` parity). The CLI's engine.
//! * [`Engine`] (`src/engine.rs`) — the same parse/build/execute calls
//!   over map SOURCES, for hosts with no filesystem: the wasm32 facade
//!   (`src/wasm.rs`, feature `wasm`), worker isolates, extension
//!   embeds. Sources arrive as a [`Bundle`] (`iscrs bundle` writes one).
//!
//! Two facades over that engine, one kernel: the wasm-bindgen facade
//! (`src/wasm.rs`) for JavaScript hosts, and a C ABI (`src/capi.rs`,
//! feature `capi`) for every other host — wasmtime-rb, wasmtime-py, any
//! C-ABI caller — so no host family needs wasm-bindgen's internals.
//!
//! Feature gates (`Cargo.toml`): `ml` (IMF v1 + ONNX Runtime) and
//! `fetch` (the maps-corpus download channel) are native-only and
//! default-on; `--no-default-features --features wasm` is the
//! wasm32-unknown-unknown build.

/// The engine crate's version, as the C ABI and the wasm facade report it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod builder;
#[cfg(feature = "capi")]
pub mod capi;
pub mod compiled;
pub mod detector;
pub mod document;
pub mod engine;
pub mod error;
#[cfg(feature = "fetch")]
pub mod fetch;
pub mod grammar;
#[cfg(feature = "ml")]
pub mod imf;
pub mod interpreter;
pub mod item;
pub mod locate;
pub mod program;
pub mod reverse;
pub mod stdlib;
pub mod tree;
#[cfg(feature = "wasm")]
pub mod wasm;

pub use compiled::{CompiledBundle, CompiledDocument};
pub use document::{Document, Stage, StageItem, Sub, SubTo, Tests};
pub use engine::{Bundle, Engine, MapInfo, TestReport};
pub use error::{Error, Result};
pub use interpreter::Runtime;
pub use item::Item;
