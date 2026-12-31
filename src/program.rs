//! Compiled rule programs and the backtracking VM — the Phase-0
//! matcher (interscript-rs#59).
//!
//! The interpreter this replaces was a CPS walk over the `Item` tree:
//! every literal compare materialized a `Vec<char>`, every sequence
//! step cloned the tail of the tree (`rest.to_vec()`), every capture
//! group cloned a snapshot, and the parallel trie was rebuilt per
//! string. A 10 s sample of the golden capture put two thirds of the
//! CPU in the allocator. Every `Sub` is now compiled ONCE per document
//! into a flat instruction program (`Compiler`) and executed by a
//! backtracking VM (`Vm`) with an explicit choice stack — zero
//! allocations on the match path, no host regex engine.
//!
//! The exploration ORDER is the interpreter's, exactly, so the
//! observable semantics (and the golden capture) are unchanged:
//! * `any(...)` is ordered choice — the first entry whose continuation
//!   accepts wins (`Split` chains);
//! * `maybe`/`some` are greedy with give-back; `some` requires at least
//!   one consuming iteration and rejects zero-width iterations
//!   (`Mark`/`Moved` scratch slots);
//! * a capture group is a restore point: when its continuation fails,
//!   every slot write since its entry is undone (`Guard` frame +
//!   undo log) — and ONLY capture groups restore; a plain `Split`
//!   backtracking does not, which is what lets captures made inside a
//!   lookaround persist the way the interpreter's did;
//! * constraints are `Look` instructions: a lookbehind is a scan over
//!   the starts that can reach the current position (bounded by the
//!   item's maximum match length — the unbounded `some`/`ref` cases
//!   fall back to the full scan the interpreter always did), a
//!   lookahead a single anchored run; `not_before`/`not_after` fail the
//!   path on a hit;
//! * a sticky error (`Err`) aborts the match with that error, as the
//!   interpreter's recorded-error channel did.
//!
//! Two precomputed side tables keep the parallel pass from running
//! the VM for rules that cannot match at a position: `FirstChars`
//! (the set of chars a rule can consume first, or "unknown") buckets
//! the megaregexp order by first char, and the per-`Sub` `max_length` /
//! `from_key` replace the per-pass recomputation.

use crate::document::{Document, Sub, SubTo};
use crate::error::{Error, Result};
use crate::item::Item;
use crate::stdlib::{ruby_strip_set, swapcase, title_case, Prim};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

const MAX_ALIAS_DEPTH: usize = 64;

// ----------------------------------------------------------------------
// Instructions
// ----------------------------------------------------------------------

/// One VM instruction. `Split`/`Jmp` targets are absolute indices
/// into the rule's instruction vector.
#[derive(Debug, Clone)]
pub(crate) enum Inst {
    /// Single literal char.
    Char(char),
    /// Literal char run (two or more): a slice of the rule's `runs`.
    Chars { start: u32, len: u32 },
    /// Character-class primitive (word, digit, any_character, ...).
    Class(Prim),
    /// A character class as an explicit inclusive-range list (a set of
    /// single-char alternatives collapsed at compile time — `any("…")`
    /// over a long string is one instruction, not a thousand Splits):
    /// the ranges live in the rule's `sets` arena.
    CharSet {
        start: u32,
        len: u32,
    },
    /// Inclusive codepoint range.
    Range(char, char),
    /// Zero-width assertion (boundary, non_boundary, line_start/end).
    Assert(Prim),
    /// Ordered choice: continue at `.0`; on failure resume at `.1`.
    Split(u32, u32),
    Jmp(u32),
    /// Capture group open: a restore point plus the slot start write.
    Open(usize),
    /// Capture group close: the slot end write.
    Close(usize),
    /// Backreference to a capture slot (fails when unparticipated).
    Ref(usize),
    /// Lookaround: run the sub-program at `pc` from the current
    /// position. `behind` = right-anchored scan over starts (bounded
    /// by `max_len`, `u32::MAX` = unbounded), `neg` = fail the path
    /// on a hit.
    Look { pc: u32, behind: bool, neg: bool, max_len: u32 },
    /// scratch[slot] = pos (loop bookkeeping).
    Mark(u32),
    /// Fail when pos == scratch[slot]: the `some` zero-width-iteration
    /// guard and its "consumed at least once" exit check.
    Moved(u32),
    /// Unconditional failure (an empty `any()`, the `none` primitive).
    Fail,
    /// Record `errors[idx]` and abort the whole match (a side table
    /// keeps the instruction word at 16 bytes).
    Err(u32),
    /// Accept (the continuation's after/not_after checks precede it).
    Match,
}

// The instruction word is the per-rule memory floor (the corpus
// compiles to ~2.2M instructions across 311k rules): errors live in a
// per-rule side table and the lookaround bound packs into a u32 so a
// word stays at 16 bytes.
const _: () = assert!(std::mem::size_of::<Inst>() <= 16);

/// The precompiled `to` side: `build_item(to, :str)` + the gsub escape
/// decoding, resolved once into segments so a match emits by copy.
#[derive(Debug, Clone)]
enum Replacement {
    Upcase,
    Downcase,
    TitleCase,
    Reverse,
    Strip,
    Swapcase,
    Segs(Vec<RepSeg>),
    /// A `to` side carrying `any(...)` alternatives: the raw string is
    /// rendered per pass with the current choice selection, then decoded
    /// like a `Segs` build (`Interscript.transliterate_each` parity).
    Tree(Vec<TreeToken>),
}

/// One node of a `to` side that carries alternatives: a raw chunk of the
/// gsub replacement string, or an `any(...)` whose alternatives are
/// themselves token sequences (`Any#nth_string` recurses into the chosen
/// alternative).
#[derive(Debug, Clone)]
enum TreeToken {
    Raw(String),
    Alt(Vec<Vec<TreeToken>>),
}

#[derive(Debug, Clone)]
enum RepSeg {
    Lit(String),
    /// `\N` — an unparticipated group emits nothing.
    Group(usize),
    /// `\0` / `\&` — the whole match.
    Whole,
}

/// The set of chars a rule can consume FIRST. `Any` = cannot prefilter
/// (an empty match, a backreference or a sticky error is reachable
/// before any consumption).
#[derive(Debug, Clone)]
pub(crate) enum FirstChars {
    Any,
    Ranges(Box<[(char, char)]>),
    /// Every path to a match passes `line_start` before any consumer: a
    /// match can only start at a line start (pos == 0 or a preceding
    /// newline).
    LineStart,
    /// Every path to a match passes `line_end` before any consumer: a
    /// match can only start at a line end (pos == len or a following
    /// newline).
    LineEnd,
}

impl FirstChars {
    #[cfg(test)]
    pub(crate) fn is_any(&self) -> bool {
        matches!(self, FirstChars::Any)
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, c: char) -> bool {
        match self {
            FirstChars::Any | FirstChars::LineStart | FirstChars::LineEnd => true,
            FirstChars::Ranges(rs) => rs.iter().any(|(lo, hi)| *lo <= c && c <= *hi),
        }
    }

    /// Candidate-position test: a match can only start at `pos` when
    /// this holds. A necessary condition — the VM still runs the rule.
    #[inline]
    pub(crate) fn allows(&self, chars: &[char], pos: usize) -> bool {
        match self {
            FirstChars::Any => true,
            FirstChars::Ranges(rs) => match chars.get(pos) {
                Some(c) => rs.iter().any(|(lo, hi)| *lo <= *c && *c <= *hi),
                None => false,
            },
            FirstChars::LineStart => pos == 0 || chars[pos - 1] == '\n',
            FirstChars::LineEnd => pos == chars.len() || chars[pos] == '\n',
        }
    }
}

/// A `Sub` compiled for execution (cached per document, see
/// `Document::compiled_rule`).
pub(crate) struct CompiledRule {
    insts: Vec<Inst>,
    /// Literal char runs (`Inst::Chars` slices), one arena per rule.
    runs: Vec<char>,
    /// Range-list arena for `Inst::CharSet` (one per rule).
    sets: Vec<(char, char)>,
    /// The sticky errors `Inst::Err` indexes.
    errors: Vec<Error>,
    /// Capture slots (group_count + 1).
    slots: u32,
    /// Scratch slots for `some` loops.
    scratch: u32,
    /// The deterministic parallel sort key (`Sub#max_length`).
    pub(crate) max_length: usize,
    /// W3 `when` guards.
    when: Vec<String>,
    /// The `to` side. `Err` mirrors build_item raising — raised only
    /// once a match is found, exactly like the interpreter.
    replacement: std::result::Result<Replacement, Box<Error>>,
    /// First-consumed-char set (the pass-level prefilter).
    pub(crate) first: FirstChars,
    /// Second-consumed-char set, when every match consumes a second char
    /// (candidate prefilter, see `second_chars`).
    pub(crate) second: Option<FirstChars>,
    /// The literal chars every match consumes first, in text order (the
    /// block-level presence gate, see `interpreter::Presence`).
    pub(crate) required: Box<[char]>,
    /// Every char the `to` side can emit that is not a copy of the input;
    /// `None` when the output is a case transform of the match (unknown
    /// chars — the gate is dropped after such a rule runs).
    pub(crate) outputs: Option<Box<[char]>>,
}

impl CompiledRule {
    /// Whether the `to` side carries `any(...)` alternatives (the
    /// tree path holds collapsed strings only, so such a group falls to
    /// the ordered plan when enumerating).
    pub(crate) fn has_alternatives(&self) -> bool {
        matches!(self.replacement.as_ref(), Ok(Replacement::Tree(_)))
    }

    /// W3 rule-level applicability (`Sub#guard_applies`).
    pub(crate) fn guard_applies(&self, language: Option<&str>) -> bool {
        self.when.is_empty()
            || language.is_some_and(|l| self.when.iter().any(|w| w == l))
    }
}

// ----------------------------------------------------------------------
// Compiler
// ----------------------------------------------------------------------

struct Compiler<'a> {
    doc: &'a Document,
    insts: Vec<Inst>,
    runs: Vec<char>,
    sets: Vec<(char, char)>,
    errors: Vec<Error>,
    scratch: u32,
    /// Lookaround sub-programs waiting to be appended after `Match`:
    /// (instruction index to patch, item, behind, neg, max_len).
    pending: Vec<(usize, &'a Item, bool, bool, u32)>,
}

/// Compile a sub rule: the constraint order is the interpreter's
/// (before, not_before, from, not_after, after), with the after-side
/// checks inside the continuation — i.e. right before `Match`, so a
/// rejected end backtracks into the other `from` alternatives.
pub(crate) fn compile_rule(rule: &Sub, doc: &Document) -> CompiledRule {
    let mut c = Compiler {
        doc,
        insts: Vec::new(),
        runs: Vec::new(),
        sets: Vec::new(),
        errors: Vec::new(),
        scratch: 0,
        pending: Vec::new(),
    };
    if let Some(before) = &rule.before {
        c.look(before, true, false);
    }
    if let Some(nb) = &rule.not_before {
        c.look(nb, true, true);
    }
    c.item(&rule.from, 0);
    if let Some(na) = &rule.not_after {
        c.look(na, false, true);
    }
    if let Some(after) = &rule.after {
        c.look(after, false, false);
    }
    c.insts.push(Inst::Match);
    let mut i = 0;
    while i < c.pending.len() {
        let (slot, item, behind, neg, max_len) = c.pending[i];
        let pc = c.insts.len() as u32;
        c.insts[slot] = Inst::Look { pc, behind, neg, max_len };
        c.item(item, 0);
        c.insts.push(Inst::Match);
        i += 1;
    }

    let first = first_chars(&c.insts, &c.runs, &c.sets);
    let second = second_chars(&c.insts, &c.runs, &c.sets);
    let replacement = compile_replacement(&rule.to, doc).map_err(Box::new);
    let outputs = output_chars(replacement.as_ref());
    let required = required_chars(&c.insts, &c.runs);
    CompiledRule {
        errors: c.errors,
        runs: c.runs,
        sets: c.sets,
        slots: (rule.group_count + 1) as u32,
        scratch: c.scratch,
        max_length: rule.max_length(),
        when: rule.when.clone(),
        replacement,
        first,
        second,
        required: required.into_boxed_slice(),
        outputs: outputs.map(Vec::into_boxed_slice),
        insts: c.insts,
    }
}

