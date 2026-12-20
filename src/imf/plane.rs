//! The plane model kind (`kind: plane` in models.yaml) — the
//! per-character class artifacts.
//!
//! One ONNX graph maps (input_ids, plane_ids) -> per-position class
//! logits; decode is a host-side K-pass loop (pass k>1 conditions on
//! pass k-1's argmax); per-character class = majority vote of the
//! char's byte-token predictions; the class renders right after its
//! base character. Byte table: id = byte + 3 (canonical ByT5); MASK
//! id = len(classes).
//!
//! Contract parity: interscript-py `interscript/ml/plane.py`,
//! interscript-ruby `lib/interscript/ml/plane.rb`, interscript-ts
//! `src/ml/models/plane/plane-model.ts`.
//!
//! Zip: `metadata.yaml` (kind: plane, k_passes, member sha256s under
//! `members` — or `sha256` on the int8-dynamic shipgate layout) + one
//! manifest-covered graph member (plane.onnx / plane-int8dynamic.onnx)
//! + classes.json. Every manifest-covered member is sha256-verified
//! before the session is created.

use crate::error::{Error, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::Path;

fn model_err(what: impl Into<String>) -> Error {
    Error::Model(what.into())
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn default_k_passes() -> usize {
    2
}

#[derive(serde::Deserialize)]
struct PlaneMetaYaml {
    #[serde(default)]
    id: String,
    #[serde(default)]
    precision: String,
    #[serde(default = "default_k_passes")]
    k_passes: usize,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    members: BTreeMap<String, String>,
    #[serde(default)]
    sha256: BTreeMap<String, String>,
}

/// A verified plane artifact: the manifest fields, the class list, and
/// the graph member's bytes.
#[derive(Debug)]
pub struct PlaneArtifact {
    pub id: String,
    pub precision: String,
    pub k_passes: usize,
    pub classes: Vec<String>,
    pub graph_member: String,
    pub graph: Vec<u8>,
}

fn read_member(
    zf: &mut zip::ZipArchive<std::fs::File>,
    name: &str,
) -> Result<Vec<u8>> {
    let mut member = zf
        .by_name(name)
        .map_err(|e| model_err(format!("member {name:?} unreadable: {e}")))?;
    let mut bytes = Vec::with_capacity(member.size() as usize);
    member
        .read_to_end(&mut bytes)
        .map_err(|e| model_err(format!("member {name:?} read failed: {e}")))?;
    Ok(bytes)
}

fn check_member_sha(name: &str, bytes: &[u8], recorded: &str) -> Result<()> {
    let got = sha256_hex(bytes);
    if got != recorded.trim().to_lowercase() {
        return Err(model_err(format!(
            "plane zip: {name} sha256 mismatch ({got})"
        )));
    }
    Ok(())
}

/// Load and verify a plane zip (the `PlaneModel.from_zip` contract).
pub fn read_plane(zip_path: &Path) -> Result<PlaneArtifact> {
    let file = std::fs::File::open(zip_path).map_err(|e| {
        model_err(format!("cannot open artifact {}: {e}", zip_path.display()))
    })?;
    let mut zf = zip::ZipArchive::new(file).map_err(|e| {
        model_err(format!("{} is not a readable zip: {e}", zip_path.display()))
    })?;

    let names: Vec<String> = (0..zf.len())
        .filter_map(|i| {
            zf.by_index(i)
                .ok()
                .and_then(|f| f.name().ok().map(|n| n.into_owned()))
        })
        .collect();

    if !names.iter().any(|n| n == "metadata.yaml") {
        return Err(model_err("plane zip: metadata.yaml missing"));
    }
    let meta_bytes = read_member(&mut zf, "metadata.yaml")?;
    let meta: PlaneMetaYaml = serde_yaml::from_slice(&meta_bytes)
        .map_err(|e| model_err(format!("plane metadata.yaml parse failed: {e}")))?;
    if meta.kind != "plane" {
        return Err(model_err(format!(
            "plane zip: kind={:?}, expected 'plane'",
            meta.kind
        )));
    }
    // Classic zips list per-member sha256s under `members`; the
    // int8-dynamic shipgate zips (heb-vocalized-plane-3.0's layout)
    // list them under `sha256`. Same table shape either way.
    let members: &BTreeMap<String, String> = if !meta.members.is_empty() {
        &meta.members
    } else {
        &meta.sha256
    };
    if !names.iter().any(|n| n == "classes.json") {
        return Err(model_err("plane zip: classes.json missing"));
    }
    let recorded_classes = members
        .get("classes.json")
        .ok_or_else(|| model_err("plane zip: classes.json has no sha256 in metadata"))?;
    // Resolve the graph member through the manifest (never a fixed
    // name): a precision rename cannot silently skip verification.
    let graph_member = members
        .keys()
        .find(|n| n.ends_with(".onnx") && names.iter().any(|x| x == *n))
        .cloned()
        .ok_or_else(|| model_err("plane zip: no manifest-covered .onnx member"))?;
    let recorded_graph = members
        .get(&graph_member)
        .ok_or_else(|| model_err(format!("plane zip: {graph_member} has no sha256 in metadata")))?;

    let graph = read_member(&mut zf, &graph_member)?;
    check_member_sha(&graph_member, &graph, recorded_graph)?;
    let classes_bytes = read_member(&mut zf, "classes.json")?;
    check_member_sha("classes.json", &classes_bytes, recorded_classes)?;
    let classes: Vec<String> = serde_json::from_slice(&classes_bytes)
        .map_err(|e| model_err(format!("plane classes.json parse failed: {e}")))?;

    Ok(PlaneArtifact {
        id: meta.id,
        precision: meta.precision,
        k_passes: meta.k_passes,
        classes,
        graph_member,
        graph,
    })
}

/// A loaded plane model: the ONNX session plus the class vocabulary.
pub struct PlaneModel {
    session: ort::session::Session,
    output_name: String,
    classes: Vec<String>,
    class_to_id: HashMap<String, usize>,
    mark_chars: HashSet<char>,
    k_passes: usize,
}

impl PlaneModel {
    pub fn from_artifact(art: &PlaneArtifact) -> Result<PlaneModel> {
        let intra_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let intra_threads = std::cmp::max(1, intra_threads / 2);

        let env = crate::imf::infer::ort_environment()?;
        let mut builder = ort::session::Session::builder(env)
            .map_err(|e| model_err(format!("session builder failed: {e}")))?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
            .map_err(|e| model_err(format!("optimization level failed: {e}")))?
            .with_intra_threads(intra_threads)
            .map_err(|e| model_err(format!("intra threads failed: {e}")))?;
        let session = builder
            .commit_from_memory(&art.graph)
            .map_err(|e| model_err(format!("onnx session load failed: {e}")))?;

        let inputs: Vec<String> = session
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        for required in ["input_ids", "plane_ids"] {
            if !inputs.iter().any(|n| n == required) {
                return Err(model_err(format!(
                    "plane graph lacks the {required} input (inputs: {inputs:?})"
                )));
            }
        }
        let output_name = session
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| model_err("plane graph has no outputs"))?;

        let mark_chars: HashSet<char> = art
            .classes
            .iter()
            .flat_map(|c| c.chars())
            .collect();
        let class_to_id: HashMap<String, usize> = art
            .classes
            .iter()
            .enumerate()
            .map(|(i, c)| (c.clone(), i))
            .collect();

        Ok(PlaneModel {
            session,
            output_name,
            classes: art.classes.clone(),
            class_to_id,
            mark_chars,
            k_passes: art.k_passes,
        })
    }

    pub fn from_zip(zip_path: &Path) -> Result<PlaneModel> {
        let art = read_plane(zip_path)?;
        PlaneModel::from_artifact(&art)
    }

    pub fn classes(&self) -> &[String] {
        &self.classes
    }

    pub fn k_passes(&self) -> usize {
        self.k_passes
    }

    fn encode(text: &str) -> Vec<i64> {
        text.bytes().map(|b| b as i64 + 3).collect()
    }

    /// One forward pass: (input_ids, plane_ids) -> per-position argmax.
    fn run_pass(&mut self, ids: &[i64], plane: &[i64]) -> Result<Vec<i64>> {
        let seq = ids.len();
        let ids_t = ort::value::Tensor::from_array(([1usize, seq], ids.to_vec()))
            .map_err(|e| model_err(format!("input_ids tensor build failed: {e}")))?;
        let plane_t = ort::value::Tensor::from_array(([1usize, seq], plane.to_vec()))
            .map_err(|e| model_err(format!("plane_ids tensor build failed: {e}")))?;
        let outputs = self
            .session
            .run(ort::inputs![
                "input_ids" => ids_t,
                "plane_ids" => plane_t,
            ])
            .map_err(|e| model_err(format!("plane run failed: {e}")))?;
        let (shape, data) = outputs
            .get(self.output_name.as_str())
            .ok_or_else(|| model_err(format!("plane output {:?} missing", self.output_name)))?
            .try_extract_tensor::<f32>()
            .map_err(|e| model_err(format!("plane output extract failed: {e}")))?;
        let dims: Vec<i64> = shape.iter().copied().collect();
        let width = dims.last().copied().unwrap_or(0) as usize;
        if width == 0 || data.len() < seq * width {
            return Err(model_err(format!(
                "plane logits too short: {} floats for {seq} x {width}",
                data.len()
            )));
        }
        Ok((0..seq).map(|t| argmax(&data[t * width..(t + 1) * width]) as i64).collect())
    }

    /// The K-pass mask-predict loop. `pinned`: optional per-token
    /// class ids (mask = unpinned); pinned positions are conditioned on
    /// AND never overwritten.
    fn decode(&mut self, ids: &[i64], pinned: Option<&[i64]>) -> Result<Vec<i64>> {
        let mask = self.classes.len() as i64;
        let mut plane: Vec<i64> = vec![mask; ids.len()];
        if let Some(pin) = pinned {
            for (i, p) in pin.iter().enumerate() {
                if *p != mask {
                    plane[i] = *p;
                }
            }
        }
        let mut preds = plane.clone();
        for _ in 0..self.k_passes {
            preds = self.run_pass(ids, &plane)?;
            if let Some(pin) = pinned {
                for (i, p) in pin.iter().enumerate() {
                    if *p != mask {
                        preds[i] = *p;
                    }
                }
            }
            plane = preds.clone();
        }
        Ok(preds)
    }

    /// Text -> (skeleton chars, per-base class strings). Marks follow
    /// their base letter; leading marks bind to a NUL anchor that
    /// render drops. Cluster order is preserved as written.
    fn split_planes(&self, text: &str) -> (Vec<char>, Vec<String>) {
        let mut skeleton: Vec<char> = Vec::new();
        let mut classes: Vec<String> = Vec::new();
        let mut current = String::new();
        let close = |skeleton: &mut Vec<char>, classes: &mut Vec<String>, current: &mut String| {
            if current.is_empty() {
                return;
            }
            if skeleton.is_empty() {
                skeleton.push('\x00');
                classes.push(current.clone());
            } else {
                let last = classes.len() - 1;
                classes[last].push_str(current);
            }
            current.clear();
        };
        for ch in text.chars() {
            if self.mark_chars.contains(&ch) {
                current.push(ch);
                continue;
            }
            close(&mut skeleton, &mut classes, &mut current);
            skeleton.push(ch);
            classes.push(String::new());
        }
        close(&mut skeleton, &mut classes, &mut current);
        (skeleton, classes)
    }

    /// Translate `text`: plain (all classes predicted) or with the
    /// user's diacritics pinned and round-tripped byte-exactly.
    pub fn translate(&mut self, text: &str, preserve_diacritics: bool) -> Result<String> {
        if !preserve_diacritics {
            let ids = PlaneModel::encode(text);
            let preds = self.decode(&ids, None)?;
            let mut pos = 0usize;
            let mut out = String::new();
            for ch in text.chars() {
                let n = ch.len_utf8();
                let votes = &preds[pos..(pos + n).min(preds.len())];
                let cid = majority(votes);
                out.push(ch);
                if cid >= 0 && (cid as usize) < self.classes.len() {
                    out.push_str(&self.classes[cid as usize]);
                }
                pos += n;
            }
            return Ok(out);
        }

        let (skeleton, user_classes) = self.split_planes(text);
        let mask = self.classes.len() as i64;
        let skeleton_text: String = skeleton.iter().collect();
        let ids = PlaneModel::encode(&skeleton_text);
        // Per-token pin: a user class (or the mask id when the class is
        // unknown / empty) repeated for each byte of the base char.
        let mut pin: Vec<i64> = Vec::with_capacity(ids.len());
        for (i, ch) in skeleton.iter().enumerate() {
            let cls = &user_classes[i];
            let pid = self
                .class_to_id
                .get(cls)
                .map(|id| *id as i64)
                .unwrap_or(mask);
            for _ in 0..ch.len_utf8() {
                pin.push(pid);
            }
        }
        let preds = self.decode(&ids, Some(&pin))?;
        let mut pos = 0usize;
        let mut out = String::new();
        for (i, ch) in skeleton.iter().enumerate() {
            let n = ch.len_utf8();
            let cls = if !user_classes[i].is_empty() {
                user_classes[i].clone()
            } else {
                let votes = &preds[pos..(pos + n).min(preds.len())];
                let cid = majority(votes);
                if cid >= 0 && (cid as usize) < self.classes.len() {
                    self.classes[cid as usize].clone()
                } else {
                    String::new()
                }
            };
            if *ch == '\x00' {
                out.push_str(&cls);
            } else {
                out.push(*ch);
                out.push_str(&cls);
            }
            pos += n;
        }
        Ok(out)
    }
}

/// Argmax over one logit row (first maximum wins, like numpy/ts).
fn argmax(row: &[f32]) -> usize {
    let mut best = 0usize;
    let mut best_v = f32::NEG_INFINITY;
    for (i, v) in row.iter().enumerate() {
        if *v > best_v {
            best_v = *v;
            best = i;
        }
    }
    best
}

/// Majority vote over a char's byte-token predictions; ties go to the
/// first vote in byte order (ruby `tally.max_by` / ts Map order).
fn majority(votes: &[i64]) -> i64 {
    let mut counts: Vec<(i64, usize)> = Vec::new();
    for &v in votes {
        match counts.iter_mut().find(|(x, _)| *x == v) {
            Some(e) => e.1 += 1,
            None => counts.push((v, 1)),
        }
    }
    let mut best = votes.first().copied().unwrap_or(0);
    let mut best_c = 0usize;
    for (v, c) in counts {
        if c > best_c {
            best_c = c;
            best = v;
        }
    }
    best
}
