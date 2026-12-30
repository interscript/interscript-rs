//! The wasm32 facade — `@interscript/engine-wasm`.
//!
//! A thin, typed projection of `crate::engine` (the source-string
//! runtime): no fs, no env, no paths, no clocks — the surface is
//! strings in, strings out, so the same binary runs unchanged under a
//! browser, a worker isolate, workerd and Node. Every call delegates to
//! the same parse/build/execute pipeline the native CLI uses; the
//! determinism claim is not asserted here, it is RECORDED — see
//! `tools/wasm/README.md` (Parity) for the native-vs-Node-vs-browser
//! vs-workerd byte-identity runs and their shas, and
//! `tools/wasm-parity/parity.mjs` for the harness that produces them.
//!
//! Two surfaces, one engine:
//!
//! * `Engine` — an owned instance (`new Engine()`). Isolated state, so
//!   a host that serves many tenants can hold one per tenant and drop
//!   it wholesale.
//! * module-level functions over one process-wide default engine —
//!   `loadBundle` + `transliterate` is the whole integration for a
//!   worker that serves one map set.
//!
//! Strings cross the boundary as UTF-8 both ways. A JS string holding
//! lone surrogates cannot be encoded as UTF-8; wasm-bindgen replaces
//! them with U+FFFD on the way in (the same replacement the platform's
//! `TextEncoder` performs) — the engine itself is byte-exact on
//! well-formed input, which is what the parity harness pins.

use crate::engine::{Bundle, Engine as Core, LoadReport as CoreReport, MapInfo as CoreInfo,
    TestReport as CoreTests};
use js_sys::JsString;
use std::cell::RefCell;
use wasm_bindgen::prelude::*;

/// The map runtime: a name-keyed set of loaded ISC map documents.
#[wasm_bindgen]
pub struct Engine {
    core: Core,
}

impl Default for Engine {
    fn default() -> Self {
        Engine { core: Core::new() }
    }
}

/// What a loaded map looks like from the outside.
#[wasm_bindgen]
pub struct MapInfo {
    info: CoreInfo,
}

/// What a `loadBundle` call produced — the maps that built and the maps
/// that did not, with the reason.
#[wasm_bindgen]
pub struct LoadReport {
    report: CoreReport,
}

/// A map's embedded test run.
#[wasm_bindgen]
pub struct TestReport {
    report: CoreTests,
}

#[wasm_bindgen]
impl Engine {
    /// An empty engine. Maps arrive through `loadMap` / `loadBundle`.
    #[wasm_bindgen(constructor)]
    pub fn new() -> Engine {
        Engine::default()
    }

    /// Load one map source under `name` (the address transliteration
    /// uses). Its dependencies must already be loaded — the error names
    /// every one that is not. Loading an existing name replaces it.
    #[wasm_bindgen(js_name = loadMap)]
    pub fn load_map(&mut self, name: &str, source: &str) -> Result<MapInfo, JsValue> {
        self.core.load_map(name, source).map(MapInfo::new).map_err(into_js)
    }

    /// Load a self-contained map bundle (`iscrs bundle` output, or any
    /// `{"format":"interscript-isc-bundle","version":1,"maps":{...}}`
    /// document). Maps build dependency-first. Per-map tolerant: one
    /// unbuildable map fails itself and its importers, and the report
    /// says which — the rest of the bundle still loads. Only a malformed
    /// bundle document throws.
    #[wasm_bindgen(js_name = loadBundle)]
    pub fn load_bundle(&mut self, json: &str) -> Result<LoadReport, JsValue> {
        let bundle = Bundle::parse(json).map_err(into_js)?;
        Ok(LoadReport::new(self.core.load_bundle(&bundle)))
    }

    /// Load a PRECOMPILED bundle (`iscrs bundle --compiled` output, or
    /// any `{"format":"interscript-isc-compiled-bundle","version":1,
    /// "maps":{...}}` document): maps deserialize straight into built
    /// documents — no ISC parse, no grammar compile. Same dependency-first,
    /// per-map tolerant report as `loadBundle`.
    #[wasm_bindgen(js_name = loadCompiledBundle)]
    pub fn load_compiled_bundle(&mut self, json: &str) -> Result<LoadReport, JsValue> {
        let report = self.core.load_compiled_bundle_json(json).map_err(into_js)?;
        Ok(LoadReport::new(report))
    }

