//! The Rababa Arabic diacritizer behind the `rababa config:` funcall — a
//! port of the `rababa` gem 0.1.1 (`lib/rababa/{diacritizer,encoders,
//! harakats,reconcile}.rb`), the reference behind Ruby's
//! `Interscript::Stdlib::Functions.rababa` and of the interscript-ts
//! port (`src/ml/models/rababa/*`).
//!
//! The model is not an IMF v1 artifact: it is the CBHG diacritization
//! ONNX the rababa project exported — inputs `src` (int64
//! `[batch_size, n]`) and `lengths` (int64 `[batch_size]`), one float
//! logits output `[batch_size, n, 17]`. It is provisioned the way the
//! Ruby runtime provisions it (`RABABA_DATA`, then the system share
//! directories, as `model-<config>.onnx`) and verified against the
//! sha256 pinned here (the release carries no sidecar).
//!
//! A config key that is not a registered legacy config resolves as an
//! IMF model id instead (`ara-vocalized-small-int8static-2.1`, …): the
//! models.yaml registry locates (or downloads) the verified artifact,
//! and the artifact kind picks the runtime — `kind: plane` runs the
//! K-pass plane model, everything else the IMF v1 greedy
//! encoder-decoder (`iscrs infer`'s run).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::error::{Error, Result};

fn rababa_err(what: impl std::fmt::Display) -> Error {
    Error::Model(format!("rababa: {what}"))
}

/// `Encoders::BasicArabicEncoder`'s `input_chars` in the gem's order;
/// the pad symbol `P` takes id 0.
const INPUT_CHARS: &str = "\u{0628}\u{0636}\u{002E}\u{063A}\u{0649}\u{0647}\u{0638}\u{062E}\u{0629}\u{061F}\u{003A}\u{0637}\u{0633}\u{060C}\u{061B}\u{0641}\u{0646}\u{062F}\u{0624}\u{0644}\u{0648}\u{0626}\u{0622}\u{0643}\u{002D}\u{064A}\u{0630}\u{0627}\u{0635}\u{0634}\u{062D}\u{0632}\u{0621}\u{0645}\u{0623}\u{062C}\u{0625}\u{0020}\u{062A}\u{0631}\u{0642}\u{0639}\u{062B}";

/// `ArabicConstants::ARAB_CHARS` (it contains a space).
const ARAB_CHARS: &str = "\u{0649}\u{0639}\u{0638}\u{062D}\u{0631}\u{0633}\u{064A}\u{0634}\u{0636}\u{0642}\u{0020}\u{062B}\u{0644}\u{0635}\u{0637}\u{0643}\u{0622}\u{0645}\u{0627}\u{0625}\u{0647}\u{0632}\u{0621}\u{0623}\u{0641}\u{0624}\u{063A}\u{062C}\u{0626}\u{062F}\u{0629}\u{062E}\u{0648}\u{0628}\u{0630}\u{062A}\u{0646}";

/// `ArabicConstants::HARAQAT` — the eight basic harakat.
const HARAQAT: [char; 8] = [
    '\u{0652}', '\u{0651}', '\u{064C}', '\u{064D}', '\u{0650}', '\u{064B}', '\u{064E}', '\u{064F}',
];

/// `ArabicConstants::ALL_POSSIBLE_HARAQAT.keys` — the target symbols;
/// the pad symbol takes id 0 (a logits id beyond the table is `nil`,
/// i.e. the empty string, exactly as the gem's `Hash#[]`).
const TARGET_SYMBOLS: [&str; 16] = [
    "P",
    "",
    "\u{064E}",
    "\u{064B}",
    "\u{064F}",
    "\u{064C}",
    "\u{0650}",
    "\u{064D}",
    "\u{0652}",
    "\u{0651}",
    "\u{0651}\u{064E}",
    "\u{0651}\u{064B}",
    "\u{0651}\u{064F}",
    "\u{0651}\u{064C}",
    "\u{0651}\u{0650}",
    "\u{0651}\u{064D}",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cleaner {
    Basic,
    ValidArabic,
}

/// One `rababa-configs` entry (`interscript-maps.yaml`). The gem's
/// `text_encoder` setting only decides `start_symbol_id`, which the
/// diacritizer never reads, so it is not carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RababaConfig {
    pub model_url: &'static str,
    pub model_sha256: &'static str,
    pub max_len: usize,
    pub batch_size: usize,
    pub cleaner: Cleaner,
}

