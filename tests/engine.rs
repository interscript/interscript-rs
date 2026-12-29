//! The source-string runtime (`interscript_rs::Engine`) — the wasm32
//! facade's core, exercised NATIVELY.
//!
//! `Engine` is not a second implementation of the runtime: it calls the
//! same `grammar::parse_isc` / `builder::build` /
//! `interpreter::execute_stage_pub` the filesystem `Runtime` calls. These
//! tests hold that line. Everything hermetic runs off the vendored
//! `tests/corpus/` maps; the golden replay (last test) additionally
//! covers the whole corpus when the sibling maps checkout is present, and
//! skips otherwise — the same convention as `tests/golden_capture.rs`.

use interscript_rs::engine::{dependencies, Bundle, Engine};
use interscript_rs::{locate, Runtime};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const CORPUS: &str = "tests/corpus";
const GOLDEN: &str = "tests/golden/isc-wf0.jsonl";

fn vendored(name: &str) -> String {
    let path = format!("{CORPUS}/{name}.isc");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path))
}

/// The whole vendored corpus as one bundle — every dependency present,
/// so `load_bundle` has to order the builds itself.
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

fn vendored_runtime() -> Runtime {
    Runtime::new(vec![PathBuf::from(CORPUS)])
}

/// Every map name in the vendored corpus, sorted.
fn vendored_maps() -> Vec<String> {
    vendored_bundle().maps.keys().cloned().collect()
}

// ----------------------------------------------------------------------
// Same pipeline, same bytes
// ----------------------------------------------------------------------

/// For every vendored map with embedded tests, the engine and the
/// filesystem runtime must agree on every test input — including the
/// maps that import libraries and run dependency stages.
#[test]
fn engine_outputs_match_the_filesystem_runtime() {
    let mut engine = Engine::new();
    assert!(engine.load_bundle(&vendored_bundle()).is_ok(), "vendored bundle loads whole");

    let rt = vendored_runtime();
    let mut checked = 0usize;
    for name in vendored_maps() {
        let info = engine.info(&name).expect("loaded");
        for (input, _) in {
            let doc = engine.document(&name).expect("document");
            doc.tests.data.clone()
        } {
            // `Error` carries no PartialEq; compare through the message.
            let norm = |r: interscript_rs::Result<String>| r.map_err(|e| e.to_string());
            assert_eq!(
                norm(engine.transliterate(&name, &input)),
                norm(rt.transliterate(&name, &input)),
                "{name}: {input:?}"
            );
            checked += 1;
        }
        assert_eq!(info.tests, {
            let doc = engine.document(&name).unwrap();
            doc.tests.data.len()
        });
    }
    assert!(checked > 20, "expected a real test corpus, got {checked} rows");
}

/// The embedded-test verdicts also agree: `Engine::run_tests` is the
/// function `runMapTests` exposes to JS, so it must not drift from
/// `Runtime::run_tests` in what it counts as a pass.
#[test]
fn embedded_test_reports_match_the_filesystem_runtime() {
    let mut engine = Engine::new();
    assert!(engine.load_bundle(&vendored_bundle()).is_ok(), "vendored bundle loads whole");
    let rt = vendored_runtime();

    for name in vendored_maps() {
        let engine_report = engine.run_tests(&name).expect("report");
        let (passed, failed, _) = rt.run_tests(&name).expect("runtime report");
        assert_eq!(
            (engine_report.passed, engine_report.failed),
            (passed, failed),
            "{name}"
        );
    }
}