    /// `Interscript.transliterate(map, string)` — stage `main`, no
    /// language selection.
    #[wasm_bindgen(js_name = transliterate)]
    pub fn transliterate(&self, name: &str, text: &str) -> Result<String, JsValue> {
        self.core.transliterate(name, text).map_err(into_js)
    }

    /// ISC-WF-1 W3: transliterate with a language selection. Passing
    /// `undefined`/`null` is no selection; selecting a language the map
    /// does not declare behaves like no selection.
    #[wasm_bindgen(js_name = transliterateLang)]
    pub fn transliterate_lang(
        &self,
        name: &str,
        text: &str,
        language: Option<String>,
    ) -> Result<String, JsValue> {
        self.core
            .transliterate_lang(name, text, language.as_deref())
            .map_err(into_js)
    }

    /// Run one named stage of a loaded map.
    #[wasm_bindgen(js_name = transliterateStage)]
    pub fn transliterate_stage(
        &self,
        name: &str,
        stage: &str,
        text: &str,
        language: Option<String>,
    ) -> Result<String, JsValue> {
        self.core
            .transliterate_stage(name, stage, text, language.as_deref())
            .map_err(into_js)
    }

    /// `Interscript.transliterate_each(map, string)` — every result of
    /// the to-side `any(...)` alternatives, enumerated as Ruby's
    /// cartesian product (first choice varies slowest). `stage` defaults
    /// to `main`; `language` is the ISC-WF-1 W3 selection
    /// (`undefined`/`null` = none).
    #[wasm_bindgen(js_name = transliterateEach)]
    pub fn transliterate_each(
        &self,
        name: &str,
        text: &str,
        stage: Option<String>,
        language: Option<String>,
    ) -> Result<Vec<JsString>, JsValue> {
        each_strings(&self.core, name, text, stage.as_deref(), language.as_deref())
            .map(|out| js_strings(&out))
            .map_err(into_js)
    }

    /// Reverse-mode transliteration (`iscrs reverse`): run one named
    /// stage of the document REVERSED (`Document#reverse` parity;
    /// dependencies reverse with it). `name` resolves like
    /// `transliterateStage` — the loaded document, else the loaded
    /// reversed-name sibling reversed — and the resolved document is
    /// reversed before execution.
    #[wasm_bindgen(js_name = transliterateReverse)]
    pub fn transliterate_reverse(
        &self,
        name: &str,
        stage: &str,
        text: &str,
        language: Option<String>,
    ) -> Result<String, JsValue> {
        self.core
            .reverse_stage(name, stage, text, language.as_deref())
            .map_err(into_js)
    }

    /// Run a loaded map's embedded tests.
    #[wasm_bindgen(js_name = runMapTests)]
    pub fn run_map_tests(&self, name: &str) -> Result<TestReport, JsValue> {
        self.core.run_tests(name).map(TestReport::new).map_err(into_js)
    }

    /// Executable stage names of a loaded map, sorted.
    #[wasm_bindgen(js_name = stageNames)]
    pub fn stage_names(&self, name: &str) -> Result<Vec<JsString>, JsValue> {
        let info = self.core.info(name).ok_or_else(|| JsValue::from_str(&no_map(name)))?;
        Ok(js_strings(&info.stages))
    }

    /// The `MapInfo` of a loaded map, or `undefined`.
    #[wasm_bindgen(js_name = mapInfo)]
    pub fn map_info(&self, name: &str) -> Option<MapInfo> {
        self.core.info(name).map(MapInfo::new)
    }

    /// Loaded map names, sorted.
    #[wasm_bindgen(js_name = mapNames)]
    pub fn map_names(&self) -> Vec<JsString> {
        js_strings(&self.core.map_names())
    }

    /// How many maps are loaded (dependencies included).
    #[wasm_bindgen(js_name = mapCount)]
    pub fn map_count(&self) -> usize {
        self.core.len()
    }

