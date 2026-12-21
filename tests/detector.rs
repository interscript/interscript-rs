//! `Interscript.detect` / TS `detectInMaps` parity: the detector ranks
//! maps by Levenshtein distance between the map's output and the
//! destination, skipping maps that fail to load or run.

use interscript_rs::detector::{glob_matches, levenshtein, Detection};
use interscript_rs::{Bundle, Engine, Runtime};
use std::fs;
use std::path::PathBuf;

const ALPHA: &str = "system \"TST:detect-alpha:Latn:Latn:2026\" {\nstage main {\n  parallel {\n    sub \"a\" \"b\"\n  }\n}\n\ntests {\n  \"a\" -> \"b\"\n}\n}\n";

const BETA: &str = "system \"TST:detect-beta:Latn:Latn:2026\" {\nstage main {\n  parallel {\n    sub \"a\" \"x\"\n  }\n}\n\ntests {\n  \"a\" -> \"x\"\n}\n}\n";

const BROKEN: &str = "this is not an isc map\n";

fn fixture_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("iscrs-detect-{tag}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("tst-detect-alpha.isc"), ALPHA).unwrap();
    fs::write(dir.join("tst-detect-beta.isc"), BETA).unwrap();
    fs::write(dir.join("tst-detect-broken.isc"), BROKEN).unwrap();
    dir
}

#[test]
fn runtime_detect_ranks_maps_by_distance_and_skips_broken_ones() {
    let rt = Runtime::new(vec![fixture_dir("rank")]);
    let ranked = rt.detect("a", "b", None);
    // The broken map is skipped, not fatal.
    assert_eq!(ranked.len(), 2, "{ranked:?}");
    assert_eq!(
        ranked[0],
        Detection { map: "tst-detect-alpha".into(), distance: 0 }
    );
    assert_eq!(
        ranked[1],
        Detection { map: "tst-detect-beta".into(), distance: 1 }
    );
}

#[test]
fn detect_pattern_filters_candidates() {
    let rt = Runtime::new(vec![fixture_dir("pattern")]);
    let only_beta = rt.detect("a", "b", Some("tst-detect-beta*"));
    assert_eq!(only_beta.len(), 1, "{only_beta:?}");
    assert_eq!(only_beta[0].map, "tst-detect-beta");
    assert_eq!(only_beta[0].distance, 1);
}

#[test]
fn engine_detect_ranks_the_loaded_maps() {
    let mut bundle = Bundle::new();
    bundle.insert("tst-detect-alpha", ALPHA);
    bundle.insert("tst-detect-beta", BETA);
    let mut engine = Engine::new();
    let report = engine.load_bundle(&bundle);
    assert!(report.is_ok(), "{report:?}");
    let ranked = engine.detect("a", "b", None);
    assert_eq!(ranked.len(), 2, "{ranked:?}");
    assert_eq!(ranked[0].map, "tst-detect-alpha");
    assert_eq!(ranked[0].distance, 0);
    assert_eq!(ranked[1].map, "tst-detect-beta");
    assert_eq!(ranked[1].distance, 1);

    let filtered = engine.detect("a", "b", Some("tst-detect-beta"));
    assert_eq!(filtered.len(), 1, "{filtered:?}");
    assert_eq!(filtered[0].map, "tst-detect-beta");
}

#[test]
fn levenshtein_and_glob_helpers() {
    assert_eq!(levenshtein("kitten", "sitting"), 3);
    assert_eq!(levenshtein("", "abc"), 3);
    assert_eq!(levenshtein("abc", "abc"), 0);
    assert!(glob_matches("*", "odni-rus-Cyrl-Latn-2015"));
    assert!(glob_matches("odni-*", "odni-rus-Cyrl-Latn-2015"));
    assert!(!glob_matches("alalc-*", "odni-rus-Cyrl-Latn-2015"));
    assert!(glob_matches("exact", "exact"));
    assert!(!glob_matches("exact", "exactly"));
}
