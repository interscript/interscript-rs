//! `Interscript::Stdlib` parity: alias fragments, boundary semantics
//! and the stage-level functions (`upcase`, `separate`, `compose`, ...).

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// Zero-width and character-class primitives reachable from the ISC
/// grammar (`zw_primitive` rule) plus the Stdlib aliases they resolve
/// to. Values mirror `Interscript::Stdlib::ALIASES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Prim {
    /// \b — Unicode-aware word boundary (Ruby \b is Unicode; \w is not).
    Boundary,
    /// \B
    NonWordBoundary,
    /// ^ — beginning of line.
    LineStart,
    /// $ — end of line.
    LineEnd,
    /// " " — a literal space (not re-only).
    Space,
    /// "none" — empty string (not re-only).
    None_,
    /// any_character — Ruby regex dot: any char except newline.
    AnyCharacter,
    /// \w — ASCII-only [A-Za-z0-9_].
    Word,
    /// \W
    NotWord,
    /// [a-zA-Z]
    Alpha,
    /// [^a-zA-Z]
    NotAlpha,
    /// \d — ASCII-only [0-9].
    Digit,
    /// \D
    NotDigit,
}

impl Prim {
    pub fn from_name(name: &str) -> Option<Prim> {
        Some(match name {
            // IS-1 v2 R7.2/R7.3: grammar-token synonyms of the boundary
            // primitives (`word_boundary` == `boundary`, `non_boundary`
            // == `non_word_boundary`).
            "boundary" | "word_boundary" => Prim::Boundary,
            "non_boundary" | "non_word_boundary" => Prim::NonWordBoundary,
            "line_start" => Prim::LineStart,
            "line_end" => Prim::LineEnd,
            "space" => Prim::Space,
            "none" => Prim::None_,
            "any_character" => Prim::AnyCharacter,
            "word" => Prim::Word,
            "not_word" => Prim::NotWord,
            "alpha" => Prim::Alpha,
            "not_alpha" => Prim::NotAlpha,
            "digit" => Prim::Digit,
            "not_digit" => Prim::NotDigit,
            _ => return None,
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Prim::Boundary => "boundary",
            Prim::NonWordBoundary => "non_word_boundary",
            Prim::LineStart => "line_start",
            Prim::LineEnd => "line_end",
            Prim::Space => "space",
            Prim::None_ => "none",
            Prim::AnyCharacter => "any_character",
            Prim::Word => "word",
            Prim::NotWord => "not_word",
            Prim::Alpha => "alpha",
            Prim::NotAlpha => "not_alpha",
            Prim::Digit => "digit",
            Prim::NotDigit => "not_digit",
        }
    }

    /// `Interscript::Stdlib.re_only_alias?` — can the primitive appear
    /// in a string / parallel (replacement) context? Only none/space.
    pub fn re_only(&self) -> bool {
        !matches!(self, Prim::None_ | Prim::Space)
    }

    /// Match as a character class at `ch`. `None` = zero-width (not a
    /// char matcher) or not applicable.
    pub fn matches_char(&self, ch: char) -> Option<bool> {
        Some(match self {
            Prim::Space => ch == ' ',
            Prim::None_ => false, // zero-width, handled before
            Prim::AnyCharacter => ch != '\n',
            Prim::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Prim::NotWord => !(ch.is_ascii_alphanumeric() || ch == '_'),
            Prim::Alpha => ch.is_ascii_alphabetic(),
            Prim::NotAlpha => !ch.is_ascii_alphabetic(),
            Prim::Digit => ch.is_ascii_digit(),
            Prim::NotDigit => !ch.is_ascii_digit(),
            Prim::Boundary | Prim::NonWordBoundary | Prim::LineStart | Prim::LineEnd => return None,
        })
    }

    /// Zero-width assertions return tri-state: Some(true/false) decided
    /// at a position, None when the primitive is a char matcher.
    pub fn matches_zero_width(&self, chars: &[char], pos: usize) -> Option<bool> {
        Some(match self {
            Prim::Boundary => is_word_boundary(chars, pos),
            Prim::NonWordBoundary => !is_word_boundary(chars, pos),
            Prim::LineStart => pos == 0 || chars[pos - 1] == '\n',
            Prim::LineEnd => pos == chars.len() || chars[pos] == '\n',
            _ => return None,
        })
    }
}

/// Ruby `\b`: Unicode-aware. A position is a boundary when one side is
/// a word char (Unicode alphanumeric or underscore) and the other is
/// not (or is edge-of-string).
fn is_word_boundary(chars: &[char], pos: usize) -> bool {
    let before = pos > 0 && is_ruby_word_char(chars[pos - 1]);
    let after = pos < chars.len() && is_ruby_word_char(chars[pos]);
    before != after
}

/// Onigmo's UTF-8 word-char definition (what Ruby `\b` and `\B`
/// consult — NOT `\w`, which is ASCII-only): the Unicode Word
/// property = Alphabetic (L* + Nl) | Mark (Mn/Mc/Me) | Nd | Pc,
/// PLUS the explicit ZWNJ/ZWJ additions (U+200C, U+200D) Onigmo
/// special-cases — verified empirically against Ruby (a
/// letter+ZWNJ pair is NOT a boundary). `std` exposes no general
/// categories, hence unicode-general-category.
pub fn is_ruby_word_char(ch: char) -> bool {
    if matches!(ch, '\u{200C}' | '\u{200D}') {
        return true;
    }
    use unicode_general_category::{get_general_category, GeneralCategory as Gc};
    matches!(
        get_general_category(ch),
        Gc::UppercaseLetter
            | Gc::LowercaseLetter
            | Gc::TitlecaseLetter
            | Gc::ModifierLetter
            | Gc::OtherLetter
            | Gc::LetterNumber
            | Gc::DecimalNumber
            | Gc::NonspacingMark
            | Gc::SpacingMark
            | Gc::EnclosingMark
            | Gc::ConnectorPunctuation
    )
}

/// Stage-level function calls (`rule(:string_case_directive)`,
/// `separate_directive`, ...). `to`-side `upcase`/`downcase` in sub
/// rules are handled by the matcher, not here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Funcall {
    pub name: FuncallName,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kwargs: Vec<(String, String)>,
    /// Ruby `reverse_run:` (skipped forward / run reversed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverse_run: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FuncallName {
    Upcase,
    Downcase,
    TitleCase,
    /// WO19 G6: the `reverse` directive/fn literal
    /// (Ruby Stdlib::Functions.reverse = String#reverse).
    Reverse,
    /// WO19 G6: the `strip` directive/fn literal (Ruby String#strip).
    Strip,
    /// WO19 G6: the `swapcase` directive/fn literal
    /// (Ruby String#swapcase, full Unicode mapping).
    Swapcase,
    Separate,
    Unseparate,
    Compose,
    Decompose,
    /// `rababa config: "key"` — the Rababa Arabic diacritizer
    /// (`imf::rababa`: the legacy config's ONNX model, or an IMF model
    /// id resolved through the models.yaml registry; needs the `ml`
    /// feature, native builds only).
    Rababa,
    /// The inverse of `rababa` (Ruby `reverse_function`), carried by
    /// the reversed document: strips the harakat
    /// (RababaAdapter.reverse). Deterministic — no model.
    RababaReverse,
}