/// Language selection (ISC-WF-1 W3) and stage selection thread through
/// the engine exactly as they do through the runtime.
#[test]
fn language_and_stage_selection_match_the_filesystem_runtime() {
    let mut engine = Engine::new();
    assert!(engine.load_bundle(&vendored_bundle()).is_ok(), "vendored bundle loads whole");
    let rt = vendored_runtime();

    for (map, input, language) in [
        ("rs-wf-languages", "қҫ", Some("kur")),
        ("rs-wf-languages", "қҫ", Some("chv")),
        ("rs-wf-languages", "қҫ", None),
        // An undeclared selection is inert (§5.1).
        ("rs-wf-languages", "қҫ", Some("xxx")),
    ] {
        assert_eq!(
            engine.transliterate_lang(map, input, language).unwrap(),
            rt.transliterate_lang(map, input, language).unwrap(),
            "{map} {input:?} {language:?}"
        );
    }
    // A dependency stage reached by name, and one that does not exist —
    // the engine must fail exactly as the runtime does.
    for (map, stage, input) in [
        ("rs-stage-run", "main", "ay a"),
        ("rs-stage-run-dep", "second", "a"),
        ("rs-stage-run", "nope", "a"),
    ] {
        let norm = |r: interscript_rs::Result<String>| r.map_err(|e| e.to_string());
        assert_eq!(
            norm(engine.transliterate_stage(map, stage, input, None)),
            norm(rt.transliterate_stage(map, stage, input, None)),
            "{map} stage {stage}"
        );
    }
}

// ----------------------------------------------------------------------
// Reverse mode and the reverse-name lookup
// ----------------------------------------------------------------------

/// Reverse-mode execution (`Engine::reverse_stage`, the wasm/C facade's
/// `transliterateReverse` / `iscrs_transliterate_reverse`) is the CLI's
/// `load` + `reverse_document` pair over the loaded sources: the
/// document and its dependency documents reverse, and the output matches
/// the filesystem runtime.
#[test]
fn reverse_stage_matches_the_filesystem_runtime() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/reverse_maps");
    let mut engine = Engine::new();
    for name in ["rev-dep-lib", "rev-dep", "rev-parallel"] {
        let src = std::fs::read_to_string(dir.join(format!("{name}.isc"))).unwrap();
        engine.load_map(name, &src).unwrap();
    }
    let rt = Runtime::new(vec![dir]);
    for (map, input) in [("rev-dep", "men"), ("rev-dep", "pem"), ("rev-parallel", "phth")] {
        let want = {
            let doc = rt.load(map).unwrap();
            let reversed = interscript_rs::reverse::reverse_document(&doc).unwrap();
            interscript_rs::interpreter::execute_stage_pub(&reversed, "main", input, None).unwrap()
        };
        assert_eq!(
            engine.reverse_stage(map, "main", input, None).unwrap(),
            want,
            "{map} {input}"
        );
    }
    // The Ruby ground truth (tests/reverse.rs): the reversed dependency
    // runs reversed with its parent.
    assert_eq!(engine.reverse_stage("rev-dep", "main", "pem", None).unwrap(), "mem");
    assert_eq!(engine.reverse_stage("rev-parallel", "main", "fats", None).unwrap(), "phaths");
    // An unknown stage is the engine's normal stage error.
    assert!(engine.reverse_stage("rev-dep", "nope", "pem", None).is_err());
    // Unknown under both spellings: MapNotFound under the requested name.
    assert_eq!(
        engine.reverse_stage("nope-x", "main", "a", None).unwrap_err().to_string(),
        interscript_rs::Error::MapNotFound("nope-x".into()).to_string()
    );
    // Reverse mode resolves through the reverse-name lookup first, then
    // reverses: the reversed spelling of a loaded forward map is that
    // forward map again (load returns it reversed, reverse flips it back).
    let rev = interscript_rs::reverse::reverse_name("rev-parallel");
    assert_eq!(rev, "rev-parallel-reverse");
    assert_eq!(
        engine.reverse_stage(&rev, "main", "fats", None).unwrap(),
        rt.transliterate("rev-parallel", "fats").unwrap()
    );
}

