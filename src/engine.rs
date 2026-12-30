//! The source-string runtime — map documents from strings, not paths.
//!
//! `crate::Runtime` resolves maps over a filesystem load path
//! (`Interscript.locate` parity), which is the right contract for the
//! CLI and wrong for every host that has no filesystem: the wasm32
//! facade (`src/wasm.rs`), a worker isolate, a browser page, a Ruby or
//! Python extension embedding the engine, a bundled artifact that ships
//! its maps inline. `Engine` is the same pipeline over SOURCES —
//! parse (`grammar::parse_isc`), dependency-close, build
//! (`builder::build`), execute (`interpreter::execute_stage_pub`) — and
//! nothing else: no fs, no env, no paths, no clocks, no global state.
//!
//! This is not a reimplementation of the runtime. The engine calls the
//! exact parse/build/execute entry points `Runtime` calls, so an output
//! produced here is an output `iscrs transliterate` produces;
//! `tests/engine.rs` pins that equivalence against the vendored corpus
//! maps and the golden captures, and the wasm parity harness
//! (`tools/wasm-parity/`) pins it again across Node, workerd and a
//! browser — the same binary, byte-identical to the native CLI.
//!
//! Dependency handling is the one place a source-only host needs
//! explicit help: a map's `dependency "x" [as alias]` targets must be
//! BUILT before the map itself (NodeAdapter ordering — imported aliases
//! are in scope while the map's items are materialized). So maps load
//! either with their dependencies already in the engine (`load_map`),
//! or as a self-contained closure (`load_bundle`), which builds the
//! whole set dependency-first.

use crate::compiled::CompiledBundle;
use crate::document::Document;
use crate::error::{Error, Result};
use crate::tree::TNode;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// Bundle discriminator (`Bundle::format`).
pub const BUNDLE_FORMAT: &str = "interscript-isc-bundle";
/// The bundle format version this runtime reads.
pub const BUNDLE_VERSION: u32 = 1;

/// A self-contained set of map sources — the artifact channel for hosts
/// with no filesystem. `iscrs bundle` writes one from a load path;
/// `Engine::load_bundle` reads one. Keyed by the name maps are
/// addressed by (the corpus convention: file stem == system code).
///
/// The bundle carries SOURCES, not parsed documents: `Document` holds
/// `Rc`/`RefCell` graph edges (dependency documents, the compiled-rule
/// cache) and has no (de)serialization, so a pre-parsed artifact would
/// need a serialization layer over the whole model AND over the
/// compiled instruction programs. `tools/wasm/README.md` records the
/// measured trade: what that layer would save per map at isolate start,
/// and what it would not (the linear-memory high-water mark).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bundle {
    /// Always `interscript-isc-bundle` — a wrong file fails closed
    /// instead of loading as an empty map set.
    pub format: String,
    /// `1`.
    pub version: u32,
    /// Map name -> ISC source.
    pub maps: BTreeMap<String, String>,
}

impl Default for Bundle {
    fn default() -> Self {
        Bundle { format: BUNDLE_FORMAT.to_string(), version: BUNDLE_VERSION, maps: BTreeMap::new() }
    }
}

impl Bundle {
    pub fn new() -> Bundle {
        Bundle::default()
    }

    /// Add a map source, keyed by name.
    pub fn insert(&mut self, name: &str, source: &str) {
        self.maps.insert(name.to_string(), source.to_string());
    }

    /// Parse a bundle document, validating the discriminator and
    /// version. Everything else is a `serde_json` error.
    pub fn parse(json: &str) -> Result<Bundle> {
        let bundle: Bundle = serde_json::from_str(json)
            .map_err(|e| Error::MapLogic(format!("invalid map bundle: {e}")))?;
        if bundle.format != BUNDLE_FORMAT {
            return Err(Error::MapLogic(format!(
                "invalid map bundle: expected format {BUNDLE_FORMAT:?}, got {:?}",
                bundle.format
            )));
        }
        if bundle.version != BUNDLE_VERSION {
            return Err(Error::MapLogic(format!(
                "invalid map bundle: version {} (this runtime reads version {BUNDLE_VERSION})",
                bundle.version
            )));
        }
        Ok(bundle)
    }

