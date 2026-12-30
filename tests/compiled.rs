//! The precompiled map artifact (`interscript-rs#87`): the cold-start
//! fast path. Hermetic tests over the vendored corpus; the golden and
//! reverse-golden replay legs additionally cover the ten competitor
//! benchmark maps when the sibling maps checkout is present, and skip
//! otherwise (the same convention as `tests/engine.rs`).

use interscript_rs::compiled::CompiledBundle;
use interscript_rs::engine::{Bundle, Engine};
use interscript_rs::reverse;
use interscript_rs::Runtime;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const CORPUS: &str = "tests/corpus";
const GOLDEN: &str = "tests/golden/isc-wf0.jsonl";
const GOLDEN_REVERSE: &str = "tests/golden/isc-reverse.jsonl";

/// The ten competitor-benchmark maps (`interscript.github.io`
/// `scripts/benchmarks/competitors/groups.mjs`).
const BENCH_MAPS: &[&str] = &[
    "iso-rus-Cyrl-Latn-9-2026",
    "din-grc-Grek-Latn-31634-2011-t1",
    "iso-san-Deva-Latn-15919-2026",
    "alalc-ara-Arab-Latn-1997",
    "iso-heb-Hebr-Latn-259-2-1994",
    "iso-tha-Thai-Latn-11940-1998",
    "odni-zho-Hani-Latn-2015",
    "var-kor-Hang-Latn-mr-1939",
    "iso-kat-Geor-Latn-9984-2026",
    "alalc-hye-Armn-Latn-2022",
];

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

fn vendored_compiled() -> CompiledBundle {
    let (compiled, report) = CompiledBundle::compile(&vendored_bundle());
    assert!(report.is_ok(), "vendored bundle compiles whole: {:?}", report.failed);
    compiled
}

fn vendored_engine_from_compiled(json: &str) -> Engine {
    let mut engine = Engine::new();
    let report = engine.load_compiled_bundle_json(json).expect("compiled bundle parses");
    assert!(report.is_ok(), "compiled bundle loads whole: {:?}", report.failed);
    engine
}

fn vendored_engine_from_sources() -> Engine {
    let mut engine = Engine::new();
    let report = engine.load_bundle(&vendored_bundle());
    assert!(report.is_ok(), "vendored bundle loads whole: {:?}", report.failed);
    engine
}

/// Every vendored map's built document survives compile -> JSON ->
/// deserialize unchanged: the JSON round-trip is byte-stable, the
/// compiled artifact carries the same map set, and compiling the same
/// sources twice produces the same bytes.
#[test]
fn compiled_bundle_round_trips_and_is_deterministic() {
    let bundle = vendored_bundle();
    let (compiled, report) = CompiledBundle::compile(&bundle);
    assert!(report.is_ok(), "{:?}", report.failed);
    assert_eq!(compiled.maps.len(), bundle.maps.len());
    assert_eq!(
        compiled.maps.keys().collect::<Vec<_>>(),
        bundle.maps.keys().collect::<Vec<_>>()
    );

    let json = compiled.to_json().expect("serializes");
    let back = CompiledBundle::parse(&json).expect("parses");
    assert_eq!(compiled, back);
    assert_eq!(json, back.to_json().unwrap(), "serialization is stable");

    let (again, _) = CompiledBundle::compile(&bundle);
    assert_eq!(json, again.to_json().unwrap(), "compilation is deterministic");

    // A map's compiled model is the live document's model, field for
    // field (dependency references are the only difference: names).
    let engine = vendored_engine_from_sources();
    for name in bundle.maps.keys() {
        let doc = engine.document(name).expect("source-loaded document");
        let cd = &compiled.maps[name];
        assert_eq!(cd.system_code, doc.system_code, "{name}");
        assert_eq!(cd.aliases, doc.aliases, "{name}");
        assert_eq!(cd.stages, doc.stages, "{name}");
        assert_eq!(cd.rulesets, doc.rulesets, "{name}");
        assert_eq!(
            cd.imports,
            doc.imports.iter().map(|d| d.name.clone()).collect::<Vec<_>>(),
            "{name}"
        );
        assert_eq!(
            cd.dep_aliases,
            doc.dep_aliases
                .iter()
                .map(|(k, d)| (k.clone(), d.name.clone()))
                .collect(),
            "{name}"
        );
        assert_eq!(cd.tests, doc.tests, "{name}");
        assert_eq!(cd.metadata, doc.metadata, "{name}");
        assert_eq!(cd.languages, doc.languages, "{name}");
    }
}