/// The reverse-name lookup (`DSL.parse` parity) is the same on the each
/// enumeration as on `transliterate`: the loaded forward document runs
/// reversed under its swapped name.
#[test]
fn reverse_name_lookup_serves_transliterate_each() {
    use interscript_rs::reverse::reverse_name;
    let src = r#"system "T:each-rev-Cyrl-Latn:1" {
stage main { sub "X" any(["a", "b"]) }
}"#;
    let mut engine = Engine::new();
    engine.load_map("rev-each-Cyrl-Latn-1", src).unwrap();
    let rev = reverse_name("rev-each-Cyrl-Latn-1");
    assert_eq!(rev, "rev-each-Latn-Cyrl-1");
    // Reversed: any(["a","b"]) -> "X"; the to-side any() is gone from the
    // reversed document, so the enumeration is the single result.
    assert_eq!(engine.transliterate(&rev, "a").unwrap(), "X");
    let mut out = Vec::new();
    engine.transliterate_each(&rev, "a", &mut |s| out.push(s.to_string())).unwrap();
    assert_eq!(out, ["X"]);
    // Forward enumeration for the same document over its to-side any().
    let mut fwd = Vec::new();
    engine.transliterate_each("rev-each-Cyrl-Latn-1", "X", &mut |s| fwd.push(s.to_string())).unwrap();
    assert_eq!(fwd, ["a", "b"]);
}

// ----------------------------------------------------------------------
// Dependencies
// ----------------------------------------------------------------------

/// A map whose dependency is absent fails to load, and the error names
/// the missing map — that message is the whole UX of a lazy host.
#[test]
fn missing_dependency_is_named_in_the_error() {
    let mut engine = Engine::new();
    let err = engine.load_map("rs-libdep", &vendored("rs-libdep")).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("tlib-chars") && message.contains("not loaded"),
        "error should name the missing dependency: {message}"
    );
    assert!(!engine.contains("rs-libdep"), "nothing is loaded on failure");
}

/// Loading the dependency first makes the same load succeed, and the
/// built document reports the dependency it used.
#[test]
fn dependency_first_then_the_map_loads() {
    let mut engine = Engine::new();
    engine.load_map("tlib-chars", &vendored("tlib-chars")).expect("library loads");
    let info = engine.load_map("rs-libdep", &vendored("rs-libdep")).expect("map loads");
    assert_eq!(info.dependencies, vec!["tlib-chars".to_string()]);
    assert_eq!(engine.transliterate("rs-libdep", "aA 7").unwrap(), "aU #");
}

/// `load_bundle` builds the closure dependency-first: the caller does
/// not need to know the order, and shared libraries are built once.
#[test]
fn bundle_builds_dependency_first_and_shares_libraries() {
    let mut bundle = Bundle::new();
    // Deliberately out of order: the importer first, its library last.
    bundle.insert("rs-libdep", &vendored("rs-libdep"));
    bundle.insert("tlib-chars", &vendored("tlib-chars"));
    let mut engine = Engine::new();
    let report = engine.load_bundle(&bundle);
    assert!(report.is_ok(), "{:?}", report.failed);
    assert_eq!(report.loaded.len(), 2);
    assert_eq!(engine.transliterate("rs-libdep", "aA 7").unwrap(), "aU #");

    // The library document is one object, shared with the importer.
    let lib = engine.document("tlib-chars").expect("library");
    assert!(engine.document("rs-libdep").is_some());
    assert!(std::rc::Rc::ptr_eq(
        &lib,
        &engine.document("rs-libdep").unwrap().imports[0]
    ));
}

/// A dependency cycle in a bundle is a reported load failure, not a stack
/// overflow (maps#294's run-cycle guard is the runtime twin of this).
#[test]
fn dependency_cycle_is_a_load_error() {
    let a = r#"system "T:cyc-a:1" { dependency "cyc-b" stage main { parallel { sub "a" "b" } } }"#;
    let b = r#"system "T:cyc-b:1" { dependency "cyc-a" stage main { parallel { sub "c" "d" } } }"#;
    let mut bundle = Bundle::new();
    bundle.insert("cyc-a", a);
    bundle.insert("cyc-b", b);
    let report = Engine::new().load_bundle(&bundle);
    assert_eq!(report.loaded.len(), 0, "a cycle builds nothing");
    assert_eq!(report.failed.len(), 2);
    assert!(
        report.failed.iter().all(|(_, e)| e.contains("dependency cycle")),
        "expected cycle errors, got: {:?}",
        report.failed
    );
}