    #[wasm_bindgen(js_name = hasMap)]
    pub fn has_map(&self, name: &str) -> bool {
        self.core.contains(name)
    }
}

impl MapInfo {
    fn new(info: CoreInfo) -> MapInfo {
        MapInfo { info }
    }

    fn as_json(&self) -> String {
        serde_json::to_string(&self.info).unwrap_or_else(|_| "{}".to_string())
    }
}

#[wasm_bindgen]
impl MapInfo {
    #[wasm_bindgen(getter)]
    pub fn name(&self) -> String {
        self.info.name.clone()
    }

    /// The `system "..."` code the map source declares.
    #[wasm_bindgen(getter, js_name = systemCode)]
    pub fn system_code(&self) -> String {
        self.info.system_code.clone()
    }

    #[wasm_bindgen(getter)]
    pub fn stages(&self) -> Vec<JsString> {
        js_strings(&self.info.stages)
    }

    /// ISC-WF-1 W1 named rulesets.
    #[wasm_bindgen(getter)]
    pub fn rulesets(&self) -> Vec<JsString> {
        js_strings(&self.info.rulesets)
    }

    /// The dependency documents this map needed, sorted.
    #[wasm_bindgen(getter)]
    pub fn dependencies(&self) -> Vec<JsString> {
        js_strings(&self.info.dependencies)
    }

    /// ISC-WF-1 W3 declared languages.
    #[wasm_bindgen(getter)]
    pub fn languages(&self) -> Vec<JsString> {
        js_strings(&self.info.languages)
    }

    /// Embedded test count.
    #[wasm_bindgen(getter)]
    pub fn tests(&self) -> usize {
        self.info.tests
    }

    /// The whole record as a JSON string (for hosts that would rather
    /// log or forward one value).
    #[wasm_bindgen(js_name = toJson)]
    pub fn to_json(&self) -> String {
        self.as_json()
    }
}

impl LoadReport {
    fn new(report: CoreReport) -> LoadReport {
        LoadReport { report }
    }
}

#[wasm_bindgen]
impl LoadReport {
    /// How many maps the bundle brought into the engine (dependencies
    /// included).
    #[wasm_bindgen(getter)]
    pub fn loaded(&self) -> usize {
        self.report.loaded.len()
    }

    /// How many maps did not build.
    #[wasm_bindgen(getter)]
    pub fn failed(&self) -> usize {
        self.report.failed.len()
    }

    /// True when every map built.
    #[wasm_bindgen(getter, js_name = ok)]
    pub fn is_ok(&self) -> bool {
        self.report.is_ok()
    }

    /// `"map name: error"` per failed map, sorted by name — the boot log
    /// line a worker owes its operator.
    #[wasm_bindgen(getter)]
    pub fn failures(&self) -> Vec<JsString> {
        self.report
            .failed
            .iter()
            .map(|(name, error)| JsString::from(format!("{name}: {error}").as_str()))
            .collect()
    }

    /// The names that built, sorted.
    #[wasm_bindgen(getter, js_name = loadedNames)]
    pub fn loaded_names(&self) -> Vec<JsString> {
        js_strings(
            &self.report.loaded.iter().map(|i| i.name.clone()).collect::<Vec<_>>(),
        )
    }
}

impl TestReport {
    fn new(report: CoreTests) -> TestReport {
        TestReport { report }
    }
}

#[wasm_bindgen]
impl TestReport {
    #[wasm_bindgen(getter)]
    pub fn passed(&self) -> usize {
        self.report.passed
    }

    #[wasm_bindgen(getter)]
    pub fn failed(&self) -> usize {
        self.report.failed
    }

    /// `passed > 0 && failed == 0` — a map with no tests is not a pass.
    #[wasm_bindgen(getter)]
    pub fn ok(&self) -> bool {
        self.report.failed == 0 && self.report.passed > 0
    }

    #[wasm_bindgen(getter)]
    pub fn failures(&self) -> Vec<JsString> {
        js_strings(&self.report.failures)
    }
}

// ----------------------------------------------------------------------
// The default engine
// ----------------------------------------------------------------------

