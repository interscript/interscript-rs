//! The Rababa diacritizer against the reference: the `rababa` gem
//! (0.1.1) running the real model through onnxruntime on this machine,
//! 2026-12-27, for the corpus map `var-ara-Arab-Arab-rababa`'s own
//! vectors and for a wider set of phrases (mixed Latin, digits,
//! punctuation, long inputs).
//!
//! The vectors need the provisioned model (the shared Ruby cache —
//! `RABABA_DATA` or `~/.local/share/rababa/model-200.onnx`); without it
//! the model-backed tests skip, so CI never downloads the 60 MB file.

use interscript_rs::imf::rababa::{diacritize, is_provisioned, CONFIG_200};
use interscript_rs::{Engine, Runtime};
use std::path::Path;

/// Ground truth: `Rababa::Diacritizer.new(model, config).diacritize_text`.
const RUBY_VECTORS: &[(&str, &str)] = &[
    ("قطر", "قِطْرَ"),
    ("abc", "abc"),
    ("‘Iz. Ibrāhīm as-Sa‘danī", "‘Iz. Ibrāhīm as-Sa‘danī"),
    ("what is this? هذا نص عربي", "what is this? هَذَا نَصٌّ عَرَبِيِّ"),
    ("عبد الله", "عَبْدِ الللَّهِ"),
];

fn have_model() -> bool {
    is_provisioned("200")
}

#[test]
fn diacritize_matches_the_ruby_gem_on_the_real_model() {
    if !have_model() {
        eprintln!("skip: rababa model-200.onnx is not provisioned");
        return;
    }
    for (input, expected) in RUBY_VECTORS {
        let got = diacritize("200", input).expect("diacritize");
        assert_eq!(&got, expected, "input {input:?}");
    }
}

#[test]
fn long_input_is_truncated_like_the_gem() {
    if !have_model() {
        eprintln!("skip: rababa model-200.onnx is not provisioned");
        return;
    }
    // The gem keeps max_len + 1 characters for the model sequence and
    // then reconciles the FULL original back: every original letter
    // survives (the truncated tail stays undiacritized).
    let long = "كتب".repeat(150);
    let out = diacritize("200", &long).expect("diacritize");
    let strip = |t: &str| -> String {
        t.chars()
            .filter(|c| {
                !matches!(
                    c,
                    '\u{064E}'
                        | '\u{064B}'
                        | '\u{064F}'
                        | '\u{064C}'
                        | '\u{0650}'
                        | '\u{064D}'
                        | '\u{0652}'
                        | '\u{0651}'
                )
            })
            .collect()
    };
    assert_eq!(strip(&out), strip(&long));
    assert!(
        out.chars().count() > long.chars().count(),
        "the head is diacritized"
    );
}

#[test]
fn the_corpus_map_runs_forward_now() {
    let maps = Path::new("../maps/maps");
    if !maps.is_dir() {
        eprintln!("skip: no sibling maps checkout");
        return;
    }
    if !have_model() {
        eprintln!("skip: rababa model-200.onnx is not provisioned");
        return;
    }
    let rt = Runtime::new(vec![maps.to_path_buf()]);
    let (passed, failed, failures) = rt.run_tests("var-ara-Arab-Arab-rababa").expect("run_tests");
    assert_eq!((passed, failed), (3, 0), "failures: {failures:?}");
}

#[test]
fn engine_runs_the_corpus_map_forward() {
    let maps = Path::new("../maps/maps");
    if !maps.is_dir() || !have_model() {
        eprintln!("skip: no maps checkout or model");
        return;
    }
    let load_path = vec![maps.to_path_buf(), Path::new("../maps/libs").to_path_buf()];
    let bundle = interscript_rs::locate::collect_bundle(&load_path, &[]).expect("bundle");
    let mut engine = Engine::new();
    engine.load_bundle(&bundle);
    assert_eq!(
        engine
            .transliterate("var-ara-Arab-Arab-rababa", "قطر")
            .unwrap(),
        "قِطْرَ"
    );
}

#[test]
fn config_errors_are_named() {
    assert!(CONFIG_200.max_len == 200 && CONFIG_200.batch_size == 32);
    let err = diacritize("999", "قطر").expect_err("unknown config");
    assert!(
        err.to_string().contains("no rababa config registered"),
        "{err}"
    );
    // a non-config key without model-id shape keeps the same named
    // error — no index lookup
    let err = diacritize("x", "قطر").expect_err("unknown config");
    assert!(
        err.to_string().contains("no rababa config registered"),
        "{err}"
    );
}

#[test]
fn cached_imf_model_id_diacritizes() {
    // Offline-gated: runs only when the operator points SECRYST_INDEX
    // at a local models.yaml index and the artifact is already in the
    // cache (skip otherwise — CI never downloads a model).
    let Ok(index_path) = std::env::var("SECRYST_INDEX") else {
        eprintln!("skip: SECRYST_INDEX is not set");
        return;
    };
    if !Path::new(&index_path).is_file() {
        eprintln!("skip: SECRYST_INDEX is not a local file");
        return;
    }
    let index = interscript_rs::imf::registry::load_index(Some(&index_path)).expect("local index");
    let canonical = index.canonical_id("ara-diac-1.0");
    let Some(entry) = index.models.get(&canonical) else {
        eprintln!("skip: index has no {canonical}");
        return;
    };
    let cached = interscript_rs::imf::registry::cache_dir()
        .join("models")
        .join(&canonical)
        .join(&entry.filename);
    if !cached.is_file() {
        eprintln!("skip: {} is not cached", cached.display());
        return;
    }
    let out = diacritize("ara-diac-1.0", "قطر").expect("diacritize via model id");
    // same base letters, harakat added
    let strip: String = out
        .chars()
        .filter(|c| !matches!(*c, '\u{064B}'..='\u{0652}'))
        .collect();
    assert_eq!(strip, "قطر");
    assert!(out.chars().count() > 2, "expected harakat in {out:?}");
}

#[test]
fn bare_rababa_directive_is_a_map_logic_error() {
    // The Ruby runtime raises MapLogicError for a directive without
    // config: before it touches any model.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/rababa_maps");
    let rt = Runtime::new(vec![dir]);
    let err = rt
        .transliterate("rababa-noconfig", "قطر")
        .expect_err("needs config:");
    assert!(
        matches!(err, interscript_rs::Error::MapLogic(ref m) if m.contains("rababa requires config:")),
        "{err}"
    );
}