impl<'a> Compiler<'a> {
    fn pc(&self) -> usize {
        self.insts.len()
    }

    fn look(&mut self, item: &'a Item, behind: bool, neg: bool) {
        let slot = self.pc();
        let max_len = item_max_len(item, self.doc, 0).unwrap_or(u32::MAX as usize) as u32;
        self.insts.push(Inst::Look { pc: 0, behind, neg, max_len });
        self.pending.push((slot, item, behind, neg, max_len));
    }

    /// A sticky error for the instruction stream (deduplicated per rule).
    fn err(&mut self, e: Error) -> u32 {
        if let Some(i) = self.errors.iter().position(|x| same_error(x, &e)) {
            return i as u32;
        }
        self.errors.push(e);
        (self.errors.len() - 1) as u32
    }

    fn scratch_slot(&mut self) -> u32 {
        let s = self.scratch;
        self.scratch += 1;
        s
    }

    /// The inclusive ranges a `Set` matches when every member is a
    /// single-char consumer (a literal char, a range, a class
    /// primitive, a nested set, an alias to one of those): `None` when
    /// any member could capture, consume more than one char, match zero
    /// width or is not statically a char matcher — the ordered Split
    /// chain then stays.
    fn char_set_ranges(&self, entries: &[Item], depth: usize) -> Option<Vec<(char, char)>> {
        if depth > MAX_ALIAS_DEPTH {
            return None;
        }
        let mut rs = Vec::new();
        for e in entries {
            match e {
                Item::Str(s) => {
                    let mut it = s.chars();
                    let c = it.next()?;
                    if it.next().is_some() {
                        return None;
                    }
                    rs.push((c, c));
                }
                Item::Range(lo, hi) => rs.push((*lo, *hi)),
                Item::Prim(p) => {
                    let r = prim_ranges(*p);
                    if r.is_empty() {
                        return None;
                    }
                    rs.extend(r);
                }
                Item::Set(inner) => rs.extend(self.char_set_ranges(inner, depth + 1)?),
                Item::Alias { map, name } => {
                    let resolved = self.resolve(map.as_deref(), name).ok()?;
                    rs.extend(self.char_set_ranges(std::slice::from_ref(&resolved), depth + 1)?);
                }
                _ => return None,
            }
        }
        Some(normalize_ranges(rs))
    }

    /// `Matcher#match_item` as code: the same case analysis, the same
    /// alternative order. Unresolvable aliases and function items in
    /// match position compile to `Err` (the interpreter recorded the
    /// error and failed the match when the item was REACHED).
    fn item(&mut self, item: &Item, depth: usize) {
        if depth > MAX_ALIAS_DEPTH {
            let e = self.err(Error::MapLogic("alias expansion too deep".into()));
            self.insts.push(Inst::Err(e));
            return;
        }
        match item {
            Item::None => {}
            Item::Str(s) => {
                let n = s.chars().count();
                if n == 1 {
                    self.insts.push(Inst::Char(s.chars().next().unwrap()));
                } else if n >= 2 {
                    let start = self.runs.len() as u32;
                    self.runs.extend(s.chars());
                    self.insts.push(Inst::Chars { start, len: n as u32 });
                }
            }
            Item::Prim(prim) => self.insts.push(match prim {
                Prim::Boundary
                | Prim::NonWordBoundary
                | Prim::LineStart
                | Prim::LineEnd => Inst::Assert(*prim),
                // The `none` primitive is zero-width in Ruby's table
                // but the interpreter's char-class branch never matched
                // it (matches_char → false) — a rule that never fires.
                Prim::None_ => Inst::Fail,
                other => Inst::Class(*other),
            }),
            Item::Func(_) => {
                let e = self.err(Error::MapLogic("function item in match position".into()));
                self.insts.push(Inst::Err(e))
            }
            Item::Alias { map, name } => match self.resolve(map.as_deref(), name) {
                Ok(resolved) => self.item(&resolved, depth + 1),
                Err(e) => {
                    let e = self.err(e);
                    self.insts.push(Inst::Err(e))
                }
            },
            Item::CaptureGroup { id, inner } => {
                self.insts.push(Inst::Open(*id));
                self.item(inner, depth);
                self.insts.push(Inst::Close(*id));
            }
            Item::CaptureRef(n) => self.insts.push(Inst::Ref(*n)),
            Item::Maybe(inner) => {
                // Greedy: the inner first, the empty branch second.
                let split = self.pc();
                self.insts.push(Inst::Split(0, 0));
                self.item(inner, depth);
                let after = self.pc() as u32;
                self.insts[split] = Inst::Split(split as u32 + 1, after);
            }
            Item::Some(inner) => {
                //   Mark(s)                 ; entry position
                // L1: Mark(t)               ; iteration start
                //    Split(L2, L4)          ; greedy: body first
                // L2: <inner>
                //    Moved(t)               ; a zero-width iteration fails
                //    Jmp L1
                // L4: Moved(s)               ; needs >= 1 iteration
                let s = self.scratch_slot();
                let t = self.scratch_slot();
                self.insts.push(Inst::Mark(s));
                let l1 = self.pc() as u32;
                self.insts.push(Inst::Mark(t));
                let split = self.pc();
                self.insts.push(Inst::Split(0, 0));
                self.item(inner, depth);
                self.insts.push(Inst::Moved(t));
                self.insts.push(Inst::Jmp(l1));
                let l4 = self.pc() as u32;
                self.insts.push(Inst::Moved(s));
                self.insts[split] = Inst::Split(split as u32 + 1, l4);
            }
            Item::Range(lo, hi) => self.insts.push(Inst::Range(*lo, *hi)),
            Item::Set(entries) => {
                // A set whose members are all single-char consumers
                // (literals, ranges, class primitives, nested sets)
                // collapses to one range-set instruction: `any("…")`
                // over the 70k-char `unicode_hangul` alias is ONE
                // instruction instead of a 70k-entry Split chain (whose
                // per-consumer analysis walks went quadratic, and whose
                // VM backtracking was combinatorial).
                if let Some(rs) = self.char_set_ranges(entries, depth + 1) {
                    let start = self.sets.len() as u32;
                    self.sets.extend(rs.iter().copied());
                    self.insts.push(Inst::CharSet {
                        start,
                        len: rs.len() as u32,
                    });
                    return;
                }
                // Ordered choice: Split(e1, n1); e1: <e1>; Jmp end;
                // n1: Split(e2, n2); ... nN: Fail; end:
                let mut jumps = Vec::with_capacity(entries.len());
                for entry in entries {
                    let split = self.pc();
                    self.insts.push(Inst::Split(0, 0));
                    self.item(entry, depth);
                    let jmp = self.pc();
                    self.insts.push(Inst::Jmp(0));
                    jumps.push((split, jmp));
                }
                let fail = self.pc() as u32;
                self.insts.push(Inst::Fail);
                let end = self.insts.len() as u32;
                for (i, (split, jmp)) in jumps.iter().enumerate() {
                    let next = match jumps.get(i + 1) {
                        Some((next_split, _)) => *next_split as u32,
                        None => fail,
                    };
                    self.insts[*split] = Inst::Split(*split as u32 + 1, next);
                    self.insts[*jmp] = Inst::Jmp(end);
                }
            }
            Item::Concat(parts) => {
                for part in parts {
                    self.item(part, depth);
                }
            }
        }
    }

    /// `Matcher#resolve_alias`: stdlib primitives first for bare names
    /// (kept as Prims), then qualified dep maps, then the local
    /// (import-merged) alias table.
    fn resolve(&self, map: Option<&str>, name: &str) -> Result<Item> {
        if map.is_none() {
            if let Some(prim) = Prim::from_name(name) {
                return Ok(Item::Prim(prim));
            }
        }
        match map {
            Some(alias) => {
                let doc = self
                    .doc
                    .dep_aliases
                    .get(alias)
                    .ok_or_else(|| Error::MapLogic(format!("dep alias {alias:?} not found")))?;
                doc.lookup_alias(name).ok_or_else(|| {
                    Error::MapLogic(format!("alias {name:?} of dep {alias:?} not found"))
                })
            }
            None => self
                .doc
                .lookup_alias(name)
                .ok_or_else(|| Error::MapLogic(format!("alias {name:?} not found in {}", self.doc.name))),
        }
    }
}

/// Upper bound on an item's match length — the lookbehind start bound.
/// `None` = unbounded (`some`, a backreference): the interpreter's full
/// scan over every start.
fn item_max_len(item: &Item, doc: &Document, depth: usize) -> Option<usize> {
    if depth > MAX_ALIAS_DEPTH {
        return None;
    }
    Some(match item {
        Item::Str(s) => s.chars().count(),
        Item::None | Item::Func(_) => 0,
        Item::Prim(prim) => {
            if matches!(
                prim,
                Prim::Boundary
                    | Prim::NonWordBoundary
                    | Prim::LineStart
                    | Prim::LineEnd
                    | Prim::None_
            ) {
                0
            } else {
                1
            }
        }
        Item::Alias { map, name } => {
            let resolved = match resolve_ref(doc, map.as_deref(), name) {
                Ok(Some(r)) => r,
                _ => return None,
            };
            item_max_len(resolved, doc, depth + 1)?
        }
        Item::CaptureGroup { inner, .. } | Item::Maybe(inner) => item_max_len(inner, doc, depth)?,
        Item::Some(_) | Item::CaptureRef(_) => return None,
        Item::Range(_, _) => 1,
        Item::Set(entries) => {
            let mut m = 0;
            for e in entries {
                m = m.max(item_max_len(e, doc, depth)?);
            }
            m
        }
        Item::Concat(parts) => {
            let mut sum = 0;
            for p in parts {
                sum += item_max_len(p, doc, depth)?;
            }
            sum
        }
    })
}

/// Borrowing alias lookup (the `lookup_alias` precedence without the
/// clone): own aliases, then the first import declaring the name.
fn resolve_ref<'d>(doc: &'d Document, map: Option<&str>, name: &str) -> Result<Option<&'d Item>> {
    match map {
        Some(alias) => {
            let dep = doc
                .dep_aliases
                .get(alias)
                .ok_or_else(|| Error::MapLogic(format!("dep alias {alias:?} not found")))?;
            Ok(dep.lookup_alias_ref(name))
        }
        None => Ok(doc.lookup_alias_ref(name)),
    }
}

/// `Matcher#build_replacement` + `decode_replacement`, resolved once.
/// `build_item`'s raises are kept as `Err` and surface only when the
/// rule matches (the interpreter built the replacement after a match).
fn same_error(a: &Error, b: &Error) -> bool {
    format!("{a:?}") == format!("{b:?}")
}

fn compile_replacement(to: &SubTo, doc: &Document) -> Result<Replacement> {
    Ok(match to {
        SubTo::Upcase => Replacement::Upcase,
        SubTo::Downcase => Replacement::Downcase,
        SubTo::TitleCase => Replacement::TitleCase,
        SubTo::Reverse => Replacement::Reverse,
        SubTo::Strip => Replacement::Strip,
        SubTo::Swapcase => Replacement::Swapcase,
        SubTo::Item(item) => {
            let tree = build_replacement_tree(item, doc, 0)?;
            if tree.iter().any(|t| matches!(t, TreeToken::Alt(_))) {
                Replacement::Tree(tree)
            } else {
                // no alternatives: the concatenation is exactly the
                // collapsed build, decoded once
                let built: String = tree
                    .into_iter()
                    .map(|t| match t {
                        TreeToken::Raw(s) => s,
                        TreeToken::Alt(_) => unreachable!(),
                    })
                    .collect();
                Replacement::Segs(decode_segments(&built))
            }
        }
    })
}