/// A bundle that ships a map without its dependency names the gap.
#[test]
fn bundle_with_a_missing_dependency_names_it() {
    let mut bundle = Bundle::new();
    bundle.insert("rs-libdep", &vendored("rs-libdep"));
    let report = Engine::new().load_bundle(&bundle);
    assert!(report.loaded.is_empty());
    assert_eq!(report.failed.len(), 1);
    let (name, error) = &report.failed[0];
    assert_eq!(name, "rs-libdep");
    assert!(
        error.contains("tlib-chars") && error.contains("needs dependency"),
        "the error should name the missing dependency: {error}"
    );
}

/// `dependencies` reads a source's declared targets without loading
/// anything — the closure walker a lazy host uses before fetching.
#[test]
fn dependencies_reads_declared_targets_in_order() {
    let targets = dependencies(&vendored("rs-stage-run")).expect("parses");
    assert_eq!(targets, vec![("rs-stage-run-dep".to_string(), Some("dep".to_string()))]);
    assert_eq!(Engine::new().len(), 0, "nothing was loaded");
}

// ----------------------------------------------------------------------
// The bundle artifact
// ----------------------------------------------------------------------

/// A bundle round-trips through its own JSON, byte-for-byte: the
/// artifact channel must not reshape what it carries.
#[test]
fn bundle_round_trips_through_json() {
    let bundle = vendored_bundle();
    let json = bundle.to_json().expect("serializes");
    let back = Bundle::parse(&json).expect("parses");
    assert_eq!(bundle, back);
    // Deterministic: the same inputs serialize to the same bytes.
    assert_eq!(json, back.to_json().unwrap());
}

