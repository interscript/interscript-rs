//! Map-level IMF config keys (#554): `rababa config: "<model-id>"` driven
//! through the ISC map path, off the verified models.yaml channel — a
//! local index and `file://` mirror over the tiny fixtures, so no
//! download and no network.
//!
//! `map_level_model_id_config_runs_through_the_map_path` owns the
//! process environment (`SECRYST_INDEX` / `SECRYST_CACHE`): the registry
//! index is cached once per process on first model-id use, and no other
//! test in this binary touches it. The unshaped-key test never resolves a
//! model id, so it needs no environment and never reads the index.

use interscript_rs::Runtime;
use std::path::{Path, PathBuf};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn index_entry(id: &str, filename: &str, path: &Path) -> String {
    let sha = interscript_rs::imf::loader::sha256_file(path).unwrap();
    let size = std::fs::metadata(path).unwrap().len();
    format!(
        "  {id}:\n    filename: {filename}\n    url: file://{}\n    sha256: {sha}\n    size: {size}\n",
        path.display()
    )
}

fn write_map(dir: &Path, name: &str, config: &str) {
    std::fs::write(
        dir.join(format!("{name}.isc")),
        format!("system \"t:{name}\" {{\nstage main {{\n  rababa config: \"{config}\"\n}}\n}}\n"),
    )
    .unwrap();
}

#[test]
fn map_level_model_id_config_runs_through_the_map_path() {
    // tiny-plane.zip: the K-pass plane runtime renders "كُتُبُ" for "كتب"
    // deterministically (the same fixture as tests/plane.rs).
    // tiny-imf-decode.zip: the IMF v1 greedy decode emits 'A' then EOS —
    // the `ara-vocalized-*` artifact family's runtime.
    let plane = fixture("tiny-plane.zip");
    let imf = fixture("tiny-imf-decode.zip");
    let tmp = std::env::temp_dir().join(format!("iscrs-rababa-map-imf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let maps = tmp.join("maps");
    let cache = tmp.join("cache");
    std::fs::create_dir_all(&maps).unwrap();
    let index_path = tmp.join("models-index.yaml");
    std::fs::write(
        &index_path,
        format!(
            "version: 1\nmodels:\n{}{}",
            index_entry("tiny-plane-1.0", "tiny-plane.zip", &plane),
            index_entry("tiny-imf-decode-1.0", "tiny-imf-decode.zip", &imf),
        ),
    )
    .unwrap();
    write_map(&maps, "rababa-imf-config", "tiny-plane-1.0");
    write_map(&maps, "rababa-imf-v1-config", "tiny-imf-decode-1.0");
    write_map(&maps, "rababa-imf-unknown", "ara-vocalized-nope");
    std::env::set_var("SECRYST_INDEX", &index_path);
    std::env::set_var("SECRYST_CACHE", &cache);

    let rt = Runtime::new(vec![maps.clone()]);
    assert_eq!(rt.transliterate("rababa-imf-config", "كتب").unwrap(), "كُتُبُ");
    // a second run reuses the verified artifact and cached session
    assert_eq!(rt.transliterate("rababa-imf-config", "كتب").unwrap(), "كُتُبُ");
    assert_eq!(
        rt.transliterate("rababa-imf-v1-config", "كتب").unwrap(),
        "A"
    );
    // an id the index does not know surfaces the registry's named error
    let err = rt.transliterate("rababa-imf-unknown", "كتب").unwrap_err();
    assert!(err.to_string().contains("unknown model id"), "{err}");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn map_level_unshaped_config_keeps_the_legacy_error() {
    let dir = std::env::temp_dir().join(format!("iscrs-rababa-map-legacy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    write_map(&dir, "rababa-legacy-unknown", "999");
    write_map(
        &dir,
        "rababa-bare-url",
        "https://example.invalid/model.onnx",
    );
    let rt = Runtime::new(vec![dir.clone()]);

    // unshaped key: the legacy named error, without touching the index
    let err = rt
        .transliterate("rababa-legacy-unknown", "كتب")
        .unwrap_err();
    assert!(
        err.to_string().contains("no rababa config registered"),
        "{err}"
    );
    // a bare URL is never accepted as a config key (the '/' and ':'
    // fail the model-id shape gate)
    let err = rt.transliterate("rababa-bare-url", "كتب").unwrap_err();
    assert!(
        err.to_string().contains("no rababa config registered"),
        "{err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