/// `build_item(to, :str)` with the alternatives kept: `Any#nth_string`
/// recursion points (Any, Group/Concat, Capture, Repeat/Maybe/Some)
/// become `Alt`/sequence nodes; everything else is the plain string build
/// (`first_string` — aliases, primitives, capture refs, ranges' first
/// char... except that a bare range enumerates its chars like Ruby's
/// `any("a".."z")` does).
fn build_replacement_tree(item: &Item, doc: &Document, depth: usize) -> Result<Vec<TreeToken>> {
    if depth > MAX_ALIAS_DEPTH {
        return Err(Error::MapLogic("alias expansion too deep".into()));
    }
    match item {
        Item::Set(entries) => {
            // `Any#nth_string`: the empty set has no alternative to pick
            // (first_string of an empty any is the empty string)
            if entries.is_empty() {
                return Ok(vec![TreeToken::Raw(String::new())]);
            }
            let mut alts = Vec::with_capacity(entries.len());
            for e in entries {
                alts.push(build_replacement_tree(e, doc, depth + 1)?);
            }
            Ok(vec![TreeToken::Alt(alts)])
        }
        Item::Range(lo, hi) => {
            // any("a".."z"): `data` is the range mapped to its chars
            let mut alts = Vec::new();
            for u in *lo as u32..=*hi as u32 {
                if let Some(c) = char::from_u32(u) {
                    alts.push(vec![TreeToken::Raw(c.to_string())]);
                }
            }
            Ok(vec![TreeToken::Alt(alts)])
        }
        Item::Concat(parts) => {
            let mut out = Vec::new();
            for p in parts {
                out.extend(build_replacement_tree(p, doc, depth)?);
            }
            Ok(out)
        }
        Item::CaptureGroup { inner, .. } => build_replacement_tree(inner, doc, depth + 1),
        // Repeat/Maybe/Some#nth_string is data.nth_string — the suffix
        // never reaches a `to` string
        Item::Maybe(inner) | Item::Some(inner) => build_replacement_tree(inner, doc, depth + 1),
        other => Ok(vec![TreeToken::Raw(build_replacement(other, doc, depth)?)]),
    }
}

/// Render a replacement tree with the current choice selection into the
/// raw gsub replacement string.
fn render_tree(tokens: &[TreeToken], choices: &mut Choices, out: &mut String) {
    for t in tokens {
        match t {
            TreeToken::Raw(s) => out.push_str(s),
            TreeToken::Alt(alts) if alts.is_empty() => {}
            TreeToken::Alt(alts) => {
                let idx = choices.pick(alts.len());
                if let Some(alt) = alts.get(idx) {
                    render_tree(alt, choices, out);
                }
            }
        }
    }
}

/// build_item(to, :str) — the replacement-string build with the Ruby
/// quirks (Maybe/Some/CaptureGroup literal suffixes, `\N` kept verbatim
/// for the gsub decode).
fn build_replacement(item: &Item, doc: &Document, depth: usize) -> Result<String> {
    if depth > MAX_ALIAS_DEPTH {
        return Err(Error::MapLogic("alias expansion too deep".into()));
    }
    match item {
        Item::Str(s) => Ok(s.clone()),
        Item::None => Ok(String::new()),
        Item::Concat(parts) => {
            let mut out = String::new();
            for p in parts {
                out.push_str(&build_replacement(p, doc, depth)?);
            }
            Ok(out)
        }
        Item::CaptureRef(n) => Ok(format!("\\{n}")),
        Item::Maybe(inner) => Ok(format!("{}?", build_replacement(inner, doc, depth)?)),
        Item::Some(inner) => Ok(format!("{}+", build_replacement(inner, doc, depth)?)),
        Item::CaptureGroup { inner, .. } => {
            Ok(format!("({})", build_replacement(inner, doc, depth)?))
        }
        Item::Prim(prim) => match prim {
            Prim::None_ => Ok(String::new()),
            Prim::Space => Ok(" ".to_string()),
            other => Err(Error::MapLogic(format!(
                "can't use {} in a string context",
                other.name()
            ))),
        },
        Item::Alias { map, name } => {
            if map.is_none() {
                if let Some(prim) = Prim::from_name(name) {
                    return build_replacement(&Item::Prim(prim), doc, depth);
                }
            }
            match resolve_ref(doc, map.as_deref(), name)? {
                Some(resolved) => build_replacement(resolved, doc, depth + 1),
                None => Err(Error::MapLogic(format!("alias {name:?} not found"))),
            }
        }
        Item::Set(_) | Item::Range(_, _) => {
            Err(Error::MapLogic("can't use Any in a string context".into()))
        }
        Item::Func(_) => Err(Error::MapLogic(
            "function item in replacement position".into(),
        )),
    }
}

/// `decode_replacement`'s escape reading, frozen into segments: \1..\9
/// group refs, \0 and \& the whole match, \\ a literal backslash,
/// unknown escapes drop the backslash.
fn decode_segments(built: &str) -> Vec<RepSeg> {
    let mut segs: Vec<RepSeg> = Vec::new();
    let mut lit = String::new();
    let mut chars = built.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            lit.push(c);
            continue;
        }
        match chars.next() {
            Some(next) => match next {
                '0' => {
                    flush_lit(&mut segs, &mut lit);
                    segs.push(RepSeg::Whole);
                }
                '1'..='9' => {
                    flush_lit(&mut segs, &mut lit);
                    segs.push(RepSeg::Group(next.to_digit(10).unwrap() as usize));
                }
                '\\' => lit.push('\\'),
                '&' => {
                    flush_lit(&mut segs, &mut lit);
                    segs.push(RepSeg::Whole);
                }
                _ => lit.push(next),
            },
            None => lit.push(c),
        }
    }
    flush_lit(&mut segs, &mut lit);
    segs
}

fn flush_lit(segs: &mut Vec<RepSeg>, lit: &mut String) {
    if !lit.is_empty() {
        segs.push(RepSeg::Lit(std::mem::take(lit)));
    }
}

/// A zero-width walk over the compiled program: from the start
/// instructions through zero-width instructions and both arms of every
/// `Split`, stopping at the first consumer (recorded in `consumers`).
struct ZwWalk {
    ranges: Vec<(char, char)>,
    /// Instruction indexes of the first consumers reached.
    consumers: Vec<u32>,
    match_paths: u32,
    match_ls: u32,
    match_le: u32,
    /// A `Ref` or `Err` is reachable without consuming: no prefilter.
    opaque: bool,
}

fn zw_walk(insts: &[Inst], runs: &[char], sets: &[(char, char)], starts: &[(u32, u8)]) -> ZwWalk {
    const LS: u8 = 1;
    const LE: u8 = 2;
    let mut w = ZwWalk {
        ranges: Vec::new(),
        consumers: Vec::new(),
        match_paths: 0,
        match_ls: 0,
        match_le: 0,
        opaque: false,
    };
    let mut visited = vec![0u8; insts.len()];
    let mut work: Vec<(u32, u8)> = starts.to_vec();
    while let Some((pc, anchor)) = work.pop() {
        let Some(inst) = insts.get(pc as usize) else { continue };
        let bit = 1u8 << anchor;
        if visited[pc as usize] & bit != 0 {
            continue;
        }
        visited[pc as usize] |= bit;
        let next = pc + 1;
        match inst {
            Inst::Char(c) => {
                w.ranges.push((*c, *c));
                w.consumers.push(pc);
            }
            Inst::Chars { start, .. } => {
                w.ranges.push((runs[*start as usize], runs[*start as usize]));
                w.consumers.push(pc);
            }
            Inst::Range(lo, hi) => {
                w.ranges.push((*lo, *hi));
                w.consumers.push(pc);
            }
            Inst::CharSet { start, len } => {
                w.ranges
                    .extend_from_slice(&sets[*start as usize..(*start + *len) as usize]);
                w.consumers.push(pc);
            }
            Inst::Class(p) => {
                w.ranges.extend(prim_ranges(*p));
                w.consumers.push(pc);
            }
            Inst::Assert(p) => {
                let a = match p {
                    Prim::LineStart => anchor | LS,
                    Prim::LineEnd => anchor | LE,
                    _ => anchor,
                };
                work.push((next, a));
            }
            Inst::Open(_)
            | Inst::Close(_)
            | Inst::Mark(_)
            | Inst::Moved(_)
            | Inst::Look { .. } => work.push((next, anchor)),
            Inst::Split(a, b) => {
                work.push((*a, anchor));
                work.push((*b, anchor));
            }
            Inst::Jmp(a) => work.push((*a, anchor)),
            Inst::Fail => {}
            Inst::Match => {
                w.match_paths += 1;
                if anchor == LS {
                    w.match_ls += 1;
                }
                if anchor == LE {
                    w.match_le += 1;
                }
            }
            Inst::Ref(_) | Inst::Err(_) => w.opaque = true,
        }
        if w.opaque {
            break;
        }
    }
    w
}

/// First-consumed-char analysis over the compiled program: a forward
/// walk from the entry through zero-width instructions and both arms of
/// every `Split`, stopping at the first consumer. A `Match`, `Ref` or
/// `Err` reached first makes the rule unprefilterable — except a `Match`
/// reachable only after a `line_start`/`line_end` assertion, which is a
/// candidate filter of its own (the anchor variants).
fn first_chars(insts: &[Inst], runs: &[char], sets: &[(char, char)]) -> FirstChars {
    let w = zw_walk(insts, runs, sets, &[(0, 0)]);
    if w.opaque {
        return FirstChars::Any;
    }
    if w.match_paths > 0 {
        // Only a Match path reachable exclusively through an anchor can
        // be narrowed; an unanchored empty match means Any.
        if w.match_ls == w.match_paths {
            return FirstChars::LineStart;
        }
        if w.match_le == w.match_paths {
            return FirstChars::LineEnd;
        }
        return FirstChars::Any;
    }
    FirstChars::Ranges(normalize_ranges(w.ranges).into_boxed_slice())
}

/// Second-consumed-char analysis: the set of chars that can follow a
/// matched first char — a necessary condition for a candidate position,
/// when every path to a match consumes a second char. `None` when a match
/// can end after the first char, a `Ref`/`Err` is reachable after it, or
/// the rule is already unprefilterable at the first char.
fn second_chars(insts: &[Inst], runs: &[char], sets: &[(char, char)]) -> Option<FirstChars> {
    let w0 = zw_walk(insts, runs, sets, &[(0, 0)]);
    if w0.opaque || w0.match_paths > 0 || w0.consumers.is_empty() {
        return None;
    }
    let mut ranges: Vec<(char, char)> = Vec::new();
    for &pc in &w0.consumers {
        match &insts[pc as usize] {
            Inst::Chars { start, len } if *len >= 2 => {
                // the second match char is the next char of the literal run
                let c = runs[*start as usize + 1];
                ranges.push((c, c));
            }
            _ => {
                // after consuming the first char, the continuation must
                // consume a second one (no empty match, no opaque step)
                let w = zw_walk(insts, runs, sets, &[(pc + 1, 0)]);
                if w.opaque || w.match_paths > 0 {
                    return None;
                }
                ranges.extend(w.ranges);
            }
        }
    }
    if ranges.is_empty() {
        return None;
    }
    Some(FirstChars::Ranges(normalize_ranges(ranges).into_boxed_slice()))
}

