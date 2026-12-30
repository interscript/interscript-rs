//! The interpreter: `Interscript::Interpreter::Stage` parity — the
//! stage executor over parallel groups, sequential sub rules, run rules
//! and funcalls.
//!
//! The matcher itself is `crate::program`: every sub rule is compiled
//! once per document into an instruction program and executed by a
//! backtracking VM with no allocations on the match path (the Phase-0
//! overhaul, interscript-rs#59). This module owns the stage walk:
//! the string is carried as a `Vec<char>` through two ping-pong
//! buffers (one decode at stage entry, one encode at exit) and the VM
//! state is reused across every pass of the stage.
//!
//! Semantics contract (from interpreter.rb / stdlib.rb):
//! * `before`     -> lookbehind  (?<=…)
//! * `not_before` -> (?<!…)
//! * `after`      -> lookahead   (?=…)
//! * `not_after`  -> (?!…)
//! * an EMPTY constraint item behaves like the empty regex in that
//!   position: positive constraints become no-ops, negative ones
//!   disable the rule (Ruby `(?<=)` always true / `(?<!)` never true).
//! * parallel groups: single left-to-right pass. Ruby's two paths are
//!   both mirrored (they disagree on duplicate `from` keys): the
//!   tree path (`parallel_replace_tree`, constraint-free groups) is a
//!   last-wins char trie with longest-match scanning; the megaregexp
//!   fallback tries rules in `deterministic_sort_by_max_length`
//!   order (-max_length*100000+idx), first match wins.
//! * replacement `to` items collapse through `nth_string`
//!   (Any -> first string) before building, exactly like build_item.
//! * a gsub pass attempts the pattern at every position INCLUDING the
//!   end (a zero-width pattern produces one final empty match).

use crate::compiled::CompiledBundle;
use crate::document::{Document, StageItem, Sub};
use crate::engine::{LoadReport, MapInfo};
use crate::error::{Error, Result};
use crate::program::{self, CompiledRule, FirstChars, Vm};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

/// A loaded-map cache bound to a load path. `Interscript.transliterate`
/// parity: `transliterate(map_id, string)` runs stage `main`.
pub struct Runtime {
    load_path: Vec<PathBuf>,
    cache: RefCell<BTreeMap<String, Rc<Document>>>,
    /// Dependency-cycle guard.
    loading: RefCell<Vec<String>>,
}

impl Runtime {
    pub fn new(load_path: Vec<PathBuf>) -> Runtime {
        Runtime {
            load_path,
            cache: RefCell::new(BTreeMap::new()),
            loading: RefCell::new(Vec::new()),
        }
    }

    /// The load path this runtime resolves maps over.
    pub fn load_path(&self) -> &[PathBuf] {
        &self.load_path
    }

    /// Preload the maps of a PRECOMPILED bundle (`iscrs bundle
    /// --compiled`, interscript-rs#87) into this runtime's cache: a
    /// subsequent `load` / `transliterate` of a name the bundle carries
    /// returns the prebuilt document without locating or parsing a
    /// source file. Dependency documents inside the bundle are linked
    /// by name (shared `Rc`, one per name); a map the bundle lacks
    /// still resolves through the load path as usual.
    ///
    /// Per-map tolerant, like `Engine::load_bundle`: the report names
    /// any bundle map that could not be materialized (a dependency
    /// missing from the bundle, a cycle). Nothing is written anywhere.
    pub fn preload_compiled(&self, bundle: &CompiledBundle) -> LoadReport {
        let existing = |name: &str| self.cache.borrow().get(name).cloned();
        let (built, loaded, failed) = crate::compiled::resolve(bundle, &existing);
        self.install_compiled(built, loaded, failed)
    }

    /// `preload_compiled` from the JSON document (the parsed bundle is
    /// consumed: documents move into the cache, no clone).
    pub fn preload_compiled_json(&self, json: &str) -> Result<LoadReport> {
        let bundle = CompiledBundle::parse(json)?;
        let existing = |name: &str| self.cache.borrow().get(name).cloned();
        let (built, loaded, failed) = crate::compiled::resolve_owned(bundle, &existing);
        Ok(self.install_compiled(built, loaded, failed))
    }