/// The discriminator and version are checked, so a stray JSON document
/// fails closed instead of loading as an empty map set.
#[test]
fn compiled_bundle_rejects_wrong_format_version_and_junk() {
    for (json, needle) in [
        (r#"{"format":"nope","version":1,"maps":{}}"#, "expected format"),
        (
            r#"{"format":"interscript-isc-compiled-bundle","version":2,"maps":{}}"#,
            "version 2",
        ),
        (r#"{"maps":{}}"#, "invalid compiled bundle"),
        ("not json", "invalid compiled bundle"),
    ] {
        let err = CompiledBundle::parse(json).unwrap_err().to_string();
        assert!(err.contains(needle), "{json}: {err}");
    }
    assert!(CompiledBundle::parse(
        r#"{"format":"interscript-isc-compiled-bundle","version":1,"maps":{}}"#
    )
    .unwrap()
    .is_empty());
}

/// The compiled artifact is a front door to the SAME engine: every
/// vendored map's `MapInfo`, embedded-test verdicts and outputs match a
/// source-loaded engine byte for byte.
#[test]
fn compiled_load_matches_source_load_on_the_vendored_corpus() {
    let compiled = vendored_compiled();
    let json = compiled.to_json().unwrap();
    let from_compiled = vendored_engine_from_compiled(&json);
    let from_source = vendored_engine_from_sources();

    assert_eq!(from_compiled.len(), from_source.len());
    assert_eq!(from_compiled.map_names(), from_source.map_names());

    let norm = |r: interscript_rs::Result<String>| r.map_err(|e| e.to_string());
    let mut checked = 0usize;
    for name in from_source.map_names() {
        assert_eq!(from_compiled.info(&name), from_source.info(&name), "{name} info");
        let doc = from_source.document(&name).expect("document");
        for (input, expected) in &doc.tests.data {
            let got = from_compiled.transliterate(&name, input);
            assert_eq!(norm(got.clone()), norm(from_source.transliterate(&name, input)), "{name}: {input:?}");
            assert_eq!(got.as_deref().ok(), Some(expected.as_str()), "{name}: {input:?} vs embedded test");
            checked += 1;
        }
        let rc = from_compiled.run_tests(&name).expect("compiled run_tests");
        let rs = from_source.run_tests(&name).expect("source run_tests");
        assert_eq!(rc, rs, "{name} run_tests");
    }
    assert!(checked > 20, "expected a real vendored test corpus, got {checked} rows");

    // Dependency documents stay shared (`Rc`) across the compiled load,
    // exactly as `Engine::load_bundle` shares them.
    let lib = from_compiled.document("tlib-chars").expect("library");
    let importer = from_compiled.document("rs-libdep").expect("importer");
    assert!(Rc::ptr_eq(&lib, &importer.imports[0]));
}

/// A compiled bundle with a dependency missing, or a dependency cycle
/// written into it, fails per map with the dependency named — never a
/// panic, never a silent half-load.
#[test]
fn compiled_bundle_reports_missing_dependency_and_cycles() {
    // `rs-libdep` compiled alone needs `tlib-chars`, which this bundle
    // does not ship.
    let mut sources = Bundle::new();
    sources.insert("rs-libdep", &std::fs::read_to_string(format!("{CORPUS}/rs-libdep.isc")).unwrap());
    let (partial, report) = CompiledBundle::compile(&sources);
    assert!(partial.maps.is_empty(), "an unbuildable dependency closure compiles nothing");
    assert_eq!(report.failed.len(), 1);
    assert!(report.failed[0].1.contains("tlib-chars"), "{:?}", report.failed);

    let mut lone = CompiledBundle::new();
    let (one, _) = CompiledBundle::compile(&{
        let mut b = Bundle::new();
        b.insert("tlib-chars", &std::fs::read_to_string(format!("{CORPUS}/tlib-chars.isc")).unwrap());
        b
    });
    lone.maps.insert("rs-libdep".into(), one.maps["tlib-chars"].clone());
    lone.maps.get_mut("rs-libdep").unwrap().imports = vec!["tlib-chars".into()];
    let mut engine = Engine::new();
    let report = engine.load_compiled_bundle(&lone);
    assert!(report.loaded.is_empty());
    assert_eq!(report.failed.len(), 1);
    let (name, err) = &report.failed[0];
    assert_eq!(name, "rs-libdep");
    assert!(err.contains("tlib-chars") && err.contains("needs dependency"), "{err}");

    // Two documents referencing each other: a cycle is a reported
    // failure for both, not a stack overflow.
    let mut pair = CompiledBundle::new();
    let mut a = one.maps["tlib-chars"].clone();
    let mut b = one.maps["tlib-chars"].clone();
    a.imports = vec!["b".into()];
    b.imports = vec!["a".into()];
    pair.maps.insert("a".into(), a);
    pair.maps.insert("b".into(), b);
    let mut engine = Engine::new();
    let report = engine.load_compiled_bundle(&pair);
    assert_eq!(report.loaded.len(), 0);
    assert_eq!(report.failed.len(), 2);
    assert!(
        report.failed.iter().all(|(_, e)| e.contains("dependency cycle")),
        "expected cycle errors, got: {:?}",
        report.failed
    );
}

/// A `Runtime` preloaded with compiled documents resolves maps with NO
/// load path at all: no locate, no source read, no ISC parse. The
/// reverse-name fallback reverses a preloaded document too.
#[test]
fn runtime_preload_compiled_needs_no_load_path() {
    let compiled = vendored_compiled();
    let json = compiled.to_json().unwrap();

    let rt = Runtime::new(Vec::new());
    let report = rt.preload_compiled_json(&json).expect("parses");
    assert!(report.is_ok(), "{:?}", report.failed);
    assert_eq!(report.loaded.len(), compiled.maps.len());

    let source_rt = Runtime::new(vec![PathBuf::from(CORPUS)]);
    let mut checked = 0usize;
    for name in compiled.maps.keys() {
        let doc = rt.load(name).expect("preloaded document");
        let source_doc = source_rt.load(name).expect("source document");
        assert_eq!(doc.stages, source_doc.stages, "{name}");
        for (input, expected) in &source_doc.tests.data {
            assert_eq!(&rt.transliterate(name, input).unwrap(), expected, "{name}: {input:?}");
            checked += 1;
        }
        // Reverse mode on the preloaded document matches the source.
        let rev_name = reverse::reverse_name(name);
        if rev_name != *name {
            let a = rt.transliterate(&rev_name, "x");
            let b = source_rt.transliterate(&rev_name, "x");
            assert_eq!(
                a.map_err(|e| e.to_string()),
                b.map_err(|e| e.to_string()),
                "{name} reversed"
            );
        }
    }
    assert!(checked > 20, "expected a real vendored test corpus, got {checked} rows");

    // A name the bundle does not carry is still MapNotFound (no source
    // was ever read).
    assert!(rt.load("not-a-map").is_err());

    // The reverse-name fallback reverses a preloaded document under its
    // swapped spelling without touching the load path.
    let rev_src = r#"system "T:pre-rev-Cyrl-Latn:1" { stage main { sub "а" "a" } }"#;
    let mut rev_bundle = Bundle::new();
    rev_bundle.insert("pre-rev-Cyrl-Latn-1", rev_src);
    let (rev_compiled, report) = CompiledBundle::compile(&rev_bundle);
    assert!(report.is_ok(), "{:?}", report.failed);
    let rev_rt = Runtime::new(Vec::new());
    assert!(rev_rt.preload_compiled(&rev_compiled).is_ok());
    assert_eq!(rev_rt.transliterate("pre-rev-Cyrl-Latn-1", "а").unwrap(), "a");
    assert_eq!(rev_rt.transliterate("pre-rev-Latn-Cyrl-1", "a").unwrap(), "а");
}

/// A source map can depend on a preloaded compiled library: the cache
/// hit supplies the dependency document, no source parse for it.
#[test]
fn runtime_preload_compiled_feeds_source_maps() {
    let lib_source = std::fs::read_to_string(format!("{CORPUS}/tlib-chars.isc")).unwrap();
    let mut sources = Bundle::new();
    sources.insert("tlib-chars", &lib_source);
    let (compiled, report) = CompiledBundle::compile(&sources);
    assert!(report.is_ok(), "{:?}", report.failed);

    let rt = Runtime::new(vec![PathBuf::from(CORPUS)]);
    let report = rt.preload_compiled(&compiled);
    assert!(report.is_ok(), "{:?}", report.failed);
    let preloaded_lib = rt.load("tlib-chars").unwrap();
    // `rs-libdep` is loaded from source; its import resolves through the
    // preloaded cache entry.
    assert_eq!(rt.transliterate("rs-libdep", "aA 7").unwrap(), "aU #");
    let dep = rt.load("rs-libdep").unwrap();
    assert!(Rc::ptr_eq(&preloaded_lib, &dep.imports[0]));
}

/// `iscrs bundle --compiled`'s packer path: the closure of roots over a
/// load path, compiled — exactly the roots plus their dependencies.
#[test]
fn compiled_closure_of_roots_is_roots_plus_dependencies() {
    let load_path = vec![PathBuf::from(CORPUS)];
    let bundle = interscript_rs::locate::collect_bundle(&load_path, &["rs-stage-run".to_string()])
        .expect("closure");
    assert_eq!(
        bundle.maps.keys().collect::<Vec<_>>(),
        vec!["rs-stage-run", "rs-stage-run-dep"]
    );
    let (compiled, report) = CompiledBundle::compile(&bundle);
    assert!(report.is_ok(), "{:?}", report.failed);
    assert_eq!(
        compiled.maps.keys().collect::<Vec<_>>(),
        vec!["rs-stage-run", "rs-stage-run-dep"]
    );
    let mut engine = Engine::new();
    let report = engine.load_compiled_bundle(&compiled);
    assert!(report.is_ok(), "{:?}", report.failed);
    assert_eq!(engine.transliterate("rs-stage-run", "xaya").unwrap(), "Xbyb");
}

/// The parity gate for the artifact on the competitor benchmark's own
/// maps: a compiled bundle of the ten benchmark closures replays every
/// golden row (forward AND reversed) byte-identically, and matches the
/// source-built engine on every row. Skipped without the sibling maps
/// checkout.
#[test]
fn compiled_bundle_replays_the_benchmark_golden_rows() {
    let Ok(forward) = std::fs::read_to_string(GOLDEN) else {
        eprintln!("skip: no golden capture at {GOLDEN}");
        return;
    };
    let Ok(backward) = std::fs::read_to_string(GOLDEN_REVERSE) else {
        eprintln!("skip: no reverse golden capture at {GOLDEN_REVERSE}");
        return;
    };
    let maps_dir = Path::new("../maps/maps");
    if !maps_dir.is_dir() {
        eprintln!("skip: no sibling maps checkout");
        return;
    }
    let load_path = vec![PathBuf::from("../maps/maps"), PathBuf::from("../maps/libs")];
    let roots: Vec<String> = BENCH_MAPS.iter().map(|s| s.to_string()).collect();
    let bundle = interscript_rs::locate::collect_bundle(&load_path, &roots).expect("bench closure");
    let (compiled, report) = CompiledBundle::compile(&bundle);
    assert!(report.is_ok(), "bench closures compile: {:?}", report.failed);
    let json = compiled.to_json().unwrap();

    let compiled_engine = vendored_engine_from_compiled(&json);
    let mut source_engine = Engine::new();
    assert!(source_engine.load_bundle(&bundle).is_ok());

    let bench: std::collections::BTreeSet<&str> = BENCH_MAPS.iter().copied().collect();
    let mut checked = 0usize;
    let mut deltas: Vec<String> = Vec::new();
    for line in forward.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).expect("golden row json");
        let map = v["map"].as_str().expect("map").to_string();
        if !bench.contains(map.as_str()) {
            continue;
        }
        let src = v["src"].as_str().expect("src");
        let want = v["out"].as_str().expect("out");
        let got = compiled_engine
            .transliterate(&map, src)
            .unwrap_or_else(|e| format!("\u{0}error:{e}"));
        if got != want {
            deltas.push(format!("{map}: {src:?} -> {got:?} (golden {want:?})"));
        }
        let source_got = source_engine
            .transliterate(&map, src)
            .unwrap_or_else(|e| format!("\u{0}error:{e}"));
        if got != source_got {
            deltas.push(format!("{map}: {src:?} compiled {got:?} != source {source_got:?}"));
        }
        checked += 1;
    }
    assert!(deltas.is_empty(), "{} forward deltas: {:?}", deltas.len(), deltas.iter().take(5).collect::<Vec<_>>());
    assert!(checked >= 1000, "expected the benchmark golden rows, got {checked}");

    // Reversed documents built from the compiled model replay the
    // reverse golden capture byte-identically too.
    let mut reversed_docs: std::collections::BTreeMap<String, Rc<interscript_rs::Document>> =
        Default::default();
    for map in BENCH_MAPS {
        let doc = compiled_engine.document(map).expect("compiled document");
        reversed_docs.insert(
            map.to_string(),
            Rc::new(reverse::reverse_document(&doc).expect("reverse compiled document")),
        );
    }
    let mut checked_rev = 0usize;
    let mut rev_deltas: Vec<String> = Vec::new();
    for line in backward.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).expect("reverse golden row json");
        let map = v["map"].as_str().expect("map").to_string();
        if !bench.contains(map.as_str()) {
            continue;
        }
        let src = v["src"].as_str().expect("src");
        let want = v["out"].as_str().expect("out");
        let got = interscript_rs::interpreter::execute_stage_pub(&reversed_docs[&map], "main", src, None)
            .unwrap_or_else(|_| "null".to_string());
        if got != want {
            rev_deltas.push(format!("{map}: {src:?} -> {got:?} (golden {want:?})"));
        }
        checked_rev += 1;
    }
    assert!(
        rev_deltas.is_empty(),
        "{} reverse deltas: {:?}",
        rev_deltas.len(),
        rev_deltas.iter().take(5).collect::<Vec<_>>()
    );
    assert!(checked_rev >= 1000, "expected the benchmark reverse golden rows, got {checked_rev}");
    eprintln!("compiled benchmark replay: {checked} forward + {checked_rev} reverse rows byte-identical");
}
