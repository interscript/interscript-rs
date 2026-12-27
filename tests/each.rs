//! `Interscript.transliterate_each` parity (`each: true`): the
//! `to`-side `any(...)` alternatives are the choice points, recorded in
//! execution order on a first run, then enumerated as Ruby's
//! `opts[0].product(*opts[1..])` — the first choice varies slowest.
//!
//! Ground truth: interscript-ruby `spec/transliterate_each_spec.rb`
//! (`stage { sub "X", any("abcd"); sub "Y", any("defg"); sub "Z",
//! any("ghij") }` on "XYZ" → adg adh adi adj aeg …) and the
//! `Interpreter#call(each: true)` Fiber driver.

use interscript_rs::{Engine, Runtime};
use std::path::PathBuf;

fn each_maps() -> Vec<PathBuf> {
    vec![PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/each_maps")]
}

fn collect(rt: &Runtime, map: &str, input: &str) -> Vec<String> {
    let mut out = Vec::new();
    rt.transliterate_each(map, input, &mut |s| out.push(s.to_string()))
        .unwrap_or_else(|e| panic!("{map}: {e}"));
    out
}

/// The Ruby spec's stage: three sequential rules with four alternatives
/// each → 64 results, the first five as Ruby yields them.
#[test]
fn sequential_rules_product_in_ruby_order() {
    let rt = Runtime::new(each_maps());
    assert_eq!(rt.transliterate("t-each-seq", "XYZ").unwrap(), "adg");
    let all = collect(&rt, "t-each-seq", "XYZ");
    assert_eq!(all.len(), 64);
    assert_eq!(&all[..5], ["adg", "adh", "adi", "adj", "aeg"]);
    assert_eq!(all[4 * 4 * 4 - 1], "dgj");
    // every member exactly once
    let mut sorted = all.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 64);
}

/// A rule that matches twice in a pass keeps ONE choice: the gsub
/// replacement string is built once per rule per pass.
#[test]
fn one_choice_per_rule_per_pass() {
    let rt = Runtime::new(each_maps());
    assert_eq!(collect(&rt, "t-each-twice", "XX"), ["aa", "bb"]);
    assert_eq!(collect(&rt, "t-each-twice", "X-X"), ["a-a", "b-b"]);
}

/// Alternatives may be multi-char strings.
#[test]
fn multi_char_alternatives() {
    let rt = Runtime::new(each_maps());
    assert_eq!(collect(&rt, "t-each-multi", "X"), ["a", "bc"]);
    assert_eq!(rt.transliterate("t-each-multi", "X").unwrap(), "a");
}

/// A parallel group whose rules carry alternatives: the trie holds the
/// first alternative only, so enumeration takes the ordered path. Every
/// rule's alternatives join the product whether or not the rule
/// matched (Ruby's Interpreter counts them at build time), so an input
/// that matches one of two rules yields each of its results twice.
#[test]
fn parallel_group_alternatives() {
    let rt = Runtime::new(each_maps());
    assert_eq!(rt.transliterate("t-each-par", "XY").unwrap(), "ac");
    assert_eq!(collect(&rt, "t-each-par", "XY"), ["ac", "ad", "bc", "bd"]);
    assert_eq!(collect(&rt, "t-each-par", "X"), ["a", "a", "b", "b"]);
}

/// "yields the one result when no rule offers an alternative" (the spec).
#[test]
fn no_alternative_yields_the_one_result() {
    let rt = Runtime::new(each_maps());
    assert_eq!(collect(&rt, "t-each-none", "XY"), ["ab"]);
}

/// The source-string engine projects the same enumeration.
#[test]
fn engine_enumerates_like_the_runtime() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/each_maps");
    let mut engine = Engine::new();
    for name in ["t-each-seq", "t-each-par", "t-each-twice"] {
        let src = std::fs::read_to_string(dir.join(format!("{name}.isc"))).unwrap();
        engine.load_map(name, &src).unwrap();
    }
    let mut seq = Vec::new();
    engine
        .transliterate_each("t-each-seq", "XYZ", &mut |s| seq.push(s.to_string()))
        .unwrap();
    assert_eq!(seq.len(), 64);
    assert_eq!(&seq[..5], ["adg", "adh", "adi", "adj", "aeg"]);
    let mut par = Vec::new();
    engine
        .transliterate_each("t-each-par", "XY", &mut |s| par.push(s.to_string()))
        .unwrap();
    assert_eq!(par, ["ac", "ad", "bc", "bd"]);
    let mut twice = Vec::new();
    engine
        .transliterate_each("t-each-twice", "XX", &mut |s| twice.push(s.to_string()))
        .unwrap();
    assert_eq!(twice, ["aa", "bb"]);
}