    fn install_compiled(
        &self,
        built: BTreeMap<String, Rc<Document>>,
        loaded: Vec<MapInfo>,
        failed: Vec<(String, String)>,
    ) -> LoadReport {
        let mut cache = self.cache.borrow_mut();
        for (name, doc) in built {
            cache.insert(name, doc);
        }
        LoadReport { loaded, failed }
    }

    /// Load (and dependency-close) a map document.
    pub fn load(&self, map_id: &str) -> Result<Rc<Document>> {
        if let Some(doc) = self.cache.borrow().get(map_id) {
            return Ok(doc.clone());
        }
        {
            let loading = self.loading.borrow();
            if loading.iter().any(|m| m == map_id) {
                let mut chain = loading.clone();
                chain.push(map_id.to_string());
                return Err(Error::DependencyCycle(chain));
            }
        }
        self.loading.borrow_mut().push(map_id.to_string());
        let result = self.load_uncached(map_id);
        self.loading.borrow_mut().pop();
        result
    }

    /// `Interscript::DSL.parse` parity: a map id that cannot be located
    /// is retried under its reversed name (`Document.reverse_name`) and
    /// the document reversed — e.g. `alalc-bul-Latn-Cyrl-1997` resolves
    /// the `Cyrl-Latn` map run reversed (interscript-ruby dsl.rb). The
    /// retry does NOT itself fall back again (Ruby's `reverse: false`).
    fn load_uncached(&self, map_id: &str) -> Result<Rc<Document>> {
        match self.load_forward(map_id) {
            Err(Error::MapNotFound(_)) => {
                let rev = crate::reverse::reverse_name(map_id);
                if rev == map_id {
                    return Err(Error::MapNotFound(map_id.to_string()));
                }
                match self.load_forward(&rev) {
                    Ok(doc) => {
                        let reversed = Rc::new(crate::reverse::reverse_document(&doc)?);
                        self.cache
                            .borrow_mut()
                            .insert(map_id.to_string(), reversed.clone());
                        Ok(reversed)
                    }
                    Err(Error::MapNotFound(_)) => Err(Error::MapNotFound(map_id.to_string())),
                    Err(e) => Err(e),
                }
            }
            other => other,
        }
    }

    fn load_forward(&self, map_id: &str) -> Result<Rc<Document>> {
        // A preloaded compiled document (or one the reverse-name path
        // just asked for) is already built: no locate, no parse.
        if let Some(doc) = self.cache.borrow().get(map_id) {
            return Ok(doc.clone());
        }
        let path = crate::locate::locate(&self.load_path, map_id)?;
        let source = crate::locate::read_map(&path)?;
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(map_id)
            .to_string();
        let tree = crate::grammar::parse_isc(&source).map_err(|(offset, expected)| Error::Parse {
            map: stem.clone(),
            offset,
            expected,
        })?;

        // Dependency documents load FIRST (NodeAdapter ordering).
        let targets = crate::builder::dependency_targets(&tree);
        let mut imports: Vec<Rc<Document>> = Vec::new();
        let mut dep_docs: BTreeMap<String, Rc<Document>> = BTreeMap::new();
        for (target, alias) in targets {
            let dep = self.load(&target)?;
            match alias {
                Some(name) => {
                    dep_docs.insert(name, dep);
                }
                None => imports.push(dep),
            }
        }

        let doc = Rc::new(crate::builder::build(&tree, &stem, &imports, &dep_docs)?);
        self.cache
            .borrow_mut()
            .insert(map_id.to_string(), doc.clone());
        Ok(doc)
    }

    /// `Interscript.transliterate(map_id, string)`.
    pub fn transliterate(&self, map_id: &str, input: &str) -> Result<String> {
        self.transliterate_stage(map_id, "main", input, None)
    }

    /// ISC-WF-1 W3: transliterate with a language selection (§5.1).
    /// Selecting a language the map does not declare behaves like no
    /// selection (every `when` guard inert).
    pub fn transliterate_lang(
        &self,
        map_id: &str,
        input: &str,
        language: Option<&str>,
    ) -> Result<String> {
        self.transliterate_stage(map_id, "main", input, language)
    }

    pub fn transliterate_stage(
        &self,
        map_id: &str,
        stage: &str,
        input: &str,
        language: Option<&str>,
    ) -> Result<String> {
        let doc = self.load(map_id)?;
        execute_stage(&doc, stage, input, language)
    }