/// The `rababa-configs` entry `\"200\"` of `interscript-maps.yaml` — the
/// one config the corpus registers. Ruby reads that YAML and the
/// interscript-ts runtime ships the same default.
pub const CONFIG_200: RababaConfig = RababaConfig {
    model_url: "https://github.com/secryst/rababa-models/releases/download/0.1/diacritization_model_arabic.onnx",
    model_sha256: "765da9fbfe613632f71469c3e0b9f52616aa676b2825697217dcabddad1c4562",
    max_len: 200,
    batch_size: 32,
    cleaner: Cleaner::ValidArabic,
};

pub fn config_for(key: &str) -> Result<RababaConfig> {
    match key {
        "200" => Ok(CONFIG_200),
        other => Err(rababa_err(format!(
            "no rababa config registered under {other:?}"
        ))),
    }
}

/// Whether the model of a config key is already in the provisioning
/// directory (no download, no hash check) — hosts and tests use it to
/// skip model-backed work when the model is absent.
pub fn is_provisioned(key: &str) -> bool {
    data_dir()
        .map(|dir| dir.join(format!("model-{key}.onnx")).is_file())
        .unwrap_or(false)
}

fn is_harakat(c: char) -> bool {
    HARAQAT.contains(&c)
}

/// Ruby `String#strip`'s set (null + ASCII whitespace only).
fn ruby_strip(s: &str) -> &str {
    s.trim_matches(|c| crate::stdlib::ruby_strip_set(c))
}

/// `Harakats#collapse_whitespace`: `gsub(/[[:space:]]+/, " ")`.
fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_ws {
                out.push(' ');
            }
            in_ws = true;
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

/// `Encoders::TextEncoder#clean`.
fn clean(text: &str, cleaner: Cleaner) -> String {
    match cleaner {
        Cleaner::Basic => ruby_strip(&collapse_whitespace(text)).to_string(),
        Cleaner::ValidArabic => {
            let kept: String = text
                .chars()
                .filter(|c| is_harakat(*c) || ARAB_CHARS.contains(*c))
                .collect();
            ruby_strip(&collapse_whitespace(&kept)).to_string()
        }
    }
}

/// `TextEncoder#input_to_sequence`: every known symbol to its id,
/// unknown symbols (harakat, Latin, digits under the Arabic cleaner)
/// dropped.
fn input_to_sequence(text: &str) -> Vec<i64> {
    text.chars()
        .filter_map(|c| {
            INPUT_CHARS
                .chars()
                .position(|s| s == c)
                .map(|i| i as i64 + 1)
        })
        .collect()
}

/// `Diacritizer#preprocess_text`: truncate, clean, encode, pad to
/// `max_len` with the pad id. The gem truncates with `text[0..max_len]`,
/// an INCLUSIVE range, so `max_len + 1` characters survive — mirrored.
/// (`Harakats#remove_diacritics` is a no-op in the gem — its
/// `UBASIC_HARAQAT` keys are single-quoted `'َ'` literals — and the
/// harakat never reach the sequence anyway: they are not input symbols.)
fn preprocess(text: &str, cfg: &RababaConfig) -> Vec<i64> {
    let mut seq: Vec<i64>;
    let truncated: String;
    let source = if text.chars().count() > cfg.max_len {
        truncated = text.chars().take(cfg.max_len + 1).collect();
        &truncated
    } else {
        text
    };
    seq = input_to_sequence(&clean(source, cfg.cleaner));
    if seq.len() < cfg.max_len {
        seq.resize(cfg.max_len, 0);
    }
    seq
}