thread_local! {
    static DEFAULT: RefCell<Core> = RefCell::new(Core::new());
}

/// `Engine::loadMap` on the process-wide default engine.
#[wasm_bindgen(js_name = loadMap)]
pub fn load_map(name: &str, source: &str) -> Result<MapInfo, JsValue> {
    with_default(|engine| engine.load_map(name, source))
        .map(MapInfo::new)
        .map_err(into_js)
}

/// `Engine::loadBundle` on the process-wide default engine.
#[wasm_bindgen(js_name = loadBundle)]
pub fn load_bundle(json: &str) -> Result<LoadReport, JsValue> {
    let bundle = Bundle::parse(json).map_err(into_js)?;
    Ok(LoadReport::new(with_default(|engine| engine.load_bundle(&bundle))))
}

/// `Engine::loadCompiledBundle` on the process-wide default engine.
#[wasm_bindgen(js_name = loadCompiledBundle)]
pub fn load_compiled_bundle(json: &str) -> Result<LoadReport, JsValue> {
    let report = with_default(|engine| engine.load_compiled_bundle_json(json)).map_err(into_js)?;
    Ok(LoadReport::new(report))
}

/// `Engine::transliterate` on the process-wide default engine.
#[wasm_bindgen(js_name = transliterate)]
pub fn transliterate(name: &str, text: &str) -> Result<String, JsValue> {
    with_default(|engine| engine.transliterate(name, text)).map_err(into_js)
}

/// `Engine::transliterateEach` on the process-wide default engine.
#[wasm_bindgen(js_name = transliterateEach)]
pub fn transliterate_each(
    name: &str,
    text: &str,
    stage: Option<String>,
    language: Option<String>,
) -> Result<Vec<JsString>, JsValue> {
    with_default(|engine| each_strings(engine, name, text, stage.as_deref(), language.as_deref()))
        .map(|out| js_strings(&out))
        .map_err(into_js)
}

/// `Engine::transliterateReverse` on the process-wide default engine.
#[wasm_bindgen(js_name = transliterateReverse)]
pub fn transliterate_reverse(
    name: &str,
    stage: &str,
    text: &str,
    language: Option<String>,
) -> Result<String, JsValue> {
    with_default(|engine| engine.reverse_stage(name, stage, text, language.as_deref()))
        .map_err(into_js)
}

/// `Engine::runMapTests` on the process-wide default engine.
#[wasm_bindgen(js_name = runMapTests)]
pub fn run_map_tests(name: &str) -> Result<TestReport, JsValue> {
    with_default(|engine| engine.run_tests(name)).map(TestReport::new).map_err(into_js)
}

/// Names of the maps currently loaded in the default engine, sorted.
#[wasm_bindgen(js_name = mapNames)]
pub fn map_names() -> Vec<JsString> {
    js_strings(&with_default(|engine| engine.map_names()))
}

/// The `dependency "x"` targets a map SOURCE declares, in declaration
/// order — the closure walker a lazy host uses to know what to fetch
/// before it can load a map. Pure: nothing is loaded.
#[wasm_bindgen(js_name = mapDependencies)]
pub fn map_dependencies(source: &str) -> Result<Vec<JsString>, JsValue> {
    let targets = crate::engine::dependencies(source).map_err(into_js)?;
    Ok(targets.into_iter().map(|(t, _)| JsString::from(t.as_str())).collect())
}

/// The crate version that produced this binary — the value to record
/// next to a parity sha.
#[wasm_bindgen(js_name = version)]
pub fn version() -> String {
    crate::VERSION.to_string()
}

/// Install the panic hook. `#[wasm_bindgen(start)]` makes the generated
/// glue call this on EVERY bootstrap path (`init`, `initSync`), so a
/// panic reaches the console as a message instead of a bare
/// `RuntimeError: unreachable`.
#[wasm_bindgen(start)]
pub fn start() {
    #[cfg(target_arch = "wasm32")]
    console_error_panic_hook::set_once();
}

/// Run `f` against the process-wide default engine. No re-entrancy: no
/// engine call hands control back to JS, so the borrow cannot be held
/// across a callback.
fn with_default<T>(f: impl FnOnce(&mut Core) -> T) -> T {
    DEFAULT.with(|cell| f(&mut cell.borrow_mut()))
}