    /// `Interscript.transliterate_each(map_id, string) { |out| ... }`.
    pub fn transliterate_each(
        &self,
        map_id: &str,
        input: &str,
        f: &mut dyn FnMut(&str),
    ) -> Result<()> {
        self.transliterate_each_stage(map_id, "main", input, None, f)
    }

    /// `transliterate_each` on a named stage with a language selection.
    pub fn transliterate_each_stage(
        &self,
        map_id: &str,
        stage: &str,
        input: &str,
        language: Option<&str>,
        f: &mut dyn FnMut(&str),
    ) -> Result<()> {
        let doc = self.load(map_id)?;
        execute_stage_each_pub(&doc, stage, input, language, f)
    }

    /// Run a document's embedded tests; returns (passed, failed, failures).
    /// Embedded tests run WITHOUT a language selection (§5.1 default).
    pub fn run_tests(&self, map_id: &str) -> Result<(usize, usize, Vec<String>)> {
        let doc = self.load(map_id)?;
        let mut passed = 0usize;
        let mut failed = 0usize;
        let mut failures = Vec::new();
        for (input, expected) in &doc.tests.data {
            match self.transliterate(map_id, input) {
                Ok(actual) if &actual == expected => passed += 1,
                Ok(actual) => {
                    failed += 1;
                    failures.push(format!("{input:?} -> {actual:?} (expected {expected:?})"));
                }
                Err(e) => {
                    failed += 1;
                    failures.push(format!("{input:?} -> ERROR {e}"));
                }
            }
        }
        Ok((passed, failed, failures))
    }
}

// ----------------------------------------------------------------------
// Stage execution
// ----------------------------------------------------------------------

/// Public alias for diagnostics and tests.
pub fn execute_stage_pub(
    doc: &Document,
    stage_name: &str,
    input: &str,
    language: Option<&str>,
) -> Result<String> {
    execute_stage(doc, stage_name, input, language)
}

fn execute_stage(
    doc: &Document,
    stage_name: &str,
    input: &str,
    language: Option<&str>,
) -> Result<String> {
    // maps#294 (WO20 fuzz): thread the run chain so a self-recursive or
    // mutually recursive `run` is a named `MapLogicError` (mirroring
    // the W1 `use cycle:` errors) instead of an uncatchable stack-overflow
    // abort. Each entry is the run's RESOLVED target (document name +
    // stage), so keys are unique per hop target and only genuine cycles
    // match.
    let mut stack = vec![format!("map.{}.stage.{}", doc.name, stage_name)];
    // One VM for the whole run, dependency stage runs included: the
    // `transliterate_each` choice state is consumed in execution order
    // across every stage (Ruby's single Fiber).
    let mut vm = Vm::new();
    execute_stage_guarded(doc, stage_name, input, language, &mut stack, &mut vm)
}

/// `Interscript.transliterate_each(map, string) { |out| ... }` parity:
/// run the stage once recording every `any(...)` alternative met in the
/// `to` sides (index 0 selected), yield that result, then re-run once
/// per member of the cartesian product (`opts[0].product(*opts[1..])`:
/// the first alternative varies slowest) and yield each. A map whose `to`
/// sides offer no alternative yields the one result.
pub fn execute_stage_each_pub(
    doc: &Document,
    stage_name: &str,
    input: &str,
    language: Option<&str>,
    f: &mut dyn FnMut(&str),
) -> Result<()> {
    let mut stack = vec![format!("map.{}.stage.{}", doc.name, stage_name)];
    let mut vm = Vm::new();
    vm.begin_counting();
    let first = execute_stage_guarded(doc, stage_name, input, language, &mut stack, &mut vm)?;
    let counts = vm.take_counts();
    f(&first);
    if counts.is_empty() || counts.iter().any(|&n| n == 0) {
        return Ok(());
    }
    let total = counts.iter().try_fold(1usize, |acc, &n| acc.checked_mul(n));
    let Some(total) = total else {
        return Err(Error::MapLogic(format!(
            "transliterate_each: the alternatives of {} any() items overflow the enumeration",
            counts.len()
        )));
    };
    let mut idx = vec![0usize; counts.len()];
    for _ in 1..total {
        // odometer: the last choice varies fastest
        for k in (0..idx.len()).rev() {
            idx[k] += 1;
            if idx[k] < counts[k] {
                break;
            }
            idx[k] = 0;
        }
        vm.begin_selecting(&idx);
        let out = execute_stage_guarded(doc, stage_name, input, language, &mut stack, &mut vm)?;
        f(&out);
    }
    Ok(())
}