/// The literal chars every match consumes first, in text order: a linear
/// walk from the entry through the instructions that consume nothing
/// (assertions, lookarounds, capture delimiters) up to the first branch,
/// class, range, backreference, sticky error or accept. The walk never
/// crosses a `Split`, so the chars it collects sit on every accepting
/// path, consecutively in the text — a necessary condition for a match
/// that is checked against the block's literal presence before the pass
/// runs (`interpreter::Presence::admits`).
fn required_chars(insts: &[Inst], runs: &[char]) -> Vec<char> {
    let mut out = Vec::new();
    for inst in insts {
        match inst {
            Inst::Char(c) => out.push(*c),
            Inst::Chars { start, len } => {
                let from = *start as usize;
                out.extend(&runs[from..from + *len as usize]);
            }
            Inst::Assert(_) | Inst::Look { .. } | Inst::Open(_) | Inst::Close(_) => {}
            _ => break,
        }
    }
    out
}

/// The chars the `to` side can introduce into the text: every literal of
/// the replacement (all `any(...)` alternatives included); capture and
/// whole-match references only copy chars already in the text. `None`
/// for a case transform, whose output chars are not enumerable here.
fn output_chars(replacement: std::result::Result<&Replacement, &Box<Error>>) -> Option<Vec<char>> {
    let mut out = Vec::new();
    match replacement {
        Err(_) => {}
        Ok(Replacement::Reverse | Replacement::Strip) => {}
        Ok(Replacement::Upcase
        | Replacement::Downcase
        | Replacement::TitleCase
        | Replacement::Swapcase) => return None,
        Ok(Replacement::Segs(segs)) => {
            for seg in segs {
                if let RepSeg::Lit(s) = seg {
                    out.extend(s.chars());
                }
            }
        }
        Ok(Replacement::Tree(tokens)) => collect_tree_literals(tokens, &mut out),
    }
    Some(out)
}

fn collect_tree_literals(tokens: &[TreeToken], out: &mut Vec<char>) {
    for t in tokens {
        match t {
            TreeToken::Raw(s) => out.extend(s.chars()),
            TreeToken::Alt(alts) => {
                for alt in alts {
                    collect_tree_literals(alt, out);
                }
            }
        }
    }
}

fn ch(u: u32) -> char {
    char::from_u32(u).unwrap_or(char::MAX)
}

/// Sort and merge overlapping / adjacent inclusive ranges.
fn normalize_ranges(mut rs: Vec<(char, char)>) -> Vec<(char, char)> {
    rs.sort();
    let mut out: Vec<(char, char)> = Vec::with_capacity(rs.len());
    for (lo, hi) in rs {
        match out.last_mut() {
            Some((_, phi)) if lo as u32 <= *phi as u32 + 1 => {
                if hi > *phi {
                    *phi = hi;
                }
            }
            _ => out.push((lo, hi)),
        }
    }
    out
}

/// Complement over the char space (the Not* primitives).
fn complement(rs: Vec<(char, char)>) -> Vec<(char, char)> {
    let rs = normalize_ranges(rs);
    let mut out = Vec::new();
    let mut next = 0u32;
    for (lo, hi) in rs {
        if (lo as u32) > next {
            out.push((ch(next), ch(lo as u32 - 1)));
        }
        next = (hi as u32).saturating_add(1);
    }
    if next <= char::MAX as u32 {
        out.push((ch(next), char::MAX));
    }
    out
}

fn prim_ranges(prim: Prim) -> Vec<(char, char)> {
    match prim {
        Prim::Space => vec![(' ', ' ')],
        Prim::AnyCharacter => complement(vec![('\n', '\n')]),
        Prim::Word => vec![('0', '9'), ('A', 'Z'), ('_', '_'), ('a', 'z')],
        Prim::NotWord => complement(vec![('0', '9'), ('A', 'Z'), ('_', '_'), ('a', 'z')]),
        Prim::Alpha => vec![('A', 'Z'), ('a', 'z')],
        Prim::NotAlpha => complement(vec![('A', 'Z'), ('a', 'z')]),
        Prim::Digit => vec![('0', '9')],
        Prim::NotDigit => complement(vec![('0', '9')]),
        // Zero-width / never-matching primitives are never a Class.
        _ => vec![],
    }
}

// ----------------------------------------------------------------------
// The VM
// ----------------------------------------------------------------------

/// A backtracking frame. `Choice` is a pending alternative (resume
/// pc/position); `Guard` is a capture-group restore point — popping it
/// undoes the slot writes since the group opened and keeps unwinding.
#[derive(Clone, Copy)]
enum Frame {
    Choice(u32, usize),
    Guard(usize),
}

/// Reusable match state: the capture slots, the `some` scratch slots,
/// the choice stack and the undo log. Every buffer is cleared (capacity
/// kept) per attempt — the match path never allocates.
pub(crate) struct Vm {
    groups: Vec<Option<(usize, usize)>>,
    scratch: Vec<usize>,
    frames: Vec<Frame>,
    undo: Vec<(usize, Option<(usize, usize)>)>,
    /// `transliterate_each` state: off (the first alternative, as
    /// always), counting the alternatives met per pass, or applying a
    /// selection vector.
    pub(crate) choices: Choices,
    /// Per-pass rendered replacements for the rules whose `to` carries
    /// alternatives (the replacement is built once per rule per pass, as
    /// Ruby's gsub replacement string is).
    materialized: Vec<(*const CompiledRule, Vec<RepSeg>)>,
}

/// The `Any#nth_string` selection state (`$select_nth_string` + the
/// Fiber-driven `choices` in Ruby's `Interpreter#call(each: true)`).
#[derive(Debug, Clone)]
pub(crate) enum Choices {
    Off,
    /// The first run: record how many alternatives each `any` offers
    /// (index 0 selected everywhere).
    Counting(Vec<usize>),
    /// A later run: the cartesian-product member to apply, consumed in
    /// execution order.
    Selecting { sel: Vec<usize>, cursor: usize },
}

impl Choices {
    #[inline]
    fn pick(&mut self, n: usize) -> usize {
        match self {
            Choices::Off => 0,
            Choices::Counting(counts) => {
                counts.push(n);
                0
            }
            Choices::Selecting { sel, cursor } => {
                let i = sel.get(*cursor).copied().unwrap_or(0);
                *cursor += 1;
                i.min(n.saturating_sub(1))
            }
        }
    }
}

impl Vm {
    pub(crate) fn new() -> Vm {
        Vm {
            groups: Vec::new(),
            scratch: Vec::new(),
            frames: Vec::new(),
            undo: Vec::new(),
            choices: Choices::Off,
            materialized: Vec::new(),
        }
    }

    /// `transliterate_each`: start the counting run.
    pub(crate) fn begin_counting(&mut self) {
        self.choices = Choices::Counting(Vec::new());
    }

    /// The counts recorded by the counting run.
    pub(crate) fn take_counts(&mut self) -> Vec<usize> {
        match std::mem::replace(&mut self.choices, Choices::Off) {
            Choices::Counting(counts) => counts,
            _ => Vec::new(),
        }
    }

    /// `transliterate_each`: apply one member of the product.
    pub(crate) fn begin_selecting(&mut self, sel: &[usize]) {
        self.choices = Choices::Selecting {
            sel: sel.to_vec(),
            cursor: 0,
        };
    }

    pub(crate) fn is_enumerating(&self) -> bool {
        !matches!(self.choices, Choices::Off)
    }

    /// Render the rule's replacement for this pass (a no-op unless the
    /// `to` side carries alternatives). A build error is left to `emit`,
    /// which raises it only once a match is found — as the interpreter
    /// does.
    pub(crate) fn materialize(&mut self, rule: &CompiledRule) {
        if let Ok(Replacement::Tree(tokens)) = rule.replacement.as_ref() {
            let mut raw = String::new();
            render_tree(tokens, &mut self.choices, &mut raw);
            let segs = decode_segments(&raw);
            self.materialized.push((rule as *const CompiledRule, segs));
        }
    }

    /// Drop the previous pass's rendered replacements.
    pub(crate) fn reset_pass(&mut self) {
        self.materialized.clear();
    }

    fn materialized_segs(&self, rule: &CompiledRule) -> Option<&[RepSeg]> {
        let key = rule as *const CompiledRule;
        self.materialized
            .iter()
            .rev()
            .find(|(k, _)| *k == key)
            .map(|(_, segs)| segs.as_slice())
    }

    /// `Matcher#match_rule`: match `rule` at `pos`; `Some(end)` on a
    /// hit (the capture slots hold the match's groups for `emit`).
    pub(crate) fn run_rule(
        &mut self,
        chars: &[char],
        rule: &CompiledRule,
        pos: usize,
    ) -> Result<Option<usize>> {
        self.groups.clear();
        self.groups.resize(rule.slots as usize, None);
        if self.scratch.len() < rule.scratch as usize {
            self.scratch.resize(rule.scratch as usize, 0);
        }
        self.frames.clear();
        self.undo.clear();
        self.run(chars, rule, 0, pos, None)
    }

    /// Emit the rule's replacement for the match `[pos, end)` into
    /// `out` (build_item's raise surfaces here, after the match).
    pub(crate) fn emit(
        &self,
        chars: &[char],
        rule: &CompiledRule,
        pos: usize,
        end: usize,
        out: &mut Vec<char>,
    ) -> Result<()> {
        let rep = rule.replacement.as_ref().map_err(|e| (**e).clone())?;
        match rep {
            Replacement::Upcase => out.extend(chars[pos..end].iter().collect::<String>().to_uppercase().chars()),
            Replacement::Downcase => out.extend(chars[pos..end].iter().collect::<String>().to_lowercase().chars()),
            Replacement::TitleCase => {
                let s: String = chars[pos..end].iter().collect();
                out.extend(title_case(s, " ").chars());
            }
            Replacement::Reverse => out.extend(chars[pos..end].iter().rev()),
            Replacement::Strip => {
                let s: String = chars[pos..end].iter().collect();
                out.extend(s.trim_matches(|c| ruby_strip_set(c)).chars());
            }
            Replacement::Swapcase => {
                let s: String = chars[pos..end].iter().collect();
                out.extend(swapcase(s).chars());
            }
            Replacement::Segs(segs) => {
                Self::emit_segs(self.groups.as_slice(), segs, chars, pos, end, out)
            }
            Replacement::Tree(_) => match self.materialized_segs(rule) {
                Some(segs) => Self::emit_segs(self.groups.as_slice(), segs, chars, pos, end, out),
                None => {
                    // not materialized for this pass (enumeration off and
                    // the rule reached emit through a path that did not
                    // render it): the first alternative, as `first_string`
                    let mut raw = String::new();
                    let mut choices = Choices::Off;
                    if let Ok(Replacement::Tree(tokens)) = rule.replacement.as_ref() {
                        render_tree(tokens, &mut choices, &mut raw);
                    }
                    let segs = decode_segments(&raw);
                    Self::emit_segs(self.groups.as_slice(), &segs, chars, pos, end, out);
                }
            },
        }
        Ok(())
    }

    fn emit_segs(
        groups: &[Option<(usize, usize)>],
        segs: &[RepSeg],
        chars: &[char],
        pos: usize,
        end: usize,
        out: &mut Vec<char>,
    ) {
        for seg in segs {
            match seg {
                RepSeg::Lit(s) => out.extend(s.chars()),
                RepSeg::Group(n) => {
                    if let Some(Some((gs, ge))) = groups.get(*n) {
                        out.extend(&chars[*gs..*ge]);
                    }
                }
                RepSeg::Whole => out.extend(&chars[pos..end]),
            }
        }
    }

