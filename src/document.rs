//! The document model — mirrors `Interscript::Node::Document` as
//! produced by `Interscript::Isc::NodeAdapter`, plus the pieces the
//! interpreter needs (resolved dependency documents, embedded tests).

use crate::item::Item;
use crate::program::Compiled;
use crate::stdlib::Funcall;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sub {
    pub from: Item,
    pub to: SubTo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Item>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<Item>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Item>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<Item>,
    /// Number of capture groups in regex order
    /// (before, not_before, from, not_after, after).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub group_count: usize,
    /// Ruby `reverse_run:`: `Some(true)` skips the rule in the forward
    /// direction and runs it in the reversed document (and vice versa).
    /// The ISC grammar cannot express it; only `Document::reverse`
    /// produces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverse_run: Option<bool>,
    /// ISC-WF-1 W3: the `when` language guards (§5). Empty = unguarded
    /// (always applicable). A guarded rule applies only when the caller
    /// selects one of these languages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SubTo {
    /// `to upcase` — upcase the whole match.
    Upcase,
    /// `to downcase` — downcase the whole match.
    Downcase,
    /// IS-1 v2 R10.1: `to title_case` — title-case the match
    /// (Ruby Stdlib::Functions.title_case, default word separator).
    TitleCase,
    /// WO19 G6: `to reverse` — reverse the whole match
    /// (Ruby Stdlib::Functions.reverse = String#reverse).
    Reverse,
    /// WO19 G6: `to strip` — trim the whole match
    /// (Ruby String#strip: the ASCII whitespace + NUL set, both ends).
    Strip,
    /// WO19 G6: `to swapcase` — swap the case of the whole match
    /// (Ruby String#swapcase, full Unicode mapping).
    Swapcase,
    /// A replacement item.
    Item(Item),
}

impl Sub {
    /// `Interscript::Node::Rule::Sub#max_length`.
    pub fn max_length(&self) -> usize {
        let mut len = self.from.max_length();
        for c in [&self.before, &self.not_before, &self.after, &self.not_after] {
            if let Some(item) = c {
                len += item.max_length();
            }
        }
        len
    }

    /// ISC-WF-1 W2/W3 canonical from-key: the structural rendering of
    /// the EXPANDED from item. For literal froms this is byte-exact
    /// string equality (the corpus convention — no Unicode
    /// normalization); non-literal froms (any()/alias trees) compare
    /// structurally, which is the exact-from generalization the spec's
    /// "from(o) == from(r)" needs on resolved items.
    pub fn from_key(&self) -> String {
        format!("{:?}", self.from)
    }

    /// W3 rule-level applicability: unguarded rules always apply; a
    /// guarded rule applies only when the selection matches one of its
    /// `when` languages. The §5.1 declaration gate (the selection must
    /// also be in `Document.languages`) is applied per document in
    /// `execute_stage` before this is consulted.
    pub fn guard_applies(&self, language: Option<&str>) -> bool {
        self.when.is_empty()
            || language.is_some_and(|l| self.when.iter().any(|w| w == l))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum StageItem {
    /// parallel { ... } — single simultaneous pass.
    Parallel(Vec<Sub>),
    /// sequence { ... } rules and bare rules — sequential gsub passes
    /// (the Ruby adapter flattens sequence blocks into the stage).
    Sequential(Vec<Sub>),
    /// run stage.x / run map.<dep>.stage.x
    Run {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dep: Option<String>,
        stage: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reverse_run: Option<bool>,
    },
    /// A stdlib function application.
    Funcall(Funcall),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub name: String,
    pub items: Vec<StageItem>,
    /// Ruby `reverse_run:` at stage level (Group#reverse toggles it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverse_run: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct AliasDef {
    pub name: String,
    pub value: Item,
}

#[derive(Debug, Clone)]
pub struct Dependency {
    /// The located map name (`dependency "x"`).
    pub target: String,
    /// The `as` alias name; None = library import.
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tests {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<(String, String)>,
}

impl Tests {
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

/// A parsed, dependency-resolved map document.
pub struct Document {
    /// The map id (file stem; how `Interscript.transliterate` addresses it).
    pub name: String,
    pub system_code: String,
    pub aliases: BTreeMap<String, Item>,
    pub stages: BTreeMap<String, Stage>,
    /// ISC-WF-1 W1: the map's named rulesets, fully use-expanded at
    /// load time. Never executed directly (§3.2 — a ruleset is not a
    /// stage); only `use` splices their items into a stage.
    pub rulesets: BTreeMap<String, Stage>,
    /// Aliased dependencies (stage-run targets), keyed by alias.
    pub dep_aliases: BTreeMap<String, Rc<Document>>,
    /// Library imports (unaliased dependencies), loaded documents.
    pub imports: Vec<Rc<Document>>,
    pub tests: Tests,
    /// Raw metadata key/value text pairs (inert for transliteration).
    pub metadata: Vec<(String, String)>,
    /// ISC-WF-1 W3: the languages the map declares (`languages a b`).
    pub languages: Vec<String>,
    /// Phase-0 matcher cache: rules compiled to programs on first use
    /// and parallel plans per (group, language). Keys are the rule /
    /// group addresses, which are stable for the document's lifetime
    /// (stages are immutable once built); a reversed document owns
    /// fresh rules and therefore fresh entries.
    pub(crate) compiled: RefCell<Compiled>,
}

impl Document {
    /// `imported_stages` precedence without the clone: own stages,
    /// then the first import declaring the name.
    pub fn lookup_stage(&self, name: &str) -> Option<&Stage> {
        if let Some(stage) = self.stages.get(name) {
            return Some(stage);
        }
        self.imports.iter().find_map(|dep| dep.stages.get(name))
    }

    /// `imported_aliases` precedence without the clone: own aliases,
    /// then the first import declaring the name.
    pub fn lookup_alias_ref(&self, name: &str) -> Option<&Item> {
        if let Some(item) = self.aliases.get(name) {
            return Some(item);
        }
        self.imports.iter().find_map(|dep| dep.aliases.get(name))
    }

    /// `Interscript::Node::Document#imported_aliases`: each import
    /// dependency's own aliases merged UNDER the doc's own aliases.
    pub fn imported_aliases(&self) -> BTreeMap<String, Item> {
        let mut merged: BTreeMap<String, Item> = BTreeMap::new();
        for dep in &self.imports {
            for (k, v) in &dep.aliases {
                merged.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        for (k, v) in &self.aliases {
            merged.insert(k.clone(), v.clone());
        }
        merged
    }

    /// `imported_stages`: import deps' stages merged under own stages.
    pub fn imported_stages(&self) -> BTreeMap<String, Stage> {
        let mut merged: BTreeMap<String, Stage> = BTreeMap::new();
        for dep in &self.imports {
            for (k, v) in &dep.stages {
                merged.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        for (k, v) in &self.stages {
            merged.insert(k.clone(), v.clone());
        }
        merged
    }

    /// Look up an alias through the import chain (word context).
    pub fn lookup_alias(&self, name: &str) -> Option<Item> {
        self.lookup_alias_ref(name).cloned()
    }
}
