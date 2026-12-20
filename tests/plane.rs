//! Plane-kind runtime tests — the `kind: plane` model family.
//!
//! Fixture: `tests/fixtures/tiny-plane.zip`, the same tiny Gather-map
//! graph the Python and TypeScript plane suites use (copied from
//! interscript-ts `test/fixtures/tiny-plane.zip`): class_logits[i, c]
//! = 1 iff c == (plane_ids[i] + 1) % 4, so predictions cycle
//! deterministically — MASK(4) -> 1 -> 2 — enough to pin the K-pass
//! loop, the render and the byte table (id = byte + 3).

use interscript_rs::imf::loader::{artifact_kind, ArtifactKind};
use interscript_rs::imf::plane::{read_plane, PlaneModel};
use std::io::{Read, Write};
use std::path::PathBuf;

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("tiny-plane.zip")
}

fn read_members(path: &PathBuf) -> Vec<(String, Vec<u8>)> {
    let file = std::fs::File::open(path).unwrap();
    let mut zf = zip::ZipArchive::new(file).unwrap();
    let mut out = Vec::new();
    for i in 0..zf.len() {
        let mut f = zf.by_index(i).unwrap();
        let name = f.name().unwrap().into_owned();
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).unwrap();
        out.push((name, bytes));
    }
    out
}

fn write_zip(path: &PathBuf, members: &[(String, Vec<u8>)]) {
    let file = std::fs::File::create(path).unwrap();
    let mut zf = zip::ZipWriter::new(file);
    let opts: zip::write::SimpleFileOptions = Default::default();
    for (name, bytes) in members {
        zf.start_file(name.as_str(), opts).unwrap();
        zf.write_all(bytes).unwrap();
    }
    zf.finish().unwrap();
}

fn temp_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("iscrs-plane-test");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn reads_the_plane_zip() {
    let art = read_plane(&fixture()).unwrap();
    assert_eq!(art.id, "tiny-plane-1.0");
    assert_eq!(art.k_passes, 2);
    assert_eq!(art.classes.len(), 4);
    assert_eq!(art.classes[0], "");
    assert_eq!(art.classes[2], "ُ");
    assert_eq!(art.graph_member, "plane.onnx");
    assert_eq!(artifact_kind(&fixture()).unwrap(), ArtifactKind::Plane);
}

#[test]
fn k_pass_loop_and_render() {
    let mut m = PlaneModel::from_zip(&fixture()).unwrap();
    assert_eq!(m.k_passes(), 2);
    // k=2: MASK(4) -> fatha(1) -> damma(2) at every position.
    assert_eq!(m.translate("كتب", false).unwrap(), "كُتُبُ");
    assert_eq!(m.translate("abc", false).unwrap(), "aُbُcُ");
}

#[test]
fn preserve_round_trips_user_diacritics() {
    let mut m = PlaneModel::from_zip(&fixture()).unwrap();
    // user classes are pinned and never overwritten.
    assert_eq!(m.translate("كُتُبُ", true).unwrap(), "كُتُبُ");
    assert_eq!(m.translate("aَb", true).unwrap(), "aَb");
    // no user marks: the plain prediction renders as usual.
    assert_eq!(m.translate("كتب", true).unwrap(), "كتب");
}

#[test]
fn preserve_keeps_leading_marks_and_never_leaks_the_anchor() {
    let mut m = PlaneModel::from_zip(&fixture()).unwrap();
    // the leading mark binds to the NUL anchor; the anchor is dropped
    // at render.
    let out = m.translate("ُab", true).unwrap();
    assert!(out.starts_with('\u{064f}'), "{out:?}");
    assert!(!out.contains('\x00'), "{out:?}");
}

#[test]
fn rejects_a_tampered_graph() {
    let mut members = read_members(&fixture());
    for (name, bytes) in members.iter_mut() {
        if name == "plane.onnx" {
            bytes.push(0);
        }
    }
    let path = temp_path("tampered.zip");
    write_zip(&path, &members);
    let err = read_plane(&path).unwrap_err().to_string();
    assert!(err.contains("sha256 mismatch"), "{err}");
}

#[test]
fn rejects_missing_classes() {
    let members: Vec<(String, Vec<u8>)> = read_members(&fixture())
        .into_iter()
        .filter(|(n, _)| n != "classes.json")
        .collect();
    let path = temp_path("no-classes.zip");
    write_zip(&path, &members);
    let err = read_plane(&path).unwrap_err().to_string();
    assert!(err.contains("classes.json missing"), "{err}");
}

#[test]
fn loads_the_shipgate_layout() {
    // WO92's released zips list member hashes under `sha256` and name
    // the graph after its precision (plane-int8dynamic.onnx).
    let mut members = read_members(&fixture());
    for (name, bytes) in members.iter_mut() {
        if name == "metadata.yaml" {
            let meta = String::from_utf8(bytes.clone()).unwrap();
            let meta = meta.replace("members:", "sha256:");
            let meta = meta.replace("plane.onnx", "plane-int8dynamic.onnx");
            *bytes = meta.into_bytes();
        } else if name == "plane.onnx" {
            *name = "plane-int8dynamic.onnx".to_string();
        }
    }
    let path = temp_path("shipgate.zip");
    write_zip(&path, &members);
    let art = read_plane(&path).unwrap();
    assert_eq!(art.graph_member, "plane-int8dynamic.onnx");
    let mut m = PlaneModel::from_artifact(&art).unwrap();
    assert_eq!(m.translate("كتب", false).unwrap(), "كُتُبُ");
}

#[test]
fn rejects_uncovered_onnx_member() {
    // Drop the graph's sha from the table: the member is no longer
    // manifest-covered and must not load.
    let mut members = read_members(&fixture());
    for (name, bytes) in members.iter_mut() {
        if name == "metadata.yaml" {
            let meta = String::from_utf8(bytes.clone()).unwrap();
            let stripped: String = meta
                .lines()
                .filter(|l| !l.trim_start().starts_with("plane.onnx"))
                .collect::<Vec<_>>()
                .join("\n");
            *bytes = stripped.into_bytes();
        }
    }
    let path = temp_path("uncovered.zip");
    write_zip(&path, &members);
    let err = read_plane(&path).unwrap_err().to_string();
    assert!(
        err.contains("no manifest-covered .onnx member"),
        "{err}"
    );
}

#[test]
fn artifact_kind_reads_imf_v1_zips_as_imf() {
    let path = temp_path("imf-kind.zip");
    let mut zf = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let opts: zip::write::SimpleFileOptions = Default::default();
    zf.start_file("metadata.yaml", opts).unwrap();
    zf.write_all(b"format: imf-v1\nid: x\ntask: t\ntokenizer: bytes\n")
        .unwrap();
    zf.finish().unwrap();
    assert_eq!(artifact_kind(&path).unwrap(), ArtifactKind::ImfV1);
}
