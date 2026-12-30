//! The precompiled map artifact — the cold-start fast path
//! (`interscript-rs#87`).
//!
//! `iscrs bundle` ships map SOURCES: every host that loads one parses
//! the dependency closure through the ISC grammar before its first
//! transliteration. The parse is the whole cold-start cost (a 30 KiB
//! map is ~30 ms of parser CPU; the Hangul closure parses a 290 KiB
//! `sub` table for the better part of 300 ms). A `CompiledBundle` is the
//! same closure with that work already done: the built [`Document`]
//! model (stages, rules, aliases, tests, dependency references) in one
//! deterministic JSON document. Loading it deserializes the model —
//! no ISC parse, no builder pass, no grammar compile.
//!
//! What is NOT carried: the compiled-rule / parallel-plan caches
//! (`Document::compiled`). They are rebuilt lazily on first use, and
//! the parallel tree path compiles nothing at all.
//!
//! Dependency links are stored by NAME (`imports`, `dep_aliases`): the
//! document graph is a DAG whose nodes are the bundle's `maps` entries,
//! so shared libraries stay shared (`Rc`) when the bundle is resolved.
//!
//! Determinism and side effects: `CompiledBundle::compile` serializes
//! from `BTreeMap`s (and preserves stage/rule declaration order inside
//! them), so the same sources produce the same bytes. Nothing here
//! writes to disk — the CLI's `-o` is the only writer, and a host's
//! cache path is the host's own decision.

use crate::document::{Document, Stage, Tests};
use crate::engine::{Bundle, Engine, LoadReport, MapInfo};
use crate::error::{Error, Result};
use crate::item::Item;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::rc::Rc;

/// Compiled-bundle discriminator (`CompiledBundle::format`).
pub const COMPILED_FORMAT: &str = "interscript-isc-compiled-bundle";
/// The compiled-bundle format version this runtime reads.
pub const COMPILED_VERSION: u32 = 1;

/// One built [`Document`] with its dependency documents referenced by
/// name instead of held as `Rc` edges.
///
/// Field-for-field the live model minus `name` (the bundle key) and the
/// runtime-only compile cache. `reverse_run` is included so a reversed
/// document could be round-tripped, but compiled artifacts are produced
/// from forward-built documents only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledDocument {
    /// The `system "..."` code the source declares.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system_code: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, Item>,
    pub stages: BTreeMap<String, Stage>,
    /// ISC-WF-1 W1 named rulesets (fully use-expanded at load time).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rulesets: BTreeMap<String, Stage>,
    /// Library imports (unaliased dependencies), document names in
    /// declaration order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<String>,
    /// Aliased dependencies: alias -> dependency document name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dep_aliases: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Tests::is_empty")]
    pub tests: Tests,
    /// Raw metadata key/value text pairs (inert for transliteration).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metadata: Vec<(String, String)>,
    /// ISC-WF-1 W3 declared languages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
}

impl CompiledDocument {
    /// The serializable form of a built document. Dependency documents
    /// are reduced to their names; the caller ships them in the same
    /// bundle.
    pub fn from_document(doc: &Document) -> CompiledDocument {
        CompiledDocument {
            system_code: doc.system_code.clone(),
            aliases: doc.aliases.clone(),
            stages: doc.stages.clone(),
            rulesets: doc.rulesets.clone(),
            imports: doc.imports.iter().map(|d| d.name.clone()).collect(),
            dep_aliases: doc
                .dep_aliases
                .iter()
                .map(|(alias, d)| (alias.clone(), d.name.clone()))
                .collect(),
            tests: doc.tests.clone(),
            metadata: doc.metadata.clone(),
            languages: doc.languages.clone(),
        }
    }

    /// Rebuild the live document under `name` with its resolved
    /// dependency documents.
    fn into_document(
        self,
        name: &str,
        imports: Vec<Rc<Document>>,
        dep_aliases: BTreeMap<String, Rc<Document>>,
    ) -> Document {
        Document {
            name: name.to_string(),
            system_code: self.system_code,
            aliases: self.aliases,
            stages: self.stages,
            rulesets: self.rulesets,
            dep_aliases,
            imports,
            tests: self.tests,
            metadata: self.metadata,
            languages: self.languages,
            compiled: Default::default(),
        }
    }
}