fn run_cycle_error(stack: &[String], entry: &str) -> Error {
    let mut chain = stack.to_vec();
    chain.push(entry.to_string());
    Error::MapLogic(format!("run cycle: {}", chain.join(" -> ")))
}

fn execute_stage_guarded(
    doc: &Document,
    stage_name: &str,
    input: &str,
    language: Option<&str>,
    stack: &mut Vec<String>,
    vm: &mut Vm,
) -> Result<String> {
    // W3 §5.1: the selection is honored only if this document declares
    // it — an undeclared selection is like no selection, and every
    // guard stays inert. Re-checked per document (§5.3: each doc
    // gates on its own declaration).
    let language = language.filter(|l| doc.languages.iter().any(|d| d == l));
    let stage = doc
        .lookup_stage(stage_name)
        .ok_or_else(|| Error::MapLogic(format!("stage {stage_name:?} not found in {}", doc.name)))?;
    // Ruby execute_rule: `return if r.reverse_run == true` — a rule or
    // stage carrying reverse_run == true is skipped entirely.
    if stage.reverse_run == Some(true) {
        return Ok(input.to_string());
    }
    // The working string lives as chars in two reusable buffers; each
    // pass reads one and writes the other.
    // The VM (and its choice state) is the caller's: dependency stage
    // runs share it.
    let mut cur: Vec<char> = input.chars().collect();
    let mut buf: Vec<char> = Vec::with_capacity(cur.len());
    // The presence gate spans a RUN of consecutive sequential items (the
    // builder emits one item per `sub`): a rule sequence scans the text
    // once per rule, but most rules never touch a given text. Built when
    // the run is long enough to pay for it, from the text the run starts
    // with, then kept an over-approximation as the passes rewrite it;
    // dropped whenever another kind of item rewrites the text.
    let mut gate: Option<Presence> = None;
    for (idx, item) in stage.items.iter().enumerate() {
        // Ruby execute_rule top: reverse_run == true skips the rule.
        let skipped = match item {
            StageItem::Funcall(f) => f.reverse_run == Some(true),
            StageItem::Run { reverse_run, .. } => *reverse_run == Some(true),
            _ => false,
        };
        if skipped {
            continue;
        }
        // The gate only spans sequential runs: any other item rewrites
        // the text.
        if !matches!(item, StageItem::Sequential(_)) {
            gate = None;
        }
        match item {
            StageItem::Parallel(rules) => {
                buf.clear();
                parallel_pass(doc, rules, &cur, &mut buf, language, vm)?;
                std::mem::swap(&mut cur, &mut buf);
            }
            StageItem::Sequential(rules) => {
                if gate.is_none() {
                    gate = Presence::build(&cur, sequential_run_rules(&stage.items[idx..]));
                }
                for rule in rules {
                    if rule.reverse_run == Some(true) {
                        continue;
                    }
                    let compiled = doc.compiled_rule(rule)?;
                    // W3 §5.2: a guarded rule whose guard is inert is
                    // skipped entirely (behaves as if absent).
                    if !compiled.guard_applies(language) {
                        continue;
                    }
                    if gate.as_ref().is_some_and(|p| !p.admits(&compiled.required)) {
                        continue;
                    }
                    buf.clear();
                    let changed = sub_pass(&compiled, &cur, &mut buf, vm)?;
                    if changed {
                        std::mem::swap(&mut cur, &mut buf);
                        if let Some(p) = gate.as_mut() {
                            p.feed(compiled.outputs.as_deref());
                        }
                    }
                }
            }
            StageItem::Run { dep, stage, .. } => match dep {
                Some(alias) => {
                    let dep_doc = doc.dep_aliases.get(alias).ok_or_else(|| {
                        Error::MapLogic(format!("dep alias {alias:?} not found in {}", doc.name))
                    })?;
                    // The cycle key is the RESOLVED target (doc name +
                    // stage), not the alias spelling: distinct levels of
                    // a dependency chain may spell the same alias for
                    // different targets (the tamil/tamllatn library
                    // chain does), and only a repeated resolved target
                    // is a genuine cycle.
                    let entry = format!("map.{}.stage.{}", dep_doc.name, stage);
                    if stack.iter().any(|e| e == &entry) {
                        return Err(run_cycle_error(stack, &entry));
                    }
                    stack.push(entry);
                    // W3 §5.3: the selection threads into dependency
                    // stage runs (each document's own declaration
                    // gates its guards).
                    let r = execute_stage_guarded(dep_doc, stage, &chars_to_string(&cur), language, stack, vm);
                    stack.pop();
                    cur = r?.chars().collect();
                }
                None => {
                    let entry = format!("map.{}.stage.{}", doc.name, stage);
                    if stack.iter().any(|e| e == &entry) {
                        return Err(run_cycle_error(stack, &entry));
                    }
                    stack.push(entry);
                    let r = execute_stage_guarded(doc, stage, &chars_to_string(&cur), language, stack, vm);
                    stack.pop();
                    cur = r?.chars().collect();
                }
            },
            StageItem::Funcall(funcall) => {
                let s = chars_to_string(&cur);
                cur = funcall.name.apply(s, &funcall.kwargs)?.chars().collect();
            }
        }
    }
    Ok(chars_to_string(&cur))
}