    /// Serialize the bundle (deterministic: `maps` is a `BTreeMap`, so
    /// the same inputs always produce the same bytes).
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self)
            .map_err(|e| Error::MapLogic(format!("cannot serialize map bundle: {e}")))
    }

    /// The dependency closure of `roots` over a name -> source table.
    ///
    /// Roots first, then everything they reach, each name once. A name
    /// missing from `sources` is an error naming it — a bundle that
    /// silently dropped a dependency would fail at transliteration time
    /// with a much less useful message.
    pub fn closure(roots: &[String], sources: &BTreeMap<String, String>) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut queue: Vec<String> = roots.to_vec();
        while let Some(name) = queue.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            let source = sources
                .get(&name)
                .ok_or_else(|| Error::MapNotFound(name.clone()))?;
            out.push(name);
            for (target, _) in dependencies(source)? {
                if !seen.contains(&target) {
                    queue.push(target);
                }
            }
        }
        Ok(out)
    }
}

/// The `dependency "x" [as alias]` targets a map source declares, in
/// declaration order, with aliases resolved away. Pure (no engine
/// state): the closure walker a lazy host uses to know what to fetch
/// before it can load a map.
pub fn dependencies(source: &str) -> Result<Vec<(String, Option<String>)>> {
    let tree = parse_source("", source)?;
    Ok(crate::builder::dependency_targets(&tree))
}

fn parse_source(name: &str, source: &str) -> Result<TNode> {
    crate::grammar::parse_isc(source).map_err(|(offset, expected)| Error::Parse {
        map: name.to_string(),
        offset,
        expected,
    })
}

/// What a loaded map looks like from the outside — the handle a caller
/// gets back from `Engine::load_map`. Everything here is a fact about
/// the built document, not a promise: `stages` is what
/// `transliterate_stage` accepts, `dependencies` is the set that had to
/// be loaded first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapInfo {
    /// The name the map is addressed by.
    pub name: String,
    /// The `system "..."` code the source declares.
    pub system_code: String,
    /// Executable stage names, sorted (document order is not retained —
    /// the model keeps stages in a name-keyed map).
    pub stages: Vec<String>,
    /// ISC-WF-1 W1 named rulesets (never executed directly).
    pub rulesets: Vec<String>,
    /// The dependency documents this map needed, sorted.
    pub dependencies: Vec<String>,
    /// ISC-WF-1 W3 declared languages.
    pub languages: Vec<String>,
    /// Embedded test count.
    pub tests: usize,
}

impl MapInfo {
    pub(crate) fn of(name: &str, doc: &Document) -> MapInfo {
        let mut dependencies: Vec<String> = doc.imports.iter().map(|d| d.name.clone()).collect();
        dependencies.extend(doc.dep_aliases.keys().cloned());
        dependencies.sort();
        dependencies.dedup();
        MapInfo {
            name: name.to_string(),
            system_code: doc.system_code.clone(),
            stages: doc.stages.keys().cloned().collect(),
            rulesets: doc.rulesets.keys().cloned().collect(),
            dependencies,
            languages: doc.languages.clone(),
            tests: doc.tests.data.len(),
        }
    }
}

/// A map's embedded test run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestReport {
    pub passed: usize,
    pub failed: usize,
    pub failures: Vec<String>,
}

/// What a [`Engine::load_bundle`] call produced: the maps that built and
/// the maps that did not, with the reason. `load_bundle` is deliberately
/// not a transaction — see the method docs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LoadReport {
    /// Maps now loaded, sorted by name (dependencies included).
    pub loaded: Vec<MapInfo>,
    /// `(map name, error message)`, sorted by name.
    pub failed: Vec<(String, String)>,
}

impl LoadReport {
    /// True when every map in the bundle built.
    pub fn is_ok(&self) -> bool {
        self.failed.is_empty()
    }

    fn push_failure(&mut self, name: String, error: &Error) {
        self.failed.push((name, error.to_string()));
    }
}

/// The source-string runtime: a name-keyed set of built documents over
/// which transliteration runs.
///
/// No fs, no env, no paths, no global state — an `Engine` is fully
/// determined by the sources loaded into it, which is what makes the
/// same inputs produce the same outputs on every host.
#[derive(Default)]
pub struct Engine {
    docs: BTreeMap<String, Rc<Document>>,
    /// Maps that failed to build in a bundle pass, with the reason — so
    /// an importer of a broken dependency reports the real cause instead
    /// of "not found".
    failures: BTreeMap<String, String>,
    /// Dependency-cycle guard (mirrors `Runtime::loading`).
    loading: Vec<String>,
    /// Reversed documents produced by the reverse-name fallback, keyed by
    /// the requested (reversed) name — `DSL.parse`'s `@cache` entry.
    reversed: std::cell::RefCell<BTreeMap<String, Rc<Document>>>,
}