impl FuncallName {
    /// The ISC source spelling (error messages, reverse-run reports).
    pub fn as_name(&self) -> &'static str {
        match self {
            FuncallName::Upcase => "upcase",
            FuncallName::Downcase => "downcase",
            FuncallName::TitleCase => "title_case",
            FuncallName::Reverse => "reverse",
            FuncallName::Strip => "strip",
            FuncallName::Swapcase => "swapcase",
            FuncallName::Separate => "separate",
            FuncallName::Unseparate => "unseparate",
            FuncallName::Compose => "compose",
            FuncallName::Decompose => "decompose",
            FuncallName::Rababa => "rababa",
            FuncallName::RababaReverse => "rababa_reverse",
        }
    }

    pub fn from_name(name: &str) -> Option<FuncallName> {
        Some(match name {
            "upcase" => FuncallName::Upcase,
            "downcase" => FuncallName::Downcase,
            "title_case" => FuncallName::TitleCase,
            "reverse" => FuncallName::Reverse,
            "strip" => FuncallName::Strip,
            "swapcase" => FuncallName::Swapcase,
            "separate" => FuncallName::Separate,
            "unseparate" => FuncallName::Unseparate,
            "compose" => FuncallName::Compose,
            "decompose" => FuncallName::Decompose,
            "rababa" => FuncallName::Rababa,
            "rababa_reverse" => FuncallName::RababaReverse,
            _ => return None,
        })
    }

    /// `Interscript::Stdlib.reverse_function`: the inverse funcall
    /// used by `Funcall#reverse`. `upcase` has no entry (the Ruby map
    /// omits it, so reversing an upcase funcall crashes there); the
    /// WO19 G6 trio (reverse/strip/swapcase) is likewise absent from
    /// the Ruby map, so a reverse run over a rule carrying one raises
    /// here (mirroring the Ruby crash) instead of inventing an inverse.
    pub fn reverse_name(&self) -> Option<FuncallName> {
        Some(match self {
            FuncallName::TitleCase => FuncallName::Downcase, // best-effort per Ruby
            FuncallName::Downcase => FuncallName::TitleCase, // best-effort per Ruby
            FuncallName::Compose => FuncallName::Decompose,
            FuncallName::Decompose => FuncallName::Compose,
            FuncallName::Separate => FuncallName::Unseparate,
            FuncallName::Unseparate => FuncallName::Separate,
            FuncallName::Rababa => FuncallName::RababaReverse,
            FuncallName::RababaReverse => FuncallName::Rababa,
            FuncallName::Upcase => return None,
            FuncallName::Reverse | FuncallName::Strip | FuncallName::Swapcase => return None,
        })
    }

    pub fn apply(&self, s: String, kwargs: &[(String, String)]) -> Result<String> {
        let kw = |name: &str| kwargs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        match self {
            FuncallName::Upcase => Ok(s.to_uppercase()),
            FuncallName::Downcase => match kw("word_separator") {
                Some(sep) => Ok(downcase_per_word(s, &sep)),
                None => Ok(s.to_lowercase()),
            },
            FuncallName::TitleCase => {
                let sep = kw("word_separator").unwrap_or_else(|| " ".to_string());
                Ok(title_case(s, &sep))
            }
            // Ruby Stdlib::Functions.reverse / strip / swapcase — the
            // plain String methods (WO19 G6 reference semantics).
            FuncallName::Reverse => Ok(s.chars().rev().collect()),
            FuncallName::Strip => Ok(s
                .trim_matches(|c| ruby_strip_set(c))
                .to_string()),
            FuncallName::Swapcase => Ok(swapcase(s)),
            FuncallName::Separate => {
                let sep = kw("separator").unwrap_or_else(|| " ".to_string());
                let mut out = String::with_capacity(s.len() * 2);
                for (i, c) in s.chars().enumerate() {
                    if i > 0 {
                        out.push_str(&sep);
                    }
                    out.push(c);
                }
                Ok(out)
            }
            FuncallName::Unseparate => {
                let sep = kw("separator").unwrap_or_else(|| " ".to_string());
                Ok(s.split(&sep).collect::<String>())
            }
            // Ruby String#unicode_normalize(:nfc / :nfd)
            FuncallName::Compose => Ok(s.nfc().collect()),
            FuncallName::Decompose => Ok(s.nfd().collect()),
            // Ruby RababaAdapter.reverse: drop the harakat marks, no
            // model needed — this is what the reversed rababa map runs.
            FuncallName::RababaReverse => Ok(s.chars().filter(|c| !is_harakat(*c)).collect()),
            // The forward direction is the Rababa diacritizer (Ruby
            // `RababaAdapter.call`): the ONNX model of the config key
            // (legacy "200" provisioned like the Ruby runtime does, or
            // an IMF model id through the registry).
            FuncallName::Rababa => match kw("config") {
                None => Err(Error::MapLogic("rababa requires config:".to_string())),
                #[cfg(feature = "ml")]
                Some(key) => crate::imf::rababa::diacritize(&key, &s),
                #[cfg(not(feature = "ml"))]
                Some(_) => Err(Error::Unsupported(
                    "funcall \"rababa\" needs ONNX Runtime (the ml feature; native builds only)"
                        .to_string(),
                )),
            },
        }
    }
}