/// The rules of the run of consecutive sequential items starting at
/// `items[0]` — the work the presence gate can save.
fn sequential_run_rules(items: &[StageItem]) -> usize {
    items
        .iter()
        .take_while(|it| matches!(it, StageItem::Sequential(_)))
        .map(|it| match it {
            StageItem::Sequential(rules) => rules.len(),
            _ => 0,
        })
        .sum()
}

fn chars_to_string(chars: &[char]) -> String {
    chars.iter().collect()
}

/// Single left-to-right simultaneous pass. Ruby has TWO paths and
/// they disagree on duplicate `from` keys, so both are mirrored:
///
/// * tree path (`Stdlib.parallel_replace_tree`), used when every rule
///   is constraint-free and builds to plain from-strings: a
///   last-wins char-trie, longest match at each position;
/// * megaregexp path (the rescue fallback): rules tried in
///   `deterministic_sort_by_max_length` order (-max_length*100000+idx),
///   first match wins.
///
/// The plan (tree or ordered, first-char-bucketed rule set) is built
/// once per document and language selection (`program::build_plan`).
fn parallel_pass(
    doc: &Document,
    rules: &[Sub],
    chars: &[char],
    out: &mut Vec<char>,
    language: Option<&str>,
    vm: &mut Vm,
) -> Result<()> {
    let plan = doc.parallel_plan(rules, language)?;
    // The trie carries first-alternative strings only: an enumerating
    // run takes the ordered path so every `any` is a choice point.
    if let Some(trie) = &plan.tree {
        if !(vm.is_enumerating() && plan.tree_has_alts) {
            program::tree_scan(trie, chars, out);
            return Ok(());
        }
    }
    // Every rule's replacement is built once per pass, up front, in
    // Ruby's build order — a rule's gsub replacement string is the same
    // at every match of the pass.
    vm.reset_pass();
    for rule in &plan.pass_rules {
        vm.materialize(rule);
    }
    let len = chars.len();
    let mut copied = 0usize; // chars[..copied] are already emitted
    let mut pos = 0usize;
    // A gsub pass attempts the megaregexp at every position INCLUDING
    // the end (a zero-width pattern produces one final empty match) —
    // the same contract `sub_pass` documents. The `pos < len` bound
    // here left assertion-only reversed rules (e.g. ALA-LC Arabic
    // rule-8a's word-initial-hamzah restore) inert at end-of-string
    // while ruby/ts/py fired them there (WO20 reverse golden, manifest
    // family 1).
    while pos <= len {
        // Rules whose first char is known cannot match at the end;
        // elsewhere only the rules bucketed for this char (plus the
        // unprefilterable set) are tried, in order.
        let mut matched: Option<(&CompiledRule, usize)> = None;
        for rule in plan.candidates(chars.get(pos).copied()) {
            // The `any` bucket carries the anchor rules (their first
            // set is LineStart/LineEnd, not a char) and the
            // unprefilterable ones: the anchor test is O(1).
            if !rule.first.allows(chars, pos) {
                continue;
            }
            // The second consumed char, when every match consumes one —
            // the same candidate prefilter the sequential pass runs, so
            // an ordered block no longer sends candidates that fail on
            // their second char to the VM.
            if let Some(second) = &rule.second {
                if !second.allows(chars, pos + 1) {
                    continue;
                }
            }
            if let Some(end) = vm.run_rule(chars, rule, pos)? {
                matched = Some((rule, end));
                break;
            }
        }
        match matched {
            Some((rule, end)) => {
                out.extend(&chars[copied..pos]);
                vm.emit(chars, rule, pos, end, out)?;
                copied = end;
                // Ruby gsub: a zero-width match cannot loop — advance
                // at least one char.
                pos = std::cmp::max(end, pos + 1);
            }
            None => pos += 1,
        }
    }
    out.extend(&chars[copied..]);
    Ok(())
}