/// Names only. The model does not implement `Debug` — a deriving Debug
/// here would walk the document graph and its compiled-rule cache.
impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("maps", &self.docs.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Engine {
    pub fn new() -> Engine {
        Engine::default()
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.docs.contains_key(name)
    }

    /// Loaded map names, sorted.
    pub fn map_names(&self) -> Vec<String> {
        self.docs.keys().cloned().collect()
    }

    /// A built document, for callers that need the model itself (the
    /// reverse pass, stage introspection).
    pub fn document(&self, name: &str) -> Option<Rc<Document>> {
        self.docs.get(name).cloned()
    }

    /// The `MapInfo` of an already-loaded map.
    pub fn info(&self, name: &str) -> Option<MapInfo> {
        self.docs.get(name).map(|doc| MapInfo::of(name, doc))
    }

    /// Load one map source under `name` (the address transliteration
    /// uses). Dependencies must already be loaded — the error names every
    /// one that is not, so the caller can load them (or switch to
    /// `load_bundle`, which orders the closure itself). Loading an
    /// existing name replaces it: last load wins, and the returned
    /// document is the new one.
    pub fn load_map(&mut self, name: &str, source: &str) -> Result<MapInfo> {
        let tree = parse_source(name, source)?;
        let targets = crate::builder::dependency_targets(&tree);
        let mut missing: Vec<String> = Vec::new();
        for (target, _) in &targets {
            if !self.docs.contains_key(target) {
                missing.push(target.clone());
            }
        }
        if !missing.is_empty() {
            missing.sort();
            missing.dedup();
            return Err(Error::MapLogic(format!(
                "map {name:?} needs dependencies that are not loaded: {} — load them first, or load_bundle() the whole closure",
                missing.join(", ")
            )));
        }
        let (imports, dep_docs) = self.resolved_imports(&targets);
        let doc = Rc::new(crate::builder::build(&tree, name, &imports, &dep_docs)?);
        self.docs.insert(name.to_string(), doc.clone());
        Ok(MapInfo::of(name, &doc))
    }

    /// Load every map in a bundle, dependency-first. Maps whose
    /// dependencies are already loaded share those documents (one build
    /// per name, exactly like `Runtime`'s cache).
    ///
    /// PER-MAP TOLERANT, AND IT REPORTS: a bundle is a set of maps a host
    /// fetched, not a transaction. One map that cannot build (a parse
    /// error, an unimplemented construct) must not take 464 usable maps
    /// down with it — and a map that depends on the broken one is failed
    /// with an error naming the dependency, not a bare "not found". A
    /// caller that needs all-or-nothing asserts [`LoadReport::is_ok`].
    pub fn load_bundle(&mut self, bundle: &Bundle) -> LoadReport {
        let mut report = LoadReport::default();
        // Pass 1: parse every source once. A parse failure fails that map
        // alone (and, transitively, its importers).
        let mut trees: BTreeMap<String, TNode> = BTreeMap::new();
        for (name, source) in &bundle.maps {
            match parse_source(name, source) {
                Ok(tree) => {
                    trees.insert(name.clone(), tree);
                }
                Err(e) => report.push_failure(name.clone(), &e),
            }
        }
        // Pass 2: build in dependency order, driven by each map's own
        // declared targets. `trees` is consumed as maps are built, so a
        // name that is neither built nor pending is a dependency the
        // bundle did not ship (or one that failed in this pass).
        let names: Vec<String> = trees.keys().cloned().collect();
        for name in names {
            match self.build_tree(&name, &mut trees) {
                Ok(info) => report.loaded.push(info),
                Err(e) => report.push_failure(name, &e),
            }
        }
        report.loaded.sort_by(|a, b| a.name.cmp(&b.name));
        report
    }

    /// `load_bundle` from the JSON document. Only a malformed bundle
    /// document is an `Err` — per-map problems are in the report.
    pub fn load_bundle_json(&mut self, json: &str) -> Result<LoadReport> {
        let bundle = Bundle::parse(json)?;
        Ok(self.load_bundle(&bundle))
    }

    /// Load every map of a PRECOMPILED bundle (`iscrs bundle --compiled`,
    /// interscript-rs#87), dependency-first and with no ISC parse: each
    /// map's built document is deserialized and linked to the bundle's
    /// other documents by name. Maps already loaded are shared (one
    /// document per name, like `load_bundle`); the report semantics are
    /// `load_bundle`'s — per-map tolerant, failures named.
    pub fn load_compiled_bundle(&mut self, bundle: &CompiledBundle) -> LoadReport {
        let existing = |name: &str| self.docs.get(name).cloned();
        let (built, loaded, failed) = crate::compiled::resolve(bundle, &existing);
        self.install_compiled(built, loaded, failed)
    }

    /// `load_compiled_bundle` from the JSON document. Only a malformed
    /// compiled bundle is an `Err` — per-map problems are in the report.
    /// The parsed bundle is consumed: its documents move into the model
    /// (no clone).
    pub fn load_compiled_bundle_json(&mut self, json: &str) -> Result<LoadReport> {
        let bundle = CompiledBundle::parse(json)?;
        let existing = |name: &str| self.docs.get(name).cloned();
        let (built, loaded, failed) = crate::compiled::resolve_owned(bundle, &existing);
        Ok(self.install_compiled(built, loaded, failed))
    }

    fn install_compiled(
        &mut self,
        built: BTreeMap<String, Rc<Document>>,
        loaded: Vec<MapInfo>,
        failed: Vec<(String, String)>,
    ) -> LoadReport {
        for (name, doc) in built {
            self.failures.remove(&name);
            self.docs.insert(name, doc);
        }
        for (name, err) in &failed {
            self.failures.insert(name.clone(), err.clone());
        }
        LoadReport { loaded, failed }
    }

    fn resolved_imports(
        &self,
        targets: &[(String, Option<String>)],
    ) -> (Vec<Rc<Document>>, BTreeMap<String, Rc<Document>>) {
        let mut imports = Vec::new();
        let mut dep_docs = BTreeMap::new();
        for (target, alias) in targets {
            let Some(dep) = self.docs.get(target).cloned() else { continue };
            match alias {
                Some(name) => {
                    dep_docs.insert(name.clone(), dep);
                }
                None => imports.push(dep),
            }
        }
        (imports, dep_docs)
    }

    /// Build `name` and everything it reaches that is still pending.
    fn build_tree(&mut self, name: &str, trees: &mut BTreeMap<String, TNode>) -> Result<MapInfo> {
        if let Some(doc) = self.docs.get(name) {
            return Ok(MapInfo::of(name, doc));
        }
        if self.loading.iter().any(|n| n == name) {
            let mut chain = self.loading.clone();
            chain.push(name.to_string());
            return Err(Error::DependencyCycle(chain));
        }
        let Some(tree) = trees.remove(name) else {
            // Neither built nor pending: either the bundle did not ship
            // it, or it failed earlier in this pass. Say which — the two
            // need different fixes from the caller.
            return Err(match self.failures.get(name) {
                Some(err) => {
                    Error::MapLogic(format!("dependency {name:?} failed to load: {err}"))
                }
                None => Error::MapNotFound(name.to_string()),
            });
        };
        self.loading.push(name.to_string());
        let built = self.build_with_deps(name, &tree, trees);
        self.loading.pop();
        match built {
            Ok(doc) => {
                self.failures.remove(name);
                self.docs.insert(name.to_string(), doc.clone());
                Ok(MapInfo::of(name, &doc))
            }
            Err(e) => {
                self.failures.insert(name.to_string(), e.to_string());
                Err(e)
            }
        }
    }

    /// Build one parsed map against its declared dependencies, recursing
    /// into the ones still pending. A dependency's failure is reported
    /// against the map that needs it — the importer could not exist
    /// without it, and "not found" would send the caller looking for a
    /// file that is in fact present but broken.
    fn build_with_deps(
        &mut self,
        name: &str,
        tree: &TNode,
        trees: &mut BTreeMap<String, TNode>,
    ) -> Result<Rc<Document>> {
        let targets = crate::builder::dependency_targets(tree);
        // Recurse into targets that are pending in this bundle; targets
        // already built are reused (shared document, shared rule cache).
        for (target, _) in &targets {
            if self.docs.contains_key(target) {
                continue;
            }
            self.build_tree(target, trees).map_err(|e| {
                Error::MapLogic(format!("map {name:?} needs dependency {target:?}: {e}"))
            })?;
        }
        let (imports, dep_docs) = self.resolved_imports(&targets);
        Ok(Rc::new(crate::builder::build(tree, name, &imports, &dep_docs)?))
    }

    /// `Interscript.transliterate(map, string)` — stage `main`, no
    /// language selection.
    pub fn transliterate(&self, name: &str, input: &str) -> Result<String> {
        self.transliterate_stage(name, "main", input, None)
    }

    /// ISC-WF-1 W3: transliterate with a language selection (§5.1).
    /// Selecting a language the map does not declare behaves like no
    /// selection (every `when` guard inert).
    pub fn transliterate_lang(&self, name: &str, input: &str, language: Option<&str>) -> Result<String> {
        self.transliterate_stage(name, "main", input, language)
    }

    /// The document for `name`: the loaded one, else — `DSL.parse`
    /// parity — the document held under its reversed name
    /// (`Document.reverse_name`), reversed. A name with neither is
    /// `MapNotFound` under the requested spelling.
    fn resolve(&self, name: &str) -> Result<Rc<Document>> {
        if let Some(doc) = self.docs.get(name) {
            return Ok(doc.clone());
        }
        if let Some(doc) = self.reversed.borrow().get(name) {
            return Ok(doc.clone());
        }
        let rev = crate::reverse::reverse_name(name);
        if rev == name {
            return Err(Error::MapNotFound(name.to_string()));
        }
        match self.docs.get(&rev) {
            Some(doc) => {
                let reversed = Rc::new(crate::reverse::reverse_document(doc)?);
                self.reversed
                    .borrow_mut()
                    .insert(name.to_string(), reversed.clone());
                Ok(reversed)
            }
            None => Err(Error::MapNotFound(name.to_string())),
        }
    }

    /// Run one named stage of a loaded map.
    pub fn transliterate_stage(
        &self,
        name: &str,
        stage: &str,
        input: &str,
        language: Option<&str>,
    ) -> Result<String> {
        let doc = self.resolve(name)?;
        crate::interpreter::execute_stage_pub(&doc, stage, input, language)
    }

    /// `iscrs reverse`: run one named stage of the document REVERSED
    /// (`Document#reverse` parity; dependency documents reverse with
    /// it). `name` resolves like [`Engine::transliterate_stage`] — the
    /// loaded document, else the loaded reversed-name sibling reversed —
    /// and that resolved document is reversed again and executed, the
    /// same `load` + `reverse_document` pair the CLI runs.
    pub fn reverse_stage(
        &self,
        name: &str,
        stage: &str,
        input: &str,
        language: Option<&str>,
    ) -> Result<String> {
        let doc = self.resolve(name)?;
        let reversed = crate::reverse::reverse_document(&doc)?;
        crate::interpreter::execute_stage_pub(&reversed, stage, input, language)
    }

    /// `Interscript.transliterate_each(map, string) { |out| ... }` —
    /// stage `main`, no language selection.
    pub fn transliterate_each(&self, name: &str, input: &str, f: &mut dyn FnMut(&str)) -> Result<()> {
        self.transliterate_each_stage(name, "main", input, None, f)
    }

    /// `transliterate_each` on a named stage with a language selection.
    pub fn transliterate_each_stage(
        &self,
        name: &str,
        stage: &str,
        input: &str,
        language: Option<&str>,
        f: &mut dyn FnMut(&str),
    ) -> Result<()> {
        let doc = self.resolve(name)?;
        crate::interpreter::execute_stage_each_pub(&doc, stage, input, language, f)
    }

    /// Run a loaded map's embedded tests (no language selection — the
    /// §5.1 default). Returns (passed, failed, failures).
    pub fn run_tests(&self, name: &str) -> Result<TestReport> {
        let doc = self.resolve(name)?;
        let mut report = TestReport { passed: 0, failed: 0, failures: Vec::new() };
        for (input, expected) in &doc.tests.data {
            match self.transliterate(name, input) {
                Ok(actual) if &actual == expected => report.passed += 1,
                Ok(actual) => {
                    report.failed += 1;
                    report
                        .failures
                        .push(format!("{input:?} -> {actual:?} (expected {expected:?})"));
                }
                Err(e) => {
                    report.failed += 1;
                    report.failures.push(format!("{input:?} -> ERROR {e}"));
                }
            }
        }
        Ok(report)
    }
}