/// `Diacritizer#combine_text_and_haraqat`: input symbol + predicted
/// haraqat per position, stopping at the pad or at the last position
/// (the gem's loop breaks once `i == length`, BEFORE emitting it).
fn combine(seq: &[i64], preds: &[i64]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < seq.len() {
        let txt = seq[i];
        let haraq = preds.get(i).copied().unwrap_or(0);
        i += 1;
        if i == seq.len() || txt == 0 {
            break;
        }
        if let Some(sym) = INPUT_CHARS.chars().nth(txt as usize - 1) {
            out.push(sym);
        }
        if let Some(h) = TARGET_SYMBOLS.get(haraq as usize) {
            out.push_str(h);
        }
    }
    out
}

/// `Reconcile#reconcile_strings` over `build_pivot_map`: the diacritized
/// string carries only the symbols the model knows, so the original
/// string's other characters (Latin, digits, dropped letters) are
/// stitched back at the pivot points where both strings agree.
fn reconcile(original: &str, diacritized: &str) -> String {
    let d_original: Vec<char> = original.chars().filter(|c| !is_harakat(*c)).collect();
    let d_diacritized: Vec<char> = diacritized.chars().collect();

    let mut pivots: Vec<(usize, usize)> = Vec::new();
    let mut idx_ori = 0usize;
    for (idx_dia, c_dia) in d_diacritized.iter().enumerate() {
        for i in idx_ori..d_original.len() {
            if *c_dia == d_original[i] {
                idx_ori = i;
                pivots.push((idx_dia, i));
                break;
            }
        }
    }

    let mut out = String::new();
    let (mut pt_dia, mut pt_ori) = (0usize, 0usize);
    for &(x_dia, x_ori) in &pivots {
        if pt_ori < x_ori {
            out.extend(d_original[pt_ori..x_ori].iter());
        }
        if pt_dia < x_dia {
            out.extend(d_diacritized[pt_dia..x_dia].iter());
        }
        out.push(d_original[x_ori]);
        pt_dia = x_dia + 1;
        pt_ori = x_ori + 1;
    }
    out.extend(d_diacritized[pt_dia..].iter());
    out.extend(d_original[pt_ori..].iter());
    out
}

/// A loaded diacritization model: one ONNX session plus its config.
pub struct RababaModel {
    session: ort::session::Session,
    output: String,
    cfg: RababaConfig,
}

