//! Map resolution over the load path — `Interscript.locate` parity:
//! for every directory, try `.isc` (ISC maps), then `.iml`
//! (character-set libraries), then `.imp` (legacy Ruby DSL; not
//! supported here).
//!
//! Also the packer side of the source-string artifact channel:
//! [`collect_bundle`] turns a load path into the self-contained
//! [`Bundle`](crate::engine::Bundle) that `Engine::load_bundle` (and the
//! wasm build over it) reads — the one place a filesystem is involved in
//! that path.

use crate::engine::{dependencies, Bundle};
use crate::error::{Error, Result};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub fn locate(load_path: &[PathBuf], map_name: &str) -> Result<PathBuf> {
    for dir in load_path {
        for ext in ["isc", "iml", "imp"] {
            let candidate = dir.join(format!("{map_name}.{ext}"));
            if candidate.is_file() {
                if ext == "imp" {
                    return Err(Error::Unsupported(format!(
                        "legacy .imp map {map_name:?} (Ruby DSL); only .isc/.iml run in slice 1"
                    )));
                }
                return Ok(candidate);
            }
        }
    }
    Err(Error::MapNotFound(map_name.to_string()))
}

pub fn read_map(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| Error::Io(format!("{}: {e}", path.display())))
}

/// Default load path: $ISCRS_MAPS (colon-separated), falling back to
/// the sibling Interscript maps checkout (`../maps/maps` +
/// `../maps/libs`, relative to the working directory).
pub fn default_load_path() -> Vec<PathBuf> {
    if let Ok(env) = std::env::var("ISCRS_MAPS") {
        return std::env::split_paths(&env).collect();
    }
    let mut out = Vec::new();
    for rel in ["maps/maps", "maps/libs"] {
        for base in [".", "..", "../.."] {
            let candidate = Path::new(base).join(rel);
            if candidate.is_dir() {
                out.push(candidate);
                break;
            }
        }
    }
    out
}

/// Build a map bundle from a load path: `roots` plus every dependency
/// they declare, transitively. `roots` empty means every `.isc`/`.iml`
/// file on the load path.
///
/// Sources are read verbatim (no reformatting, no normalization), so a
/// bundle carries exactly what the filesystem runtime would have parsed:
/// same bytes in, same bytes out. A dependency that resolves to nothing
/// on the load path is an error naming it — a bundle that shipped a map
/// without its library fails at transliteration time with a much less
/// useful message.
pub fn collect_bundle(load_path: &[PathBuf], roots: &[String]) -> Result<Bundle> {
    let mut queue: Vec<String> =
        if roots.is_empty() { list_maps(load_path) } else { roots.to_vec() };
    let mut bundle = Bundle::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let path = locate(load_path, &name)?;
        let source = read_map(&path)?;
        for (target, _) in dependencies(&source)? {
            if !seen.contains(&target) {
                queue.push(target);
            }
        }
        bundle.insert(&name, &source);
    }
    Ok(bundle)
}

/// Every `.isc`/`.iml` file stem on the load path, sorted within a
/// directory, earlier directories shadowing later ones for the same stem
/// — the same precedence `locate` applies.
fn list_maps(load_path: &[PathBuf]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for dir in load_path {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        let mut stems: Vec<String> = Vec::new();
        for entry in entries.into_iter().flatten() {
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else { continue };
            if ext != "isc" && ext != "iml" {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
            stems.push(stem.to_string());
        }
        stems.sort();
        for stem in stems {
            if seen.insert(stem.clone()) {
                names.push(stem);
            }
        }
    }
    names
}

/// System map ids on the load path — `.isc` files outside a `libs`
/// directory: `Interscript.maps(libraries: false)` parity, the
/// detector's candidate set. Precedence is `list_maps`'s (earlier
/// directories shadow later ones).
pub fn list_system_maps(load_path: &[PathBuf]) -> Vec<String> {
    list_maps(load_path)
        .into_iter()
        .filter(|name| match locate(load_path, name) {
            Ok(path) => {
                path.extension().and_then(|e| e.to_str()) == Some("isc")
                    && !path.components().any(|c| c.as_os_str() == "libs")
            }
            Err(_) => false,
        })
        .collect()
}