/// `string[]` return: wasm-bindgen has no `Vec<String>` ABI, and
/// `JsString` converts from `&str` only.
fn js_strings(values: &[String]) -> Vec<JsString> {
    values.iter().map(|v| JsString::from(v.as_str())).collect()
}

/// The `transliterateEach` enumeration as plain strings (stage defaults
/// to `main`), before the JS boundary conversion.
fn each_strings(
    engine: &Core,
    name: &str,
    text: &str,
    stage: Option<&str>,
    language: Option<&str>,
) -> crate::Result<Vec<String>> {
    let mut out = Vec::new();
    engine.transliterate_each_stage(name, stage.unwrap_or("main"), text, language, &mut |s| {
        out.push(s.to_string())
    })?;
    Ok(out)
}

fn no_map(name: &str) -> String {
    format!("map {name:?} is not loaded (loadMap / loadBundle first)")
}

fn into_js(error: crate::Error) -> JsValue {
    JsValue::from_str(&error.to_string())
}

#[cfg(test)]
mod tests {
    //! The facade's host-target tests: the paths that carry no JS value
    //! (`transliterateReverse` succeeds into a `String`; the each
    //! enumeration helper is plain Rust). Values that DO cross as
    //! `JsValue`/`JsString` cannot be built on the host target — the
    //! wasm-bindgen runtime is wasm32-only — and are asserted on the
    //! built module (`tests/wasm_capi.rs`, `tools/wasm/`).

    use super::*;

    const REV: &str = r#"system "T:wasm-rev-Cyrl-Latn:1" {
stage main { sub "а" "a" }
stage alt { sub "б" "b" }
}"#;
    const EACH: &str = r#"system "T:wasm-each:1" {
stage main {
  sub "X" any(["a", "b"])
  sub "Y" any(["c", "d"])
}
}"#;

    #[test]
    fn transliterate_reverse_runs_the_reversed_document() {
        let mut engine = Engine::new();
        engine.load_map("wasm-rev-Cyrl-Latn-1", REV).unwrap();
        assert_eq!(engine.transliterate("wasm-rev-Cyrl-Latn-1", "а").unwrap(), "a");
        assert_eq!(
            engine.transliterate_reverse("wasm-rev-Cyrl-Latn-1", "main", "a", None).unwrap(),
            "а"
        );
        assert_eq!(
            engine.transliterate_reverse("wasm-rev-Cyrl-Latn-1", "alt", "b", None).unwrap(),
            "б"
        );
        // The reverse-name lookup: the forward map loaded under its own
        // name serves the swapped code reversed in forward mode ...
        assert_eq!(engine.transliterate("wasm-rev-Latn-Cyrl-1", "a").unwrap(), "а");
        // ... and reverse mode on the swapped code is the CLI's load +
        // reverse: reversed once by the lookup, once by reverse mode.
        assert_eq!(
            engine.transliterate_reverse("wasm-rev-Latn-Cyrl-1", "main", "а", None).unwrap(),
            "a"
        );
    }

    #[test]
    fn transliterate_reverse_module_entry_uses_the_default_engine() {
        load_map("wasm-default-rev-Cyrl-Latn-1", REV).unwrap();
        assert_eq!(
            transliterate_reverse("wasm-default-rev-Cyrl-Latn-1", "main", "a", None).unwrap(),
            "а"
        );
    }

    #[test]
    fn each_strings_enumerates_in_ruby_order_with_main_as_default_stage() {
        let mut engine = Core::new();
        engine.load_map("wasm-each", EACH).unwrap();
        assert_eq!(each_strings(&engine, "wasm-each", "XY", None, None).unwrap(), ["ac", "ad", "bc", "bd"]);
        assert_eq!(
            each_strings(&engine, "wasm-each", "XY", Some("main"), None).unwrap(),
            ["ac", "ad", "bc", "bd"]
        );
        let err = each_strings(&engine, "wasm-each", "XY", Some("nope"), None).unwrap_err();
        assert!(err.to_string().contains("nope"), "{err}");
    }
}