impl RababaModel {
    /// Load the ONNX file into a session (the process-wide onnxruntime
    /// environment is shared with the IMF engine).
    pub fn from_file(path: &Path, cfg: RababaConfig) -> Result<Self> {
        let bytes = std::fs::read(path)
            .map_err(|e| rababa_err(format!("model {} read failed: {e}", path.display())))?;
        let env = super::infer::ort_environment()?;
        let intra_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let mut builder = ort::session::Session::builder(env)
            .map_err(|e| rababa_err(format!("session builder failed: {e}")))?;
        builder = builder
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)
            .map_err(|e| rababa_err(format!("optimization level failed: {e}")))?;
        builder = builder
            .with_intra_threads(std::cmp::max(1, intra_threads / 2))
            .map_err(|e| rababa_err(format!("intra threads failed: {e}")))?;
        let session = builder
            .commit_from_memory(&bytes)
            .map_err(|e| rababa_err(format!("onnx session load failed: {e}")))?;
        let output = session
            .outputs()
            .first()
            .map(|o| o.name().to_string())
            .ok_or_else(|| rababa_err("model has no outputs"))?;
        Ok(RababaModel {
            session,
            output,
            cfg,
        })
    }

    /// `Diacritizer#diacritize_text`.
    pub fn diacritize_text(&mut self, text: &str) -> Result<String> {
        let text = ruby_strip(text);
        let seq = preprocess(text, &self.cfg);
        let preds = self.predict(&seq)?;
        Ok(reconcile(text, &combine(&seq, &preds)))
    }

    /// `Diacritizer#predict_batch` for the replicated single row: the
    /// model is fixed-shape `[batch_size, max_len]`, so the sequence is
    /// replicated `batch_size` times and row 0 is kept. The gem's
    /// argmax is `r.each_with_index.max[1]` — ties go to the LARGEST
    /// index, mirrored here.
    fn predict(&mut self, seq: &[i64]) -> Result<Vec<i64>> {
        let batch = self.cfg.batch_size;
        let len = seq.len();
        let mut src = Vec::with_capacity(batch * len);
        for _ in 0..batch {
            src.extend_from_slice(seq);
        }
        let lengths = vec![len as i64; batch];
        let src_t = ort::value::Tensor::from_array(([batch, len], src))
            .map_err(|e| rababa_err(format!("src tensor build failed: {e}")))?;
        let len_t = ort::value::Tensor::from_array(([batch], lengths))
            .map_err(|e| rababa_err(format!("lengths tensor build failed: {e}")))?;
        let outputs = self
            .session
            .run(ort::inputs![
                "src" => src_t,
                "lengths" => len_t,
            ])
            .map_err(|e| rababa_err(format!("model run failed: {e}")))?;
        let (shape, data) = outputs
            .get(self.output.as_str())
            .ok_or_else(|| rababa_err(format!("output {:?} missing", self.output)))?
            .try_extract_tensor::<f32>()
            .map_err(|e| rababa_err(format!("output extract failed: {e}")))?;
        // shape = [batch, seq, classes]; row 0 starts at offset 0.
        let dims: Vec<i64> = shape.iter().copied().collect();
        let classes = dims.get(2).copied().unwrap_or(0) as usize;
        let rows = dims.get(1).copied().unwrap_or(len as i64) as usize;
        if classes == 0 {
            return Err(rababa_err("model output has no class dimension"));
        }
        let mut preds = vec![0i64; len];
        for t in 0..len.min(rows) {
            let seg = &data[t * classes..t * classes + classes];
            let (mut best_v, mut best_i) = (f32::NEG_INFINITY, 0usize);
            for (i, v) in seg.iter().enumerate() {
                if *v >= best_v {
                    best_v = *v;
                    best_i = i;
                }
            }
            preds[t] = best_i as i64;
        }
        Ok(preds)
    }
}

/// The model cache location, the gem's provisioning order: `RABABA_DATA`,
/// then `/var/lib/rababa`, `/usr/local/share/rababa`,
/// `/usr/share/rababa`, `~/.local/share/rababa` — the first WRITABLE one.
fn data_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| rababa_err("no HOME for the rababa data directory"))?;
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("RABABA_DATA") {
        candidates.push(PathBuf::from(p));
    }
    candidates.push(PathBuf::from("/var/lib/rababa"));
    candidates.push(PathBuf::from("/usr/local/share/rababa"));
    candidates.push(PathBuf::from("/usr/share/rababa"));
    candidates.push(home.join(".local/share/rababa"));
    for dir in candidates {
        if std::fs::create_dir_all(&dir).is_ok() && dir.is_dir() {
            return Ok(dir);
        }
    }
    Err(rababa_err(
        "no writable rababa data directory; consider setting RABABA_DATA",
    ))
}