    /// Run `insts` from `pc` at `pos` until `Match` (checking the
    /// right anchor for lookbehinds) or exhaustion. On success the
    /// frames pushed by this run are discarded (the path is committed)
    /// and the undo log is kept — captures made on the accepted path
    /// persist. On failure the undo log is rewound to the entry mark.
    fn run(
        &mut self,
        chars: &[char],
        rule: &CompiledRule,
        mut pc: u32,
        mut pos: usize,
        anchor: Option<usize>,
    ) -> Result<Option<usize>> {
        let insts = &rule.insts[..];
        let frames_base = self.frames.len();
        let undo_base = self.undo.len();
        let len = chars.len();
        loop {
            let ok = match &insts[pc as usize] {
                Inst::Char(c) => {
                    if pos < len && chars[pos] == *c {
                        pos += 1;
                        true
                    } else {
                        false
                    }
                }
                Inst::Chars { start, len: n } => {
                    let run = &rule.runs[*start as usize..*start as usize + *n as usize];
                    if pos + *n as usize <= len && chars[pos..pos + *n as usize] == run[..] {
                        pos += *n as usize;
                        true
                    } else {
                        false
                    }
                }
                Inst::Class(p) => {
                    if pos < len && p.matches_char(chars[pos]) == Some(true) {
                        pos += 1;
                        true
                    } else {
                        false
                    }
                }
                Inst::CharSet { start, len: n } => {
                    let rs = &rule.sets[*start as usize..*start as usize + *n as usize];
                    if pos < len {
                        // The ranges are sorted and disjoint: binary
                        // search (the posix set is 601 ranges).
                        let c = chars[pos];
                        let i = rs.partition_point(|&(lo, _)| lo <= c);
                        if i > 0 && c <= rs[i - 1].1 {
                            pos += 1;
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                Inst::Range(lo, hi) => {
                    if pos < len && *lo <= chars[pos] && chars[pos] <= *hi {
                        pos += 1;
                        true
                    } else {
                        false
                    }
                }
                Inst::Assert(p) => p.matches_zero_width(chars, pos) == Some(true),
                Inst::Split(a, b) => {
                    self.frames.push(Frame::Choice(*b, pos));
                    pc = *a;
                    continue;
                }
                Inst::Jmp(a) => {
                    pc = *a;
                    continue;
                }
                Inst::Open(id) => {
                    self.frames.push(Frame::Guard(self.undo.len()));
                    self.undo.push((*id, self.groups[*id]));
                    self.groups[*id] = Some((pos, pos));
                    true
                }
                Inst::Close(id) => {
                    self.undo.push((*id, self.groups[*id]));
                    if let Some((s, _)) = self.groups[*id] {
                        self.groups[*id] = Some((s, pos));
                    }
                    true
                }
                // Ruby \N with an unparticipated group fails to match —
                // including a ref beyond the rule's group count (a
                // reversed rule keeps its refs' numbers).
                Inst::Ref(n) => match self.groups.get(*n).copied().flatten() {
                    Some((s, e)) => {
                        let l = e - s;
                        if pos + l <= len && chars[pos..pos + l] == chars[s..e] {
                            pos += l;
                            true
                        } else {
                            false
                        }
                    }
                    None => false,
                },
                Inst::Look { pc: sub, behind, neg, max_len } => {
                    let hit = if *behind {
                        // Some k <= pos where the item ends exactly at
                        // pos; starts tried nearest-first as before.
                        let lo = if *max_len == u32::MAX {
                            0
                        } else {
                            pos.saturating_sub(*max_len as usize)
                        };
                        let mut hit = false;
                        for start in (lo..=pos).rev() {
                            if self.run(chars, rule, *sub, start, Some(pos))?.is_some() {
                                hit = true;
                                break;
                            }
                        }
                        hit
                    } else {
                        self.run(chars, rule, *sub, pos, None)?.is_some()
                    };
                    hit != *neg
                }
                Inst::Mark(s) => {
                    self.scratch[*s as usize] = pos;
                    true
                }
                Inst::Moved(s) => pos != self.scratch[*s as usize],
                Inst::Fail => false,
                Inst::Err(i) => return Err(rule.errors[*i as usize].clone()),
                Inst::Match => match anchor {
                    Some(a) if a != pos => false,
                    _ => {
                        self.frames.truncate(frames_base);
                        return Ok(Some(pos));
                    }
                },
            };
            if ok {
                pc += 1;
                continue;
            }
            // Backtrack: a Guard restores its group and keeps
            // unwinding; a Choice resumes its alternative.
            let mut resumed = false;
            while self.frames.len() > frames_base {
                match self.frames.pop() {
                    Some(Frame::Guard(n)) => self.undo_to(n),
                    Some(Frame::Choice(p, q)) => {
                        pc = p;
                        pos = q;
                        resumed = true;
                        break;
                    }
                    None => break,
                }
            }
            if !resumed {
                self.undo_to(undo_base);
                return Ok(None);
            }
        }
    }

    fn undo_to(&mut self, n: usize) {
        while self.undo.len() > n {
            let (slot, old) = self.undo.pop().unwrap();
            self.groups[slot] = old;
        }
    }
}

// ----------------------------------------------------------------------
// Parallel groups: the trie path and the megaregexp order
// ----------------------------------------------------------------------

/// A compiled parallel group for one language selection (`apply_parallel`).
pub(crate) struct ParallelPlan {
    /// The `parallel_replace_tree` path when every rule is
    /// constraint-free and builds to plain strings.
    pub(crate) tree: Option<Trie>,
    /// The tree holds first-alternative strings only: when a rule's `to`
    /// carries `any(...)` alternatives, an enumerating run takes the
    /// ordered path instead.
    pub(crate) tree_has_alts: bool,
    /// The rules whose replacements are rendered per pass, in the order
    /// Ruby builds them: the group's own order under the tree path,
    /// `deterministic_sort_by_max_length` order otherwise.
    pub(crate) pass_rules: Vec<Rc<CompiledRule>>,
    /// The megaregexp path: `deterministic_sort_by_max_length` order
    /// over the applicable rules.
    order: Vec<Rc<CompiledRule>>,
    /// Ranks (indices into `order`) with an unknown first char —
    /// tried at every position.
    any: Vec<u32>,
    /// (first char, rank) pairs sorted by char then rank: a rule's
    /// bucket for a char is the contiguous run under that char.
    by_char: Vec<(char, u32)>,
}

impl ParallelPlan {
    /// The rules to try at a position, in `order` — merged by rank
    /// from the char's bucket and the unprefilterable set.
    pub(crate) fn candidates(&self, c: Option<char>) -> Candidates<'_> {
        let bucket = match c {
            Some(c) => {
                let start = self.by_char.partition_point(|(k, _)| *k < c);
                let end = self.by_char.partition_point(|(k, _)| *k <= c);
                &self.by_char[start..end]
            }
            None => &[],
        };
        Candidates { plan: self, any: &self.any, bucket, i: 0, j: 0 }
    }
}

pub(crate) struct Candidates<'a> {
    plan: &'a ParallelPlan,
    any: &'a [u32],
    bucket: &'a [(char, u32)],
    i: usize,
    j: usize,
}

impl<'a> Iterator for Candidates<'a> {
    type Item = &'a CompiledRule;

    fn next(&mut self) -> Option<&'a CompiledRule> {
        let rank = loop {
            match (self.any.get(self.i), self.bucket.get(self.j)) {
                (None, None) => return None,
                (Some(_), None) => {
                    let r = self.any[self.i];
                    self.i += 1;
                    break r;
                }
                (None, Some(_)) => {
                    let r = self.bucket[self.j].1;
                    self.j += 1;
                    break r;
                }
                (Some(a), Some(b)) => {
                    if *a <= b.1 {
                        let r = *a;
                        self.i += 1;
                        break r;
                    }
                    let r = b.1;
                    self.j += 1;
                    break r;
                }
            }
        };
        Some(&self.plan.order[rank as usize])
    }
}

/// `build_tree` + the deterministic sort, once per (group, language).
pub(crate) fn build_plan(doc: &Document, rules: &[Sub], language: Option<&str>) -> Result<ParallelPlan> {
    // Ruby: `next if i.reverse_run == true` — skipped rules join
    // neither array.
    let mut applicable: Vec<&Sub> = rules
        .iter()
        .filter(|rule| rule.reverse_run != Some(true))
        .collect();
    // W3 §5.2: guard-applicable beats unguarded on the same from. The
    // from-keys (a structural rendering) are only materialized when a
    // guarded rule is actually applicable.
    applicable.retain(|s| s.guard_applies(language));
    if applicable.iter().any(|s| !s.when.is_empty()) {
        let guarded_froms: BTreeSet<String> = applicable
            .iter()
            .filter(|s| !s.when.is_empty())
            .map(|s| s.from_key())
            .collect();
        applicable.retain(|s| !s.when.is_empty() || !guarded_froms.contains(&s.from_key()));
    }

    // The constraint-free tree path needs NO compiled rule:
    // `tree_scan` walks the trie directly. It falls to the ordered plan
    // only when a `to` side carries `any(...)` alternatives AND the
    // caller enumerates them — so compiling is deferred until then.
    // A 11k-rule `sub` table (the Hangul jamo decomposition) otherwise
    // compiled every rule on the first transliteration for nothing.
    let subs: Vec<&Sub> = applicable.clone();
    let mut tree = build_tree(&subs, doc)?;
    if let Some(trie) = tree.take() {
        if !applicable.iter().any(|s| to_has_alternatives(s, doc)) {
            return Ok(ParallelPlan {
                tree: Some(trie),
                tree_has_alts: false,
                pass_rules: Vec::new(),
                order: Vec::new(),
                any: Vec::new(),
                by_char: Vec::new(),
            });
        }
        tree = Some(trie);
    }

    // Ordered path: compile the applicable rules (a document memo, so a
    // rule the tree path above declined to compile pays once here).
    let live: Vec<(&Sub, Rc<CompiledRule>)> = applicable
        .iter()
        .map(|s| doc.compiled_rule(s).map(|c| (*s, c)))
        .collect::<Result<Vec<_>>>()?;
    let tree_has_alts = tree.is_some() && live.iter().any(|(_, c)| c.has_alternatives());
    if tree.is_some() && !tree_has_alts {
        let pass_rules: Vec<Rc<CompiledRule>> = live.iter().map(|(_, c)| c.clone()).collect();
        return Ok(ParallelPlan {
            tree: tree.take(),
            tree_has_alts: false,
            pass_rules,
            order: Vec::new(),
            any: Vec::new(),
            by_char: Vec::new(),
        });
    }
    let applicable = live;

    // deterministic_sort_by_max_length: -max_length * 100000 + idx.
    let mut idx: Vec<usize> = (0..applicable.len()).collect();
    idx.sort_by_key(|&i| (std::cmp::Reverse(applicable[i].1.max_length), i));
    let order: Vec<Rc<CompiledRule>> = idx.iter().map(|&i| applicable[i].1.clone()).collect();
    let mut any = Vec::new();
    let mut by_char: Vec<(char, u32)> = Vec::new();
    for (rank, c) in order.iter().enumerate() {
        match &c.first {
            FirstChars::Any | FirstChars::LineStart | FirstChars::LineEnd => any.push(rank as u32),
            FirstChars::Ranges(rs) => {
                // One bucket entry per char in the (small) range set. A
                // rule whose first set is huge (a bare `any_character`,
                // a Not* class) is rare and simply joins `any`.
                let span: u64 = rs
                    .iter()
                    .map(|(lo, hi)| (*hi as u64) - (*lo as u64) + 1)
                    .sum();
                if span > 512 {
                    any.push(rank as u32);
                    continue;
                }
                for (lo, hi) in rs.iter() {
                    for u in *lo as u32..=*hi as u32 {
                        by_char.push((ch(u), rank as u32));
                    }
                }
            }
        }
    }
    by_char.sort();
    // Ruby builds the group's replacements in its own order under the
    // tree path (`parallel_replace_compile_tree`), in the sorted order
    // under the megaregexp fallback.
    let pass_rules: Vec<Rc<CompiledRule>> = if tree_has_alts {
        applicable.iter().map(|(_, c)| c.clone()).collect()
    } else {
        order.clone()
    };
    Ok(ParallelPlan {
        tree,
        tree_has_alts,
        pass_rules,
        order,
        any,
        by_char,
    })
}