/// A self-contained set of PRECOMPILED map documents — the cold-start
/// artifact channel. Keyed by the name maps are addressed by (the corpus
/// convention: file stem == system code).
///
/// Written by `iscrs bundle --compiled`; read by
/// [`Engine::load_compiled_bundle`], [`crate::Runtime::preload_compiled`],
/// the wasm facade's `loadCompiledBundle` and the C ABI's
/// `iscrs_load_compiled_bundle`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompiledBundle {
    /// Always `interscript-isc-compiled-bundle` — a wrong file fails
    /// closed instead of loading as an empty map set.
    pub format: String,
    /// `1`.
    pub version: u32,
    /// Map name -> compiled document.
    pub maps: BTreeMap<String, CompiledDocument>,
}

impl Default for CompiledBundle {
    fn default() -> Self {
        CompiledBundle {
            format: COMPILED_FORMAT.to_string(),
            version: COMPILED_VERSION,
            maps: BTreeMap::new(),
        }
    }
}

impl CompiledBundle {
    pub fn new() -> CompiledBundle {
        CompiledBundle::default()
    }

    /// Parse a compiled bundle document, validating the discriminator
    /// and version. Everything else is a `serde_json` error.
    pub fn parse(json: &str) -> Result<CompiledBundle> {
        let bundle: CompiledBundle = serde_json::from_str(json)
            .map_err(|e| Error::MapLogic(format!("invalid compiled bundle: {e}")))?;
        if bundle.format != COMPILED_FORMAT {
            return Err(Error::MapLogic(format!(
                "invalid compiled bundle: expected format {COMPILED_FORMAT:?}, got {:?}",
                bundle.format
            )));
        }
        if bundle.version != COMPILED_VERSION {
            return Err(Error::MapLogic(format!(
                "invalid compiled bundle: version {} (this runtime reads version {COMPILED_VERSION})",
                bundle.version
            )));
        }
        Ok(bundle)
    }

    /// Serialize the compiled bundle (deterministic: every map is
    /// name-keyed and every collection is ordered by construction).
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string(self)
            .map_err(|e| Error::MapLogic(format!("cannot serialize compiled bundle: {e}")))
    }

    /// Compile every map of a source [`Bundle`] into a
    /// [`CompiledBundle`], dependency-first (`Engine::load_bundle`
    /// semantics, per-map tolerant): the maps that built are compiled;
    /// the ones that did not are in the returned report's `failed` list
    /// and are absent from the artifact.
    ///
    /// Per-map tolerance mirrors the source bundle channel: a corpus
    /// map the runtime cannot build must not take the other 400 down.
    pub fn compile(bundle: &Bundle) -> (CompiledBundle, LoadReport) {
        let mut engine = Engine::new();
        let report = engine.load_bundle(bundle);
        let mut out = CompiledBundle::new();
        for info in &report.loaded {
            let Some(doc) = engine.document(&info.name) else { continue };
            out.maps
                .insert(info.name.clone(), CompiledDocument::from_document(&doc));
        }
        (out, report)
    }

    /// Total maps, for summaries.
    pub fn len(&self) -> usize {
        self.maps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.maps.is_empty()
    }
}

/// Resolve and materialize every map of a compiled bundle.
///
/// `existing` supplies documents already loaded in the target (an
/// `Engine`'s map set, a `Runtime`'s cache): a bundle map that is
/// already loaded (or a dependency that resolves there) is shared, not
/// rebuilt — the same reuse `Engine::load_bundle` gives source bundles.
///
/// Returns `(built, loaded, failed)`:
/// * `built`: the documents newly materialized (the caller inserts them);
/// * `loaded`: a [`MapInfo`] per bundle map that resolved to a document
///   (sorted by name, existing or new);
/// * `failed`: `(map name, error)` for bundle maps that did not resolve
///   (missing dependency, dependency failed, dependency cycle), sorted
///   by name.
pub(crate) fn resolve(
    bundle: &CompiledBundle,
    existing: &dyn Fn(&str) -> Option<Rc<Document>>,
) -> (BTreeMap<String, Rc<Document>>, Vec<MapInfo>, Vec<(String, String)>) {
    let names: Vec<String> = bundle.maps.keys().cloned().collect();
    let mut get = |name: &str| bundle.maps.get(name).cloned();
    resolve_with(&names, &mut get, existing)
}