/// Resolve (and if needed provision) the model file of a config: an
/// existing file must match the pinned sha256, otherwise it is fetched
/// from the config's release URL into a temp file, verified, and
/// installed atomically.
fn provision(cfg: &RababaConfig, key: &str) -> Result<PathBuf> {
    let target = data_dir()?.join(format!("model-{key}.onnx"));
    if target.is_file() {
        let actual = super::loader::sha256_file(&target)?;
        if actual == cfg.model_sha256 {
            return Ok(target);
        }
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| rababa_err(format!("cache dir create failed: {e}")))?;
    }
    let tmp = target.with_extension(format!("part-{}", std::process::id()));
    let result = (|| -> Result<()> {
        let res = ureq::get(cfg.model_url)
            .call()
            .map_err(|e| rababa_err(format!("download failed ({}): {e}", cfg.model_url)))?;
        let mut stream = res.into_body().into_reader();
        let mut out = std::fs::File::create(&tmp)
            .map_err(|e| rababa_err(format!("temp file create failed: {e}")))?;
        std::io::copy(&mut stream, &mut out)
            .map_err(|e| rababa_err(format!("download stream failed: {e}")))?;
        drop(out);
        let actual = super::loader::sha256_file(&tmp)?;
        if actual != cfg.model_sha256 {
            return Err(rababa_err(format!(
                "downloaded model sha256 mismatch: got {actual}, pinned {}",
                cfg.model_sha256
            )));
        }
        std::fs::rename(&tmp, &target)
            .map_err(|e| rababa_err(format!("cache install failed: {e}")))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result?;
    Ok(target)
}

/// The registered legacy config: one session per process per key
/// (Ruby memoizes one `Rababa::Diacritizer` per key too).
fn diacritize_legacy(key: &str, cfg: RababaConfig, text: &str) -> Result<String> {
    static MODELS: OnceLock<Mutex<HashMap<String, Arc<Mutex<RababaModel>>>>> = OnceLock::new();
    let cache = MODELS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .map_err(|_| rababa_err("model cache poisoned"))?;
    let model = match guard.get(key) {
        Some(m) => m.clone(),
        None => {
            let path = provision(&cfg, key)?;
            let m = Arc::new(Mutex::new(RababaModel::from_file(&path, cfg)?));
            guard.insert(key.to_string(), m.clone());
            m
        }
    };
    drop(guard);
    let mut model = model
        .lock()
        .map_err(|_| rababa_err("model session busy (poisoned)"))?;
    model.diacritize_text(text)
}

/// IMF model ids carry dash-separated parts (`ara-vocalized-2.0`);
/// legacy config keys ("200") never do. Unshaped keys keep the legacy
/// error without touching the (network) index.
fn looks_like_model_id(key: &str) -> bool {
    key.contains('-')
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The models.yaml index, loaded once per process on first model-id use.
fn cached_index() -> Result<crate::imf::registry::Index> {
    static INDEX: OnceLock<Mutex<Option<crate::imf::registry::Index>>> = OnceLock::new();
    let slot = INDEX.get_or_init(|| Mutex::new(None));
    let mut guard = slot
        .lock()
        .map_err(|_| rababa_err("index cache poisoned"))?;
    if let Some(index) = guard.as_ref() {
        return Ok(index.clone());
    }
    let index = crate::imf::registry::load_index(None)?;
    *guard = Some(index.clone());
    Ok(index)
}

/// A loaded IMF model behind a model-id config key: the `kind: plane`
/// K-pass model or the IMF v1 greedy encoder-decoder.
enum ImfModel {
    Plane(crate::imf::plane::PlaneModel),
    Seq2Seq(crate::imf::infer::OrtEngine),
}

impl ImfModel {
    fn from_path(path: &Path) -> Result<Self> {
        use crate::imf::loader::{artifact_kind, ArtifactKind};
        match artifact_kind(path)? {
            ArtifactKind::Plane => {
                let art = crate::imf::plane::read_plane(path)?;
                Ok(ImfModel::Plane(
                    crate::imf::plane::PlaneModel::from_artifact(&art)?,
                ))
            }
            ArtifactKind::ImfV1 => {
                let graphs = crate::imf::loader::verify_and_read(path)?;
                Ok(ImfModel::Seq2Seq(
                    crate::imf::infer::OrtEngine::from_graphs(&graphs)?,
                ))
            }
        }
    }

    /// `iscrs infer`'s run: plane models vocalize from scratch
    /// (`preserve_diacritics: false`), IMF v1 decodes greedily to the
    /// 512-step cap.
    fn translate(&mut self, text: &str) -> Result<String> {
        match self {
            ImfModel::Plane(m) => m.translate(text, false),
            ImfModel::Seq2Seq(e) => {
                crate::imf::infer::translate(e, text, crate::imf::infer::MAX_DECODE_STEPS)
            }
        }
    }
}

/// The IMF model-id path: resolve the id against `index` into
/// `cache_root`, load the session once per process, run `text`.
fn diacritize_imf_in(
    key: &str,
    text: &str,
    index: &crate::imf::registry::Index,
    cache_root: &Path,
) -> Result<String> {
    let canonical = index.canonical_id(key);
    static IMF_MODELS: OnceLock<Mutex<HashMap<String, Arc<Mutex<ImfModel>>>>> = OnceLock::new();
    let cache = IMF_MODELS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .map_err(|_| rababa_err("model cache poisoned"))?;
    let model = match guard.get(&canonical) {
        Some(m) => m.clone(),
        None => {
            let path = crate::imf::registry::resolve_in(key, index, cache_root)?;
            let m = Arc::new(Mutex::new(ImfModel::from_path(&path)?));
            guard.insert(canonical.clone(), m.clone());
            m
        }
    };
    drop(guard);
    let mut model = model
        .lock()
        .map_err(|_| rababa_err("model session busy (poisoned)"))?;
    model.translate(text)
}

fn diacritize_imf(key: &str, text: &str, index: &crate::imf::registry::Index) -> Result<String> {
    diacritize_imf_in(key, text, index, &crate::imf::registry::cache_dir())
}

/// `RababaAdapter#call`: the diacritizer of a config key, loaded once
/// per process. A registered legacy config ("200") provisions the CBHG
/// model; any other key shaped like an IMF model id resolves through
/// the models.yaml registry (plane or IMF v1 runtime).
pub fn diacritize(key: &str, text: &str) -> Result<String> {
    match config_for(key) {
        Ok(cfg) => diacritize_legacy(key, cfg, text),
        Err(legacy) => {
            if !looks_like_model_id(key) {
                return Err(legacy);
            }
            let index = cached_index()?;
            diacritize_imf(key, text, &index)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleaners_follow_the_gem() {
        let mixed = "هذا نصٌ عربي 123 ABC!";
        assert_eq!(clean(mixed, Cleaner::ValidArabic), "هذا نصٌ عربي");
        assert_eq!(clean(mixed, Cleaner::Basic), mixed);
        assert_eq!(clean("  a \t\n b  ", Cleaner::Basic), "a b");
        // every Unicode whitespace run collapses to one space, then Ruby
        // strip trims the ends (Ruby: "x" for both inputs)
        assert_eq!(clean(" \u{3000} x \u{00A0} ", Cleaner::Basic), "x");
        assert_eq!(clean(" \u{3000} x \u{00A0} ", Cleaner::ValidArabic), "");
    }

    #[test]
    fn sequence_ids_follow_the_gem_tables() {
        // P=0, ب=1, ض=2, "."=3 … ا=28, space=38, ت=39, ر=40, ق=41,
        // ط=12 (Ruby: "بقطر" → [1, 41, 12, 40])
        assert_eq!(
            input_to_sequence("\u{0628}\u{0642}\u{0637}\u{0631}"),
            vec![1, 41, 12, 40]
        );
        assert_eq!(input_to_sequence("\u{0628}\u{062A}"), vec![1, 39]);
        // the space is an input symbol too (id 38); unknown "a" drops
        assert_eq!(input_to_sequence("a \u{0628}"), vec![38, 1]);
        let mut seq = preprocess("ب", &CONFIG_200);
        assert_eq!(seq.len(), 200);
        assert_eq!(&seq[..3], &[1, 0, 0]);
        seq = preprocess(&"ب".repeat(250), &CONFIG_200);
        // the gem's inclusive truncation keeps max_len + 1 symbols
        assert_eq!(seq.len(), 201);
    }

    #[test]
    fn combine_and_reconcile_follow_the_gem() {
        // ب + Fatha, then pad stops the emission
        let mut seq = vec![0i64; 200];
        seq[0] = 1;
        let mut preds = vec![0i64; 200];
        preds[0] = 2;
        assert_eq!(combine(&seq, &preds), "ب\u{064E}");
        // reconcile stitches the dropped Latin and digits back
        assert_eq!(reconcile("abc", ""), "abc");
        assert_eq!(reconcile("قطر 123", "قِطْرَ"), "قِطْرَ 123");
        // the Arabic question mark is an input symbol, so it stays
        assert_eq!(reconcile("ماذا؟ what", "مَاذَا"), "مَاذَا؟ what");
        // the original's own harakat are not part of the pivot map
        assert_eq!(reconcile("قَطَر", "قِطْرَ"), "قِطْرَ");
    }

    #[test]
    fn unknown_config_is_a_named_error() {
        assert!(config_for("200").is_ok());
        assert!(config_for("x").is_err());
    }

    #[test]
    fn model_id_shape_gate() {
        assert!(looks_like_model_id("ara-vocalized-small-int8static-2.1"));
        assert!(looks_like_model_id("ara-diac-1.0"));
        assert!(!looks_like_model_id("999"));
        assert!(!looks_like_model_id("200"));
        assert!(!looks_like_model_id("x"));
        assert!(!looks_like_model_id("ara vocalized"));
        assert!(!looks_like_model_id("ara-vocalized/../x"));
    }

    #[test]
    fn model_id_config_errors_name_the_unknown_id() {
        let dir = std::env::temp_dir().join(format!("iscrs-rababa-index-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("models-index.yaml");
        std::fs::write(
            &path,
            "version: 1\nmodels:\n  tiny-plane-1.0:\n    filename: tiny-plane.zip\n    sha256: 0000000000000000000000000000000000000000000000000000000000000000\n",
        )
        .unwrap();
        let index = crate::imf::registry::load_index(Some(path.to_str().unwrap())).unwrap();
        let err = diacritize_imf_in("ara-vocalized-nope", "قطر", &index, &dir)
            .expect_err("unknown model id");
        assert!(err.to_string().contains("unknown model id"), "{err}");
    }

    #[test]
    fn model_id_runs_the_plane_fixture_end_to_end() {
        // same tiny-plane.zip fixture as tests/plane.rs: the K-pass
        // loop renders "كُتُبُ" for "كتب" deterministically.
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("tiny-plane.zip");
        let sha = crate::imf::loader::sha256_file(&fixture).unwrap();
        let size = std::fs::metadata(&fixture).unwrap().len();
        let dir = std::env::temp_dir().join(format!("iscrs-rababa-imf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let index_path = dir.join("models-index.yaml");
        std::fs::write(
            &index_path,
            format!(
                "version: 1\nmodels:\n  tiny-plane-1.0:\n    filename: tiny-plane.zip\n    url: file://{}\n    sha256: {sha}\n    size: {size}\n",
                fixture.display()
            ),
        )
        .unwrap();
        let index = crate::imf::registry::load_index(Some(index_path.to_str().unwrap())).unwrap();
        let cache_root = dir.join("cache");
        assert_eq!(
            diacritize_imf_in("tiny-plane-1.0", "كتب", &index, &cache_root).unwrap(),
            "كُتُبُ"
        );
        // second call reuses the cached session and verified artifact
        assert_eq!(
            diacritize_imf_in("tiny-plane-1.0", "كتب", &index, &cache_root).unwrap(),
            "كُتُبُ"
        );
    }
}
