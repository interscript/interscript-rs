//! ML model support: the IMF v1 artifacts (interscript-models
//! SPEC.md, normative) — byte tokenizer, checksum-verified zip loading,
//! the models.yaml registry, ONNX greedy single-row inference, the
//! frozen conformance-fixture harness, the `kind: plane` family — and
//! the Rababa Arabic diacritizer behind the `rababa config:` funcall.

pub mod conformance;
pub mod infer;
pub mod loader;
pub mod plane;
pub mod rababa;
pub mod registry;
pub mod tokens;