/// [`resolve`] consuming the bundle: each document is MOVED into the
/// live model instead of cloned (the JSON entry points parse a bundle
/// they own — no reason to deep-copy an 11k-rule document twice).
pub(crate) fn resolve_owned(
    bundle: CompiledBundle,
    existing: &dyn Fn(&str) -> Option<Rc<Document>>,
) -> (BTreeMap<String, Rc<Document>>, Vec<MapInfo>, Vec<(String, String)>) {
    let mut pending = bundle.maps;
    let names: Vec<String> = pending.keys().cloned().collect();
    let mut get = |name: &str| pending.remove(name);
    resolve_with(&names, &mut get, existing)
}

fn resolve_with(
    names: &[String],
    get: &mut dyn FnMut(&str) -> Option<CompiledDocument>,
    existing: &dyn Fn(&str) -> Option<Rc<Document>>,
) -> (BTreeMap<String, Rc<Document>>, Vec<MapInfo>, Vec<(String, String)>) {
    let mut built: BTreeMap<String, Rc<Document>> = BTreeMap::new();
    let mut failures: BTreeMap<String, String> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut loaded: Vec<MapInfo> = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for name in names {
        match resolve_one(name, get, existing, &mut built, &mut failures, &mut stack) {
            Ok(doc) => loaded.push(MapInfo::of(name, &doc)),
            Err(e) => failed.push((name.clone(), e.to_string())),
        }
    }
    (built, loaded, failed)
}

fn resolve_one(
    name: &str,
    get: &mut dyn FnMut(&str) -> Option<CompiledDocument>,
    existing: &dyn Fn(&str) -> Option<Rc<Document>>,
    built: &mut BTreeMap<String, Rc<Document>>,
    failures: &mut BTreeMap<String, String>,
    stack: &mut Vec<String>,
) -> Result<Rc<Document>> {
    if let Some(doc) = built.get(name) {
        return Ok(doc.clone());
    }
    if let Some(doc) = existing(name) {
        return Ok(doc);
    }
    if let Some(err) = failures.get(name) {
        return Err(Error::MapLogic(format!("dependency {name:?} failed to load: {err}")));
    }
    // Before consuming the entry: a name already on the stack is a
    // cycle (in the owned walk it has already been removed from the
    // pending table, so this check must precede the lookup).
    if stack.iter().any(|n| n == name) {
        let mut chain = stack.clone();
        chain.push(name.to_string());
        return Err(Error::DependencyCycle(chain));
    }
    let Some(cd) = get(name) else {
        return Err(Error::MapNotFound(name.to_string()));
    };
    stack.push(name.to_string());
    let built_doc = (|| -> Result<Document> {
        let mut imports: Vec<Rc<Document>> = Vec::with_capacity(cd.imports.len());
        for dep in &cd.imports {
            let doc = resolve_one(dep, get, existing, built, failures, stack).map_err(|e| {
                Error::MapLogic(format!("map {name:?} needs dependency {dep:?}: {e}"))
            })?;
            imports.push(doc);
        }
        let mut dep_aliases: BTreeMap<String, Rc<Document>> = BTreeMap::new();
        for (alias, dep) in &cd.dep_aliases {
            let doc = resolve_one(dep, get, existing, built, failures, stack).map_err(|e| {
                Error::MapLogic(format!("map {name:?} needs dependency {dep:?}: {e}"))
            })?;
            dep_aliases.insert(alias.clone(), doc);
        }
        Ok(cd.into_document(name, imports, dep_aliases))
    })();
    stack.pop();
    match built_doc {
        Ok(doc) => {
            let rc = Rc::new(doc);
            built.insert(name.to_string(), rc.clone());
            Ok(rc)
        }
        Err(e) => {
            failures.insert(name.to_string(), e.to_string());
            Err(e)
        }
    }
}