/// Whether a rule's `to` side carries `any(...)` alternatives — the
/// condition under which `compile_replacement` yields a
/// `Replacement::Tree` (`CompiledRule::has_alternatives`). Lets the
/// tree-path decision run before compiling any rule.
///
/// Conservative by construction: `true` where the compiler would build a
/// `Tree` (or may fail building — the caller then compiles and the real
/// flag decides), never `false` for an item the compiler turns into a
/// `Tree`. `Item::Alias` is NOT followed into `any()` here because
/// `build_replacement_tree` treats aliases as plain strings (a `Set`
/// behind an alias is a compile error there, not a `Tree`), so an alias
/// that resolves to a set falls through to the compile path.
fn to_has_alternatives(rule: &Sub, doc: &Document) -> bool {
    match &rule.to {
        SubTo::Item(item) => item_has_alternatives(item, doc, 0),
        _ => false,
    }
}

fn item_has_alternatives(item: &Item, doc: &Document, depth: usize) -> bool {
    if depth > MAX_ALIAS_DEPTH {
        return false;
    }
    match item {
        Item::Set(entries) => !entries.is_empty(),
        Item::Range(_, _) => true,
        Item::Concat(parts) => parts.iter().any(|p| item_has_alternatives(p, doc, depth)),
        Item::CaptureGroup { inner, .. } | Item::Maybe(inner) | Item::Some(inner) => {
            item_has_alternatives(inner, doc, depth + 1)
        }
        Item::Alias { map, name } => {
            if map.is_none() {
                if let Some(prim) = Prim::from_name(name) {
                    return item_has_alternatives(&Item::Prim(prim), doc, depth);
                }
            }
            match resolve_ref(doc, map.as_deref(), name) {
                // build_replacement_tree's fallback arm calls
                // build_replacement on an Alias (no Any recursion) -> Err.
                // A primitive alias is fine; anything else compiles to an
                // error, not a Tree.
                Ok(Some(Item::Prim(prim))) => {
                    item_has_alternatives(&Item::Prim(*prim), doc, depth + 1)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// The replacement attached to a trie terminal: a literal string, or a
/// `to` fn literal applied to the matched text (IS-1 v2 R10.1).
#[derive(Clone)]
enum TrieRepl {
    Str(Rc<str>),
    Fn(TrieFn),
}

/// The six `to` fn literals (R10.1), compact so the trie does not carry
/// a whole `SubTo::Item`.
#[derive(Clone, Copy)]
enum TrieFn {
    Upcase,
    Downcase,
    TitleCase,
    Reverse,
    Strip,
    Swapcase,
}

impl TrieFn {
    /// Apply the fn literal to the matched chars — the same semantics as
    /// `Replacement::*` in `Vm::emit`.
    fn apply(self, matched: &[char], out: &mut Vec<char>) {
        match self {
            TrieFn::Upcase => {
                out.extend(matched.iter().collect::<String>().to_uppercase().chars())
            }
            TrieFn::Downcase => {
                out.extend(matched.iter().collect::<String>().to_lowercase().chars())
            }
            TrieFn::TitleCase => {
                let s: String = matched.iter().collect();
                out.extend(title_case(s, " ").chars());
            }
            TrieFn::Reverse => out.extend(matched.iter().rev()),
            TrieFn::Strip => {
                let s: String = matched.iter().collect();
                out.extend(s.trim_matches(|c| ruby_strip_set(c)).chars());
            }
            TrieFn::Swapcase => {
                let s: String = matched.iter().collect();
                out.extend(swapcase(s).chars());
            }
        }
    }
}

/// `parallel_replace_tree` scan: greedy longest match at each position
/// (no end-of-string attempt — the trie cannot match empty).
pub(crate) fn tree_scan(trie: &Trie, chars: &[char], out: &mut Vec<char>) {
    let len = chars.len();
    let nodes = &trie.nodes;
    let mut i = 0usize;
    while i < len {
        let mut node = 0usize;
        let mut matched: Option<(usize, &TrieRepl)> = None;
        let mut j = 0usize;
        while i + j < len {
            let c = chars[i + j];
            let children = &nodes[node].children[..];
            match children.binary_search_by_key(&c, |(k, _)| *k) {
                Ok(idx) => {
                    node = children[idx].1 as usize;
                    if let Some(repl) = &nodes[node].replacement {
                        matched = Some((j + 1, repl));
                    }
                    j += 1;
                }
                Err(_) => break,
            }
        }
        match matched {
            Some((mlen, repl)) => {
                match repl {
                    TrieRepl::Str(s) => out.extend(s.chars()),
                    // R10.1: the fn literal applies to the matched chars.
                    TrieRepl::Fn(f) => f.apply(&chars[i..i + mlen], out),
                }
                i += mlen;
            }
            None => {
                out.push(chars[i]);
                i += 1;
            }
        }
    }
}

/// A char-trie node: sorted (char, child) edges, right-sized.
struct TrieNode {
    children: Box<[(char, u32)]>,
    replacement: Option<TrieRepl>,
}

pub(crate) struct Trie {
    nodes: Vec<TrieNode>,
}

/// `Stdlib.parallel_replace_compile_tree` parity: build the trie when
/// the group is tree-eligible (no constraints; every from builds via
/// build_item(:par) without raising; every to builds via
/// build_item(:parstr)). Duplicate from-strings: later rules overwrite
/// earlier terminals (hash assignment semantics).
///
/// The trie is built by inserting the rules in order (the BTreeMap
/// key-order the Ruby hash kind used produces the same trie: children
/// stay sorted and a repeated from overwrites its terminal). The plain
/// `sub "x" "y"` row — the shape of the 11k-rule Hangul jamo table —
/// touches neither an intermediate map nor an intermediate string copy.
fn build_tree(rules: &[&Sub], doc: &Document) -> Result<Option<Trie>> {
    // Growable edge lists during the build; right-sized below so the
    // retained trie carries no slack.
    let mut grow: Vec<(Vec<(char, u32)>, Option<TrieRepl>)> = vec![(Vec::new(), None)];
    // Terminals share one handle per distinct replacement string.
    let mut handles: HashMap<String, Rc<str>> = HashMap::new();
    fn handle_rc(s: &str, handles: &mut HashMap<String, Rc<str>>) -> Rc<str> {
        if let Some(rc) = handles.get(s) {
            return rc.clone();
        }
        let rc: Rc<str> = Rc::from(s);
        handles.insert(s.to_string(), rc.clone());
        rc
    }
    // Insert one key; an empty key is unreachable in the Ruby trie (the
    // scan only follows char edges) and skipped there too.
    fn insert(grow: &mut Vec<(Vec<(char, u32)>, Option<TrieRepl>)>, key: &str, repl: &TrieRepl) {
        if key.is_empty() {
            return;
        }
        let mut node = 0usize;
        for c in key.chars() {
            // A binary insert keeps the children sorted whatever the
            // rule order (the walk is sorted binary search).
            match grow[node].0.binary_search_by_key(&c, |(k, _)| *k) {
                Ok(idx) => node = grow[node].0[idx].1 as usize,
                Err(at) => {
                    let next = grow.len() as u32;
                    grow.push((Vec::new(), None));
                    grow[node].0.insert(at, (c, next));
                    node = next as usize;
                }
            }
        }
        grow[node].1 = Some(repl.clone());
    }
    for rule in rules {
        if rule.before.is_some()
            || rule.not_before.is_some()
            || rule.after.is_some()
            || rule.not_after.is_some()
        {
            return Ok(None);
        }
        let to: TrieRepl = match &rule.to {
            SubTo::Item(Item::Str(s)) => TrieRepl::Str(handle_rc(s, &mut handles)),
            SubTo::Item(item) => match build_par_str(item, doc) {
                Ok(s) => TrieRepl::Str(handle_rc(&s, &mut handles)),
                Err(_) => return Ok(None),
            },
            // R10.1: a `to` fn literal travels the trie as a callable
            // applied to the matched key; duplicate froms still resolve
            // last-declared-wins (later rules overwrite terminals).
            SubTo::Upcase => TrieRepl::Fn(TrieFn::Upcase),
            SubTo::Downcase => TrieRepl::Fn(TrieFn::Downcase),
            SubTo::TitleCase => TrieRepl::Fn(TrieFn::TitleCase),
            SubTo::Reverse => TrieRepl::Fn(TrieFn::Reverse),
            SubTo::Strip => TrieRepl::Fn(TrieFn::Strip),
            SubTo::Swapcase => TrieRepl::Fn(TrieFn::Swapcase),
        };
        match &rule.from {
            Item::Str(s) => insert(&mut grow, s, &to),
            item => match build_par_from(item, doc) {
                Ok(keys) => {
                    for key in &keys {
                        insert(&mut grow, key, &to);
                    }
                }
                Err(_) => return Ok(None),
            },
        }
    }
    let nodes: Vec<TrieNode> = grow
        .into_iter()
        .map(|(children, replacement)| TrieNode {
            children: children.into_boxed_slice(),
            replacement,
        })
        .collect();
    Ok(Some(Trie { nodes }))
}

/// build_item(item, :par): the key strings this `from` contributes to
/// the parallel tree. `Ok(vec![])` mirrors Ruby's silent nil (function
/// items); `Err` forces the megaregexp path.
fn build_par_from(item: &Item, doc: &Document) -> Result<Vec<String>> {
    build_par_from_depth(item, doc, 0)
}

fn build_par_from_depth(item: &Item, doc: &Document, depth: usize) -> Result<Vec<String>> {
    if depth > 64 {
        return Err(Error::MapLogic("alias expansion too deep".into()));
    }
    match item {
        Item::Str(s) => Ok(vec![s.clone()]),
        Item::None => Ok(vec![String::new()]),
        Item::Prim(prim) => match prim {
            Prim::None_ => Ok(vec![String::new()]),
            Prim::Space => Ok(vec![" ".to_string()]),
            other => Err(Error::MapLogic(format!(
                "can't use {} in a par context",
                other.name()
            ))),
        },
        // Any(String/Range) -> one key per char; Any(Array) ->
        // one key per entry. Nested Any entries produce nested
        // arrays in Ruby (NoMethodError on `.chars`) -> fallback.
        Item::Range(lo, hi) => {
            let mut keys = Vec::new();
            let mut c = *lo;
            loop {
                keys.push(c.to_string());
                if c == *hi {
                    break;
                }
                match char::from_u32(c as u32 + 1) {
                    Some(n) => c = n,
                    None => break,
                }
            }
            Ok(keys)
        }
        Item::Set(entries) => {
            let mut keys = Vec::new();
            for entry in entries {
                match entry {
                    Item::Str(s) => keys.push(s.clone()),
                    // Nested Any / Range / Alias entries become
                    // arrays in the Ruby build -> raise -> fallback.
                    _ => {
                        return Err(Error::MapLogic(
                            "can't parallelize nested any() entries".into(),
                        ))
                    }
                }
            }
            Ok(keys)
        }
        // Group in :par is the cartesian product of its children.
        Item::Concat(parts) => {
            let mut acc: Vec<String> = vec![String::new()];
            for part in parts {
                let next = build_par_from_depth(part, doc, depth)?;
                let mut joined = Vec::with_capacity(acc.len() * next.len());
                for a in &acc {
                    for b in &next {
                        joined.push(format!("{a}{b}"));
                    }
                }
                acc = joined;
            }
            Ok(acc)
        }
        Item::Alias { map, name } => {
            if map.is_none() {
                if let Some(prim) = Prim::from_name(name) {
                    return build_par_from_depth(&Item::Prim(prim), doc, depth);
                }
            }
            match resolve_ref(doc, map.as_deref(), name)? {
                Some(resolved) => build_par_from_depth(resolved, doc, depth + 1),
                None => Ok(vec![]),
            }
        }
        // Maybe/Some/CaptureGroup/CaptureRef raise in :par.
        Item::Maybe(_) | Item::Some(_) => Err(Error::MapLogic(
            "can't use a MaybeSome in a par context".into(),
        )),
        Item::CaptureGroup { .. } => Err(Error::MapLogic(
            "can't use a CaptureGroup in a par context".into(),
        )),
        Item::CaptureRef(_) => Err(Error::MapLogic(
            "Can't use CaptureRef in parallel mode".into(),
        )),
        // WO19 G6: a fn literal in FROM position raised in Ruby
        // (build_item's missing Function case).
        Item::Func(_) => Err(Error::MapLogic(
            "function item in from position".into(),
        )),
    }
}

/// build_item(item, :parstr): nth_string collapse, then the :par
/// string build. `to` in a parallel group must yield ONE string.
fn build_par_str(item: &Item, doc: &Document) -> Result<String> {
    if let Item::Str(s) = item {
        return Ok(s.clone());
    }
    let collapsed = item.first_string();
    build_par_str_inner(&collapsed, doc, 0)
}

fn build_par_str_inner(item: &Item, doc: &Document, depth: usize) -> Result<String> {
    if depth > 64 {
        return Err(Error::MapLogic("alias expansion too deep".into()));
    }
    match item {
        Item::Str(s) => Ok(s.clone()),
        Item::None => Ok(String::new()),
        Item::Prim(prim) => match prim {
            Prim::None_ => Ok(String::new()),
            Prim::Space => Ok(" ".to_string()),
            other => Err(Error::MapLogic(format!(
                "can't use {} in a par context",
                other.name()
            ))),
        },
        Item::Concat(parts) => {
            let mut out = String::new();
            for p in parts {
                out.push_str(&build_par_str_inner(p, doc, depth)?);
            }
            Ok(out)
        }
        Item::Alias { map, name } => {
            if map.is_none() {
                if let Some(prim) = Prim::from_name(name) {
                    return build_par_str_inner(&Item::Prim(prim), doc, depth);
                }
            }
            match resolve_ref(doc, map.as_deref(), name)? {
                Some(resolved) => build_par_str_inner(resolved, doc, depth + 1),
                None => Err(Error::MapLogic(format!("alias {name:?} not found"))),
            }
        }
        // A residual Any after the nth_string collapse yields an
        // array in Ruby (not a replacement string) -> broken map.
        Item::Set(_) | Item::Range(_, _) => Err(Error::MapLogic(
            "parallel replacement is not a single string".into(),
        )),
        Item::Maybe(_) | Item::Some(_) => Err(Error::MapLogic(
            "can't use a MaybeSome in a par context".into(),
        )),
        Item::CaptureGroup { .. } => Err(Error::MapLogic(
            "can't use a CaptureGroup in a par context".into(),
        )),
        Item::CaptureRef(_) => Err(Error::MapLogic(
            "Can't use CaptureRef in parallel mode".into(),
        )),
        Item::Func(_) => Err(Error::MapLogic(
            "function item in a par context".into(),
        )),
    }
}

// ----------------------------------------------------------------------
// Per-document compile cache
// ----------------------------------------------------------------------

/// The lazily populated compile cache held by a `Document`.
#[derive(Default)]
pub(crate) struct Compiled {
    /// `&Sub` address -> compiled rule.
    rules: BTreeMap<usize, Rc<CompiledRule>>,
    /// (`&[Sub]` address, language selection) -> parallel plan.
    plans: BTreeMap<(usize, Option<String>), Rc<ParallelPlan>>,
}

impl Document {
    /// The rule's compiled program, compiled on first use. The
    /// executing document is the alias-resolution context (the
    /// interpreter's `Matcher.doc`), so an imported stage compiles
    /// against the importing map.
    pub(crate) fn compiled_rule(&self, rule: &Sub) -> Result<Rc<CompiledRule>> {
        let key = rule as *const Sub as usize;
        if let Some(c) = self.compiled.borrow().rules.get(&key) {
            return Ok(c.clone());
        }
        let compiled = Rc::new(compile_rule(rule, self));
        self.compiled
            .borrow_mut()
            .rules
            .insert(key, compiled.clone());
        Ok(compiled)
    }

    /// The parallel group's plan for one language selection (the
    /// applicable set depends on it), built on first use.
    pub(crate) fn parallel_plan(
        &self,
        rules: &[Sub],
        language: Option<&str>,
    ) -> Result<Rc<ParallelPlan>> {
        let key = (rules.as_ptr() as usize, language.map(str::to_string));
        if let Some(p) = self.compiled.borrow().plans.get(&key) {
            return Ok(p.clone());
        }
        let plan = Rc::new(build_plan(self, rules, language)?);
        self.compiled
            .borrow_mut()
            .plans
            .insert(key, plan.clone());
        Ok(plan)
    }
}

// ----------------------------------------------------------------------
// Unit tests: the VM against the interpreter's semantic contract
// ----------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a one-rule document from an item pair and return the
    /// compiled rule + a fresh VM over `input`.
    fn compiled(from: Item, to: Item) -> (Document, CompiledRule) {
        let doc = Document {
            name: "t".into(),
            system_code: String::new(),
            aliases: BTreeMap::new(),
            stages: BTreeMap::new(),
            rulesets: BTreeMap::new(),
            dep_aliases: BTreeMap::new(),
            imports: Vec::new(),
            tests: Default::default(),
            metadata: Vec::new(),
            languages: Vec::new(),
            compiled: Default::default(),
        };
        let mut sub = Sub {
            from,
            to: SubTo::Item(to),
            before: None,
            not_before: None,
            after: None,
            not_after: None,
            group_count: 0,
            reverse_run: None,
            when: Vec::new(),
        };
        // The builder numbers groups on the assembled rule.
        sub.group_count = crate::builder::assign_group_ids(&mut sub);
        let c = compile_rule(&sub, &doc);
        (doc, c)
    }

    fn first_match(rule: &CompiledRule, input: &str, pos: usize) -> Option<(usize, String)> {
        let chars: Vec<char> = input.chars().collect();
        let mut vm = Vm::new();
        let end = vm.run_rule(&chars, rule, pos).ok()??;
        let mut out = Vec::new();
        vm.emit(&chars, rule, pos, end, &mut out).ok()?;
        Some((end, out.into_iter().collect()))
    }

    fn str_item(s: &str) -> Item {
        Item::Str(s.into())
    }

    #[test]
    fn literal_and_class() {
        let (_, r) = compiled(
            Item::Concat(vec![str_item("ab"), Item::Prim(Prim::Digit)]),
            str_item("X"),
        );
        assert_eq!(first_match(&r, "zab7q", 1), Some((4, "X".into())));
        assert_eq!(first_match(&r, "zabq", 1), None);
    }

    #[test]
    fn any_is_ordered_choice() {
        // any("a", "ab"): the first entry wins when its continuation
        // accepts; the second only on give-back.
        let (_, r) = compiled(Item::Set(vec![str_item("a"), str_item("ab")]), str_item("1"));
        assert_eq!(first_match(&r, "ab", 0), Some((1, "1".into())));
    }

    #[test]
    fn some_is_greedy_with_give_back() {
        // ruby `(?:x+)(?:x+)` on "kim" gives "ki-m": the second `some`
        // forces the first to give one back.
        let (_, r) = compiled(
            Item::Concat(vec![Item::Some(Box::new(str_item("k"))), Item::Some(Box::new(str_item("i")))]),
            str_item("<ki>"),
        );
        assert_eq!(first_match(&r, "kki", 0), Some((3, "<ki>".into())));
        // a lone `some` consumes everything it can
        let (_, r2) = compiled(Item::Some(Box::new(Item::Range('a', 'z'))), str_item("W"));
        assert_eq!(first_match(&r2, "abcd!", 0), Some((4, "W".into())));
        // ...and requires at least one char
        assert_eq!(first_match(&r2, "!abcd", 0), None);
    }

    #[test]
    fn maybe_is_greedy() {
        let (_, r) = compiled(
            Item::Concat(vec![Item::Maybe(Box::new(str_item("a"))), str_item("b")]),
            str_item("M"),
        );
        assert_eq!(first_match(&r, "ab", 0), Some((2, "M".into())));
        assert_eq!(first_match(&r, "b", 0), Some((1, "M".into())));
    }

    #[test]
    fn capture_groups_and_refs() {
        let (_, r) = compiled(
            Item::Concat(vec![
                Item::CaptureGroup { id: 1, inner: Box::new(Item::Range('a', 'z')) },
                Item::CaptureRef(1),
            ]),
            Item::Str("\\1\\1".into()),
        );
        // (a-z)\1 on "abbbc" from 1: the group takes "b", the ref the
        // next "b" (end 3); \1\1 renders the group twice.
        assert_eq!(first_match(&r, "abbbc", 1), Some((3, "bb".into())));
        // "ab" has no doubled letter: the ref never matches
        assert_eq!(first_match(&r, "abbc", 0), None);
        // an unparticipated group emits nothing and a ref to it fails
        let (_, r2) = compiled(Item::CaptureRef(1), str_item("x"));
        assert_eq!(first_match(&r2, "ab", 0), None);
    }

    #[test]
    fn lookaround_semantics() {
        let mk = |before: Option<Item>, not_before: Option<Item>, after: Option<Item>, not_after: Option<Item>| {
            let doc = Document {
                name: "t".into(),
                system_code: String::new(),
                aliases: BTreeMap::new(),
                stages: BTreeMap::new(),
                rulesets: BTreeMap::new(),
                dep_aliases: BTreeMap::new(),
                imports: Vec::new(),
                tests: Default::default(),
                metadata: Vec::new(),
                languages: Vec::new(),
                compiled: Default::default(),
            };
            let mut sub = Sub {
                from: str_item("e"),
                to: SubTo::Item(str_item("E")),
                before,
                not_before,
                after,
                not_after,
                group_count: 0,
                reverse_run: None,
                when: Vec::new(),
            };
            crate::builder::assign_group_ids(&mut sub);
            (doc, sub)
        };
        // before "a"
        let (doc, sub) = mk(Some(str_item("a")), None, None, None);
        let r = compile_rule(&sub, &doc);
        assert_eq!(first_match(&r, "ae be", 1), Some((2, "E".into())));
        assert_eq!(first_match(&r, "ae be", 4), None);
        // not_before boundary: only non-initial
        let (doc, sub) = mk(None, Some(Item::Prim(Prim::Boundary)), None, None);
        let r = compile_rule(&sub, &doc);
        assert_eq!(first_match(&r, "ee", 0), None);
        assert_eq!(first_match(&r, "ee", 1), Some((2, "E".into())));
        // after "f"
        let (doc, sub) = mk(None, None, Some(str_item("f")), None);
        let r = compile_rule(&sub, &doc);
        assert_eq!(first_match(&r, "ef", 0), Some((1, "E".into())));
        assert_eq!(first_match(&r, "eg", 0), None);
        // not_after "f"
        let (doc, sub) = mk(None, None, None, Some(str_item("f")));
        let r = compile_rule(&sub, &doc);
        assert_eq!(first_match(&r, "ef", 0), None);
        assert_eq!(first_match(&r, "eg", 0), Some((1, "E".into())));
        // an empty not_before disables the rule (Ruby (?<!) never true)
        let (doc, sub) = mk(None, Some(Item::None), None, None);
        let r = compile_rule(&sub, &doc);
        assert_eq!(first_match(&r, "e", 0), None);
        // captures in a lookbehind feed the from's refs
        let (doc, sub) = mk(Some(Item::CaptureGroup { id: 1, inner: Box::new(str_item("a")) }), None, None, None);
        let mut sub = sub;
        sub.from = Item::CaptureRef(1);
        sub.group_count = 1;
        let r = compile_rule(&sub, &doc);
        assert_eq!(first_match(&r, "aa", 1), Some((2, "E".into())));
        assert_eq!(first_match(&r, "ba", 1), None);
    }

    #[test]
    fn first_chars_analysis() {
        let (_, r) = compiled(str_item("abc"), str_item("x"));
        assert!(matches!(&r.first, FirstChars::Ranges(rs) if rs.as_ref() == [('a', 'a')]));
        let (_, r) = compiled(Item::Maybe(Box::new(str_item("a"))), str_item("x"));
        assert!(r.first.is_any());
        let (_, r) = compiled(Item::Prim(Prim::Digit), str_item("x"));
        assert!(r.first.contains('5') && !r.first.contains('a'));
        let (_, r) = compiled(Item::Prim(Prim::NotDigit), str_item("x"));
        assert!(r.first.contains('a') && r.first.contains(' ') && !r.first.contains('5'));
        let (_, r) = compiled(
            Item::Concat(vec![Item::Prim(Prim::Boundary), str_item("k")]),
            str_item("x"),
        );
        assert!(matches!(&r.first, FirstChars::Ranges(rs) if rs.as_ref() == [('k', 'k')]));
    }

    #[test]
    fn char_set_collapse() {
        // any("abc"): a set of single-char literals is one CharSet
        let (_, r) = compiled(
            Item::Set(vec![str_item("a"), str_item("b"), str_item("c")]),
            str_item("x"),
        );
        assert!(r.insts.iter().any(|i| matches!(i, Inst::CharSet { .. })));
        assert_eq!(first_match(&r, "c", 0), Some((1, "x".into())));
        assert_eq!(first_match(&r, "zb", 1), Some((2, "x".into())));
        assert_eq!(first_match(&r, "z", 0), None);
        // ranges, nested sets and class primitives join the same set
        let (_, r) = compiled(
            Item::Set(vec![
                Item::Range('a', 'c'),
                Item::Set(vec![str_item("x")]),
                Item::Prim(Prim::Digit),
            ]),
            str_item("1"),
        );
        assert!(
            matches!(&r.first, FirstChars::Ranges(rs) if rs.as_ref() == [('0', '9'), ('a', 'c'), ('x', 'x')])
        );
        assert_eq!(first_match(&r, "7", 0), Some((1, "1".into())));
        assert_eq!(first_match(&r, "x", 0), Some((1, "1".into())));
        assert_eq!(first_match(&r, "y", 0), None);
        // the second-char analysis reaches through the CharSet
        let (_, r) = compiled(
            Item::Concat(vec![
                Item::Set(vec![str_item("a"), str_item("b")]),
                str_item("q"),
            ]),
            str_item("x"),
        );
        assert!(matches!(&r.second, Some(FirstChars::Ranges(rs)) if rs.as_ref() == [('q', 'q')]));
        // a multi-char member keeps the ordered Split chain
        let (_, r) = compiled(
            Item::Set(vec![str_item("ab"), str_item("c")]),
            str_item("x"),
        );
        assert!(!r.insts.iter().any(|i| matches!(i, Inst::CharSet { .. })));
        assert_eq!(first_match(&r, "ab", 0), Some((2, "x".into())));
    }

    #[test]
    fn anchor_first_chars() {
        // a zero-width line_start / line_end match is a candidate filter
        // of its own: only line boundaries can start the match.
        let (_, r) = compiled(Item::Prim(Prim::LineStart), str_item(" "));
        assert!(matches!(r.first, FirstChars::LineStart));
        let (_, r) = compiled(Item::Prim(Prim::LineEnd), str_item(" "));
        assert!(matches!(r.first, FirstChars::LineEnd));
        // anchor + consuming literal: the first-char range still applies
        let (_, r) = compiled(
            Item::Concat(vec![Item::Prim(Prim::LineStart), str_item(" ")]),
            str_item("x"),
        );
        assert!(matches!(&r.first, FirstChars::Ranges(rs) if rs.as_ref() == [(' ', ' ')]) || matches!(&r.first, FirstChars::LineStart));
        // anchored path AND an optional consumer: still only line starts
        let (_, r) = compiled(
            Item::Concat(vec![
                Item::Prim(Prim::LineStart),
                Item::Maybe(Box::new(str_item("a"))),
            ]),
            str_item("x"),
        );
        assert!(matches!(r.first, FirstChars::LineStart));
        // an unanchored empty alternative keeps the rule unprefilterable
        let (_, r) = compiled(
            Item::Set(vec![
                Item::Prim(Prim::LineStart),
                Item::Prim(Prim::LineEnd),
            ]),
            str_item("x"),
        );
        assert!(matches!(r.first, FirstChars::Any));
        // a plain boundary is not a positional filter
        let (_, r) = compiled(Item::Prim(Prim::Boundary), str_item("x"));
        assert!(matches!(r.first, FirstChars::Any));
    }

    #[test]
    fn second_chars_analysis() {
        // literal run: the second char is required
        let (_, r) = compiled(str_item("ab"), str_item("x"));
        assert!(matches!(&r.second, Some(FirstChars::Ranges(rs)) if rs.as_ref() == [('b', 'b')]));
        // single-char pattern: a match can end after the first char
        let (_, r) = compiled(str_item("a"), str_item("x"));
        assert!(r.second.is_none());
        // optional tail: can end after the first char
        let (_, r) = compiled(
            Item::Concat(vec![str_item("a"), Item::Maybe(Box::new(str_item("b")))]),
            str_item("x"),
        );
        assert!(r.second.is_none());
        // optional middle: the second char may be either arm
        let (_, r) = compiled(
            Item::Concat(vec![
                str_item("a"),
                Item::Maybe(Box::new(str_item("-"))),
                str_item("c"),
            ]),
            str_item("x"),
        );
        assert!(
            matches!(&r.second, Some(FirstChars::Ranges(rs)) if rs.as_ref() == [('-', '-'), ('c', 'c')])
        );
        // a capture group's literal is still the second char
        let (_, r) = compiled(
            Item::Concat(vec![
                str_item("a"),
                Item::CaptureGroup { id: 0, inner: Box::new(str_item("b")) },
            ]),
            str_item("x"),
        );
        assert!(matches!(&r.second, Some(FirstChars::Ranges(rs)) if rs.as_ref() == [('b', 'b')]));
    }

    #[test]
    fn required_chars_analysis() {
        // a literal pattern: every match consumes its chars in order
        let (_, r) = compiled(str_item("abc"), str_item("x"));
        assert_eq!(&*r.required, &['a', 'b', 'c']);
        // zero-width items and capture delimiters do not stop the walk
        let (_, r) = compiled(
            Item::Concat(vec![
                Item::Prim(Prim::Boundary),
                str_item("ᆫ"),
                Item::CaptureGroup {
                    id: 1,
                    inner: Box::new(str_item("-")),
                },
                str_item("ᄀ"),
            ]),
            str_item("x"),
        );
        assert_eq!(&*r.required, &['ᆫ', '-', 'ᄀ']);
        // an optional consumer branches (Split): the walk stops before it
        let (_, r) = compiled(
            Item::Concat(vec![str_item("a"), Item::Maybe(Box::new(str_item("b")))]),
            str_item("x"),
        );
        assert_eq!(&*r.required, &['a']);
        // a class consumes an unknown char: the walk stops there
        let (_, r) = compiled(
            Item::Concat(vec![str_item("a"), Item::Prim(Prim::Digit), str_item("b")]),
            str_item("x"),
        );
        assert_eq!(&*r.required, &['a']);
    }

    #[test]
    fn output_chars_analysis() {
        let (_, r) = compiled(str_item("a"), str_item("xy"));
        assert_eq!(r.outputs.as_deref(), Some(&['x', 'y'][..]));
        // capture refs only copy chars already in the text: no new outputs
        let (_, r) = compiled(
            Item::CaptureGroup {
                id: 1,
                inner: Box::new(str_item("a")),
            },
            Item::CaptureRef(1),
        );
        assert_eq!(r.outputs.as_deref(), Some(&[][..]));
        // a case transform emits chars that are not enumerable here
        assert!(output_chars(Ok(&Replacement::Upcase)).is_none());
        assert!(output_chars(Ok(&Replacement::Strip)).is_some());
    }

    #[test]
    fn trie_and_megaregexp_plans() {
        let doc = Document {
            name: "t".into(),
            system_code: String::new(),
            aliases: BTreeMap::new(),
            stages: BTreeMap::new(),
            rulesets: BTreeMap::new(),
            dep_aliases: BTreeMap::new(),
            imports: Vec::new(),
            tests: Default::default(),
            metadata: Vec::new(),
            languages: Vec::new(),
            compiled: Default::default(),
        };
        let sub = |from: Item, to: &str| Sub {
            from,
            to: SubTo::Item(str_item(to)),
            before: None,
            not_before: None,
            after: None,
            not_after: None,
            group_count: 0,
            reverse_run: None,
            when: Vec::new(),
        };
        // tree-eligible: longest match wins. The tree path compiles NO
        // rule (tree_scan walks the trie directly) — interscript-rs#87.
        let rules = vec![sub(str_item("a"), "1"), sub(str_item("ab"), "2")];
        let plan = build_plan(&doc, &rules, None).unwrap();
        assert!(plan.tree.is_some());
        assert!(!plan.tree_has_alts);
        assert!(plan.pass_rules.is_empty(), "tree path compiles nothing");
        assert!(doc.compiled.borrow().rules.is_empty(), "no compiled rule cached");
        let mut out = Vec::new();
        // "aab": at 0 only `a` applies (the next char is `a`, not `b`);
        // at 1 `ab` is the longest match.
        tree_scan(plan.tree.as_ref().unwrap(), &"aab".chars().collect::<Vec<_>>(), &mut out);
        assert_eq!(out.into_iter().collect::<String>(), "12");
        // a constraint forces the megaregexp order (longest first)
        let mut constrained = sub(str_item("a"), "1");
        constrained.after = Some(Item::Prim(Prim::Boundary));
        let rules = vec![constrained, sub(str_item("ab"), "2")];
        let plan = build_plan(&doc, &rules, None).unwrap();
        assert!(plan.tree.is_none());
        assert_eq!(plan.order.len(), 2);
        assert_eq!(plan.order[0].max_length, 2);
        // prefilter: 'a' buckets both, 'b' neither
        let mut vm = Vm::new();
        let chars: Vec<char> = "ab".chars().collect();
        let hits: Vec<usize> = plan
            .candidates(Some('a'))
            .filter(|c| vm.run_rule(&chars, c, 0).ok().flatten().is_some())
            .map(|c| c.max_length)
            .collect();
        assert_eq!(hits, vec![2]);
        assert_eq!(plan.candidates(Some('b')).count(), 0);

        // A tree-eligible group whose `to` side carries `any(...)`
        // alternatives must still compile: the enumeration falls to the
        // ordered plan and needs the compiled rules.
        let alt = Sub {
            from: str_item("a"),
            to: SubTo::Item(Item::Set(vec![str_item("x"), str_item("y")])),
            before: None,
            not_before: None,
            after: None,
            not_after: None,
            group_count: 0,
            reverse_run: None,
            when: Vec::new(),
        };
        let rules = vec![alt];
        let cached_before = doc.compiled.borrow().rules.len();
        let plan = build_plan(&doc, &rules, None).unwrap();
        assert!(plan.tree.is_some());
        assert!(plan.tree_has_alts);
        assert_eq!(plan.pass_rules.len(), 1);
        assert_eq!(plan.order.len(), 1);
        assert_eq!(doc.compiled.borrow().rules.len(), cached_before + 1);
        // The compiled replacement carries the alternatives the ordered
        // plan enumerates (tests/each.rs exercises the enumeration).
        assert!(doc.compiled.borrow().rules.values().any(|c| c.has_alternatives()));
    }
}