/// The discriminator and version are checked, so a stray JSON document
/// fails closed instead of loading as an empty map set.
#[test]
fn bundle_rejects_wrong_format_version_and_junk() {
    for (json, needle) in [
        (r#"{"format":"nope","version":1,"maps":{}}"#, "expected format"),
        (r#"{"format":"interscript-isc-bundle","version":2,"maps":{}}"#, "version 2"),
        (r#"{"maps":{}}"#, "invalid map bundle"),
        ("not json", "invalid map bundle"),
    ] {
        let err = Bundle::parse(json).unwrap_err().to_string();
        assert!(err.contains(needle), "{json}: {err}");
    }
    assert!(Bundle::parse(r#"{"format":"interscript-isc-bundle","version":1,"maps":{}}"#)
        .unwrap()
        .maps
        .is_empty());
}

/// `Bundle::closure` walks transitively, each name once, roots first.
#[test]
fn bundle_closure_walks_transitively() {
    let mut sources: BTreeMap<String, String> = BTreeMap::new();
    sources.insert("rs-stage-run".to_string(), vendored("rs-stage-run"));
    sources.insert("rs-stage-run-dep".to_string(), vendored("rs-stage-run-dep"));
    let closure = Bundle::closure(&["rs-stage-run".to_string()], &sources).expect("closure");
    assert_eq!(closure, vec!["rs-stage-run".to_string(), "rs-stage-run-dep".to_string()]);

    // A root whose dependency is missing names it.
    let mut partial: BTreeMap<String, String> = BTreeMap::new();
    partial.insert("rs-libdep".to_string(), vendored("rs-libdep"));
    let err = Bundle::closure(&["rs-libdep".to_string()], &partial).unwrap_err();
    assert!(matches!(err, interscript_rs::Error::MapNotFound(n) if n == "tlib-chars"));
}

/// The load-path packer (`iscrs bundle`) reproduces the vendored corpus
/// verbatim: same names, same bytes as the files on disk.
#[test]
fn collect_bundle_copies_sources_verbatim() {
    let load_path = vec![PathBuf::from(CORPUS)];
    let all = locate::collect_bundle(&load_path, &[]).expect("packs the load path");
    assert_eq!(all.maps.len(), vendored_bundle().maps.len());
    for (name, source) in &vendored_bundle().maps {
        assert_eq!(all.maps.get(name).map(String::as_str), Some(source.as_str()), "{name}");
    }

    // A subset is the named maps plus their closure, nothing else.
    let subset = locate::collect_bundle(&load_path, &["rs-stage-run".to_string()]).unwrap();
    assert_eq!(
        subset.maps.keys().collect::<Vec<_>>(),
        vec!["rs-stage-run", "rs-stage-run-dep"]
    );
}

/// A parse failure names the map and costs only that map: the rest of the
/// bundle still loads, and the report says what happened.
#[test]
fn a_broken_source_fails_only_that_map() {
    let mut bundle = Bundle::new();
    bundle.insert("good", &vendored("rs-parallel"));
    bundle.insert("broken", "system \"T:broken:1\" {");
    let mut engine = Engine::new();
    let report = engine.load_bundle(&bundle);
    // Per-map tolerant: the good map loads, the broken one is reported.
    assert_eq!(report.loaded.len(), 1);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, "broken");
    assert!(
        report.failed[0].1.contains("parse failed in broken"),
        "expected a parse error naming the map, got: {:?}",
        report.failed[0]
    );
    assert_eq!(engine.len(), 1);
}

// ----------------------------------------------------------------------
// The frozen golden rows, through the engine
// ----------------------------------------------------------------------

/// Every row of the frozen golden capture (`tests/golden/isc-wf0.jsonl`),
/// replayed through the source-string engine from a bundle, must
/// reproduce the recorded bytes. That is the additivity gate for this
/// channel: the engine is a new front door to the SAME runtime, so it
/// inherits the same baseline the four runtimes share.
///
/// Skipped when the golden file or the sibling maps checkout is absent.
#[test]
fn engine_replays_the_frozen_golden_rows() {
    let Ok(golden) = std::fs::read_to_string(GOLDEN) else {
        eprintln!("skip: no golden capture at {GOLDEN}");
        return;
    };
    let maps_dir = Path::new("../maps/maps");
    if !maps_dir.is_dir() {
        eprintln!("skip: no sibling maps checkout");
        return;
    }

    let load_path = vec![PathBuf::from("../maps/maps"), PathBuf::from("../maps/libs")];
    let bundle = locate::collect_bundle(&load_path, &[]).expect("corpus bundle");
    let mut engine = Engine::new();
    let report = engine.load_bundle(&bundle);
    // A corpus map that cannot build would be reported here and must
    // not take the rest down.
    for (name, error) in &report.failed {
        eprintln!("engine: corpus map did not build: {name}: {error}");
    }
    assert!(
        report.loaded.len() > 400,
        "expected the corpus to load, got {} maps ({:?})",
        report.loaded.len(),
        report.failed
    );

    let mut checked = 0usize;
    let mut deltas: Vec<String> = Vec::new();
    for line in golden.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line).expect("golden row is json");
        let map = v["map"].as_str().expect("map field");
        let src = v["src"].as_str().expect("src field");
        let want = v["out"].as_str().expect("out field");

        // Same convention as tests/golden_capture.rs: an execution error
        // is a value, compared against the frozen bytes.
        let got = engine
            .transliterate(map, src)
            .unwrap_or_else(|e| format!("\u{0}error:{e}"));
        if got == want {
            checked += 1;
        } else {
            deltas.push(format!("{map}: {src:?} -> {got:?} (golden {want:?})"));
        }
    }
    assert!(deltas.is_empty(), "{} deltas of {} rows: {deltas:?}", deltas.len(), checked);
    assert!(checked > 10_000, "expected the full golden capture, got {checked} rows");
    eprintln!("golden rows replayed through the engine: {checked}");
}
