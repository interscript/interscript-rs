//! Detector — `Interscript.detect` (interscript-ruby detector.rb) and
//! TS `detectInMaps` parity: which map best explains `source` →
//! `destination`?
//!
//! Every candidate map is run over `source`; each result is scored by
//! Levenshtein distance to `destination` and the candidates rank
//! ascending. A map that fails to load or execute is skipped (Ruby's
//! `rescue`; TS's `InterscriptError` skip) — one bad map must not kill
//! the ranking.

use crate::engine::Engine;
use crate::interpreter::Runtime;
use crate::locate::list_system_maps;

/// One ranked candidate: map id and its Levenshtein distance to the
/// destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub map: String,
    pub distance: usize,
}

/// Levenshtein edit distance over Unicode scalar values (insert /
/// delete / substitute = 1). Two-row DP, O(m·n) time, O(n) space.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a == b {
        return 0;
    }
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    // Iterate over the longer string, keep the row over the shorter.
    let (outer, inner) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut prev: Vec<usize> = (0..=inner.len()).collect();
    let mut curr = vec![0usize; inner.len() + 1];
    for (i, ca) in outer.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in inner.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[inner.len()]
}

/// Glob match where `*` is the only wildcard (`Dir[]` / the TS
/// `globToRegExp` translation: every other character is literal).
pub fn glob_matches(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = name.chars().collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while si < s.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if pi < p.len() && p[pi] == s[si] {
            pi += 1;
            si += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn rank(mut out: Vec<Detection>) -> Vec<Detection> {
    out.sort_by(|a, b| a.distance.cmp(&b.distance).then_with(|| a.map.cmp(&b.map)));
    out
}

impl Runtime {
    /// `Interscript.detect(source, destination, multiple: true)` over
    /// the load path's system maps. `map_pattern` filters candidate ids
    /// (`*` wildcard; `None` = every map). Maps that fail to load or run
    /// are skipped.
    pub fn detect(
        &self,
        source: &str,
        destination: &str,
        map_pattern: Option<&str>,
    ) -> Vec<Detection> {
        let names = list_system_maps(self.load_path());
        let mut out = Vec::new();
        for map in names {
            if let Some(pat) = map_pattern {
                if !glob_matches(pat, &map) {
                    continue;
                }
            }
            if let Ok(try_dest) = self.transliterate(&map, source) {
                out.push(Detection {
                    distance: levenshtein(&try_dest, destination),
                    map,
                });
            }
        }
        rank(out)
    }
}

impl Engine {
    /// The detector over the maps the engine holds (TS
    /// `detectInMaps`'s `loader.loadedMaps()` candidate set).
    pub fn detect(
        &self,
        source: &str,
        destination: &str,
        map_pattern: Option<&str>,
    ) -> Vec<Detection> {
        let mut out = Vec::new();
        for map in self.map_names() {
            if let Some(pat) = map_pattern {
                if !glob_matches(pat, &map) {
                    continue;
                }
            }
            if let Ok(try_dest) = self.transliterate(&map, source) {
                out.push(Detection {
                    distance: levenshtein(&try_dest, destination),
                    map,
                });
            }
        }
        rank(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_basics() {
        assert_eq!(levenshtein("", ""), 0);
        assert_eq!(levenshtein("abc", "abc"), 0);
        assert_eq!(levenshtein("", "abc"), 3);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("flaw", "lawn"), 2);
    }

    #[test]
    fn glob_matches_star_only() {
        assert!(glob_matches("*", "anything"));
        assert!(glob_matches("ala*", "alalc-bul-Cyrl-Latn-1997"));
        assert!(!glob_matches("ala*", "odni-rus-Cyrl-Latn-2015"));
        assert!(glob_matches("*-Cyrl-Latn-*", "odni-rus-Cyrl-Latn-2015"));
        assert!(glob_matches("exact", "exact"));
        assert!(!glob_matches("exact", "exactly"));
        assert!(glob_matches("a*b*c", "axxbyyc"));
    }
}