/// Second-char set membership (a `SecondChars` range list against the
/// char after the candidate position).
#[inline]
fn second_allows(rs: &[(char, char)], c: Option<char>) -> bool {
    match c {
        Some(c) => rs.iter().any(|(lo, hi)| *lo <= c && c <= *hi),
        None => false,
    }
}

/// Sequential gsub pass for one compiled sub rule. Returns whether the
/// rule matched anywhere (the caller keeps the old text when it did not
/// — no copy, no swap).
fn sub_pass(rule: &CompiledRule, chars: &[char], out: &mut Vec<char>, vm: &mut Vm) -> Result<bool> {
    // the replacement string is built once per pass (one choice point
    // per `any`, wherever in the pass the rule matches)
    vm.reset_pass();
    vm.materialize(rule);
    let len = chars.len();
    let mut copied = 0usize; // chars[..copied] are already emitted
    let mut pos = 0usize;
    let mut matched = false;
    // Fast path: a single-char first set (the common case — a literal
    // first char) — one tight comparison per position, no enum match.
    if let FirstChars::Ranges(rs) = &rule.first {
        if rs.len() == 1 && rs[0].0 == rs[0].1 {
            let target = rs[0].0;
            let second = match &rule.second {
                Some(FirstChars::Ranges(sr)) => Some(sr.as_ref()),
                _ => None,
            };
            while pos < len {
                // scan to the next occurrence of the first char
                let Some(off) = find_char(&chars[pos..], target) else {
                    break;
                };
                pos += off;
                if let Some(sr) = second {
                    if !second_allows(sr, chars.get(pos + 1).copied()) {
                        pos += 1;
                        continue;
                    }
                }
                match vm.run_rule(chars, rule, pos)? {
                    Some(end) => {
                        out.extend(&chars[copied..pos]);
                        vm.emit(chars, rule, pos, end, out)?;
                        copied = end;
                        pos = std::cmp::max(end, pos + 1);
                        matched = true;
                    }
                    None => pos += 1,
                }
            }
            // a consuming-first-char rule cannot match at pos == len
            if !matched {
                return Ok(false);
            }
            out.extend(&chars[copied..]);
            return Ok(true);
        }
    }
    // A gsub pass attempts the pattern at every position INCLUDING the
    // end (a zero-width pattern produces one final empty match).
    while pos <= len {
        // Candidate prefilter: the first consumed char (when known) or
        // the line anchor (when every match path starts with one) rules
        // out every position it rejects.
        if !rule.first.allows(chars, pos) {
            pos += 1;
            continue;
        }
        // The second consumed char, when every match consumes one.
        if let Some(second) = &rule.second {
            if !second.allows(chars, pos + 1) {
                pos += 1;
                continue;
            }
        }
        match vm.run_rule(chars, rule, pos)? {
            Some(end) => {
                out.extend(&chars[copied..pos]);
                vm.emit(chars, rule, pos, end, out)?;
                copied = end;
                pos = std::cmp::max(end, pos + 1);
                matched = true;
            }
            None => pos += 1,
        }
    }
    if !matched {
        return Ok(false);
    }
    out.extend(&chars[copied..]);
    Ok(true)
}

/// Literal presence of the working text over one sequential run — the
/// pass-level gate. A rule whose always-consumed literal prefix
/// (`CompiledRule::required`) is absent cannot match anywhere, so its
/// pass is skipped: a rule-sequence map (the 343-sub McCune–Reischauer
/// Korean pipeline) otherwise scans the text once per rule, and the
/// rules whose first char the text never contains still pay the full
/// scan.
///
/// Built once per run when the run is long enough to pay for it, and
/// kept an OVER-approximation as the passes rewrite the text:
/// replacement outputs join the char set; nothing is ever removed, so
/// a skip stays sound. A case-transform `to` emits chars that are not
/// enumerable at compile time — the gate is dropped after one runs.
struct Presence {
    /// BMP code points present (one bit per code point).
    bmp: Vec<u64>,
    /// Astral code points present.
    astral: std::collections::HashSet<char>,
    live: bool,
}