/// The harakat the reversed `rababa` map strips, exactly as
/// `RababaAdapter.reverse` (`/[ًٌٍَُِّْ]/`): fatha, fathatan, damma,
/// dammatan, kasra, kasratan, sukun, shadda.
pub fn is_harakat(c: char) -> bool {
    matches!(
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
}

/// Ruby `String#strip`'s whitespace definition: null, horizontal tab,
/// line feed, vertical tab, form feed, carriage return, space (ASCII
/// set only — NOT the full Unicode whitespace class Rust `trim` uses).
pub fn ruby_strip_set(c: char) -> bool {
    matches!(c, '\0' | '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ')
}

/// Ruby `String#swapcase`: per character, upcase→downcase,
/// downcase→upcase, else unchanged (full Unicode case mapping, matching
/// Ruby's `String#upcase`/`#downcase` semantics — e.g. "ß" → "SS").
pub fn swapcase(s: String) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_uppercase() {
            out.extend(c.to_lowercase());
        } else if c.is_lowercase() {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// `Interscript::Stdlib::Functions.title_case`: `gsub(/^(.)/, &:upcase)`
/// then `gsub(/#{word_separator}(.)/, &:upcase)` — the block upcases
/// the WHOLE match (separator included), so the replacement for a
/// match `sep + ch` is `(sep + ch).to_uppercase`.
///
/// Ruby `^` matches at the start of EVERY LINE (not just the string
/// start), so `gsub(/^(.)/)` upcases the first char of each line; the
/// string-start reading left reversed-downcase runs (the WO20 reverse
/// golden's `un-ell-Grek-Latn-1987-phonetic` family) converting only
/// the string head. Ruby is the ground truth (rs reverse.rs header).
/// `.` never matches the newline itself.
pub fn title_case(s: String, word_separator: &str) -> String {
    let out = upcase_line_starts(s);
    if word_separator.is_empty() {
        return out;
    }
    updown_per_word(out, word_separator, true)
}

/// `Interscript::Stdlib::Functions.downcase` with word_separator —
/// same whole-match downcasing over line-start downcasing.
pub fn downcase_per_word(s: String, word_separator: &str) -> String {
    let out = downcase_line_starts(s);
    if word_separator.is_empty() {
        return out;
    }
    updown_per_word(out, word_separator, false)
}

/// `gsub(/#{sep}(.)/, &:upcase)` — the block upcases the WHOLE match
/// (separator included), so the replacement for a match `sep + ch` is
/// `(sep + ch).to_uppercase`.
fn updown_per_word(s: String, word_separator: &str, up: bool) -> String {
    let sep: Vec<char> = word_separator.chars().collect();
    let chars: Vec<char> = s.chars().collect();
    let mut result = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if i + sep.len() < chars.len() && chars[i..i + sep.len()] == sep[..] {
            let mut m: String = sep.iter().collect();
            if up {
                m.extend(chars[i + sep.len()].to_uppercase());
            } else {
                m.extend(chars[i + sep.len()].to_lowercase());
            }
            result.push_str(&m);
            i += sep.len() + 1;
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }
    result
}

/// Ruby `gsub(/^(.)/, &:upcase)`: `^` matches at the start of every
/// line, `.` never matches `\n`. A line-start with no char (empty
/// line) produces no match.
fn upcase_line_starts(s: String) -> String {
    let mut result = String::with_capacity(s.len());
    let mut at_line_start = true;
    for c in s.chars() {
        if at_line_start && c != '\n' {
            result.extend(c.to_uppercase());
        } else {
            result.push(c);
        }
        at_line_start = c == '\n';
    }
    result
}

/// Ruby `gsub(/^(.)/, &:downcase)`.
fn downcase_line_starts(s: String) -> String {
    let mut result = String::with_capacity(s.len());
    let mut at_line_start = true;
    for c in s.chars() {
        if at_line_start && c != '\n' {
            result.extend(c.to_lowercase());
        } else {
            result.push(c);
        }
        at_line_start = c == '\n';
    }
    result
}

/// The funcalls that need external engines; unsupported in this slice.
pub fn unsupported_funcall(name: &str) -> Error {
    Error::Unsupported(format!(
        "funcall {name:?} (rababa/secryst need external ML engines; not in slice 1)"
    ))
}