/// Build the gate only when the scans it saves outweigh its own pass:
/// the block would otherwise do `len * rules` candidate checks.
const PRESENCE_MIN_WORK: usize = 2_000_000;

impl Presence {
    fn build(chars: &[char], rules: usize) -> Option<Presence> {
        if chars.len().saturating_mul(rules) < PRESENCE_MIN_WORK {
            return None;
        }
        let mut p = Presence {
            bmp: vec![0u64; 1024],
            astral: std::collections::HashSet::new(),
            live: true,
        };
        p.insert_all(chars);
        Some(p)
    }

    fn insert_all(&mut self, chars: &[char]) {
        for &c in chars {
            let u = c as u32;
            if u < 0x1_0000 {
                self.bmp[(u >> 6) as usize] |= 1u64 << (u & 63);
            } else {
                self.astral.insert(c);
            }
        }
    }

    #[inline]
    fn has(&self, c: char) -> bool {
        let u = c as u32;
        if u < 0x1_0000 {
            self.bmp[(u >> 6) as usize] & (1u64 << (u & 63)) != 0
        } else {
            self.astral.contains(&c)
        }
    }

    /// Whether a rule with this always-consumed literal prefix can match.
    fn admits(&self, required: &[char]) -> bool {
        if !self.live || required.is_empty() {
            return true;
        }
        self.has(required[0])
    }

    /// The chars a rule that just matched can have added (`None`: not
    /// enumerable — stop gating this run).
    fn feed(&mut self, outputs: Option<&[char]>) {
        match outputs {
            None => self.live = false,
            Some(cs) => self.insert_all(cs),
        }
    }
}

/// The next occurrence of `target` in `chars` (the single-char candidate
/// scan): 16-wide chunks first — the slice iterator's `position` checks
/// bounds per step, a chunk loop lets the comparison pipeline.
#[inline]
fn find_char(chars: &[char], target: char) -> Option<usize> {
    let mut base = 0usize;
    let mut rest = chars;
    while rest.len() >= 16 {
        let (chunk, tail) = rest.split_at(16);
        for (k, &c) in chunk.iter().enumerate() {
            if c == target {
                return Some(base + k);
            }
        }
        base += 16;
        rest = tail;
    }
    rest.iter().position(|&c| c == target).map(|o| base + o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presence_of(text: &str, rules: usize) -> Presence {
        Presence::build(&text.chars().collect::<Vec<_>>(), rules).expect("gate built")
    }

    #[test]
    fn presence_gate_admits() {
        // below the work threshold there is no gate at all
        assert!(Presence::build(&"ab".chars().collect::<Vec<_>>(), 2).is_none());
        let p = presence_of("abc\u{1F600}de", 1_000_000);
        // the always-consumed first char must be present (BMP and astral)
        assert!(p.admits(&['c']));
        assert!(p.admits(&['\u{1F600}']));
        assert!(!p.admits(&['x']));
        // no information: always admitted
        assert!(p.admits(&[]));
    }

    #[test]
    fn presence_gate_tracks_rewrites() {
        let mut p = presence_of("ab", 1_000_000);
        assert!(!p.admits(&['x']));
        // a rule's literal outputs join the set: a later rule on "x" can fire
        p.feed(Some(&['x']));
        assert!(p.admits(&['x']));
        // an unknown output drops the gate for the rest of the run
        p.feed(None);
        assert!(!p.live);
        assert!(p.admits(&['q']));
    }

    #[test]
    fn chunked_scan_finds_every_position() {
        let chars: Vec<char> = "abcdefghijklmnopqrstuvwxyz0123456789".chars().collect();
        for (i, &c) in chars.iter().enumerate() {
            assert_eq!(find_char(&chars, c), Some(i));
            assert_eq!(find_char(&chars[i..], c), Some(0));
        }
        assert_eq!(find_char(&chars, 'Z'), None);
        assert_eq!(find_char(&chars[30..], '5'), Some(1));
        assert_eq!(find_char(&chars[35..], 'z'), None);
    }
}
