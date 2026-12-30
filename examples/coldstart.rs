//! coldstart — the cold-start profiler (`interscript-rs#87`).
//!
//! The cold-start span is "fresh process -> first transliteration
//! result". Two modes, reporting wall time and process CPU time
//! (`CLOCK_PROCESS_CPUTIME_ID`: CPU time strips scheduler preemption on
//! a loaded host, so the proportions stay meaningful when wall time
//! cannot be quoted):
//!
//! * `coldstart --profile [--maps-repo ../maps] [--golden FILE] [--chars N]`
//!   in-process breakdown of the SOURCE path for the ten competitor
//!   benchmark groups (`interscript.github.io`
//!   `scripts/benchmarks/competitors/groups.mjs`): grammar init,
//!   `Runtime::load` (parse + build of the dependency closure, then
//!   split per map by walking the closure through the public
//!   `grammar::parse_isc` + `builder::build` entry points), and the
//!   first `transliterate` over a `--chars` (2000) character head of the
//!   group text.
//!
//! * `coldstart --one MAP --text-file FILE [--compiled ARTIFACT]`
//!   one map in this process (the unit of a fresh-process measurement:
//!   spawn one process per run). Without `--compiled` it times
//!   `Runtime::load` + first transliterate from the load path; with
//!   `--compiled` it times reading + parsing + preloading the
//!   precompiled bundle (`iscrs bundle --compiled`) + first
//!   transliterate. `out_hash` is an FNV-1a of the output so a
//!   source-run and a compiled-run can be compared byte for byte.
//!
//! * `coldstart --write-heads DIR` writes the ten group texts (the
//!   benchmark's group input head) for `--one --text-file`.
//!
//! * `coldstart --parse-only FILE.isc` times one source file's ISC
//!   parse and build in isolation.
//!
//! Emits JSON on stdout.

use interscript_rs::{grammar, locate, Runtime};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

/// The competitor benchmark's ten script groups (`groups.mjs`):
/// (id, source script, destination script, map).
const GROUPS: &[(&str, &str, &str, &str)] = &[
    ("cyrl", "Cyrl", "Latn", "iso-rus-Cyrl-Latn-9-2026"),
    ("grek", "Grek", "Latn", "din-grc-Grek-Latn-31634-2011-t1"),
    ("deva", "Deva", "Latn", "iso-san-Deva-Latn-15919-2026"),
    ("arab", "Arab", "Latn", "alalc-ara-Arab-Latn-1997"),
    ("hebr", "Hebr", "Latn", "iso-heb-Hebr-Latn-259-2-1994"),
    ("thai", "Thai", "Latn", "iso-tha-Thai-Latn-11940-1998"),
    ("hani", "Hani", "Latn", "odni-zho-Hani-Latn-2015"),
    ("hang", "Hang", "Latn", "var-kor-Hang-Latn-mr-1939"),
    ("geor", "Geor", "Latn", "iso-kat-Geor-Latn-9984-2026"),
    ("armn", "Armn", "Latn", "alalc-hye-Armn-Latn-2022"),
];

// ---------------------------------------------------------------------
// Clocks: (wall, process CPU)
// ---------------------------------------------------------------------

#[cfg(target_os = "macos")]
const CLOCK_PROCESS_CPUTIME_ID: i32 = 12;
#[cfg(all(unix, not(target_os = "macos")))]
const CLOCK_PROCESS_CPUTIME_ID: i32 = 2;

#[cfg(unix)]
#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

#[cfg(unix)]
extern "C" {
    fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
}

fn cpu_ns() -> u64 {
    #[cfg(unix)]
    {
        let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
        let rc = unsafe { clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
        if rc == 0 {
            return (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64);
        }
        0
    }
    #[cfg(not(unix))]
    {
        0
    }
}

struct Span(std::time::Instant, u64);

fn start() -> Span {
    Span(std::time::Instant::now(), cpu_ns())
}

impl Span {
    fn wall_ms(&self) -> f64 {
        self.0.elapsed().as_secs_f64() * 1000.0
    }
    fn cpu_ms(&self) -> f64 {
        (cpu_ns().saturating_sub(self.1)) as f64 / 1_000_000.0
    }
}

fn r3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// FNV-1a of the output — lets a source run and a compiled run be
/// compared for byte equality.
fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn load_path(maps_repo: &str) -> Vec<PathBuf> {
    let base = PathBuf::from(maps_repo);
    vec![base.join("maps"), base.join("libs")]
}

/// The group text head, built like the competitor harness: every golden
/// row whose map contains `-<src>-<dst>-`, unique `src`s joined by
/// `\n`, repeated to at least `chars` characters, then cut to `chars`.
fn group_head(golden: &str, src: &str, dst: &str, chars: usize) -> String {
    let tag = format!("-{src}-{dst}-");
    let mut seen = BTreeSet::new();
    let mut base = String::new();
    for line in golden.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(line).expect("golden row json");
        let map = v["map"].as_str().unwrap_or("");
        if !map.contains(&tag) {
            continue;
        }
        let s = v["src"].as_str().unwrap_or("");
        if seen.insert(s.to_string()) {
            if !base.is_empty() {
                base.push('\n');
            }
            base.push_str(s);
        }
    }
    let base_len = base.chars().count();
    if base_len == 0 {
        return String::new();
    }
    let reps = chars.div_ceil(base_len).max(1);
    let mut text = String::with_capacity(base.len() * reps);
    for i in 0..reps {
        if i > 0 {
            text.push('\n');
        }
        text.push_str(&base);
    }
    text.chars().take(chars).collect()
}

struct Timed {
    parse_w: f64,
    parse_c: f64,
    build_w: f64,
    build_c: f64,
}

/// The `Runtime::load_forward` pipeline, instrumented: parse and build
/// timed per map over the dependency closure.
fn walk_closure(
    lp: &[PathBuf],
    map_id: &str,
    docs: &mut BTreeMap<String, Rc<interscript_rs::Document>>,
    per_map: &mut BTreeMap<String, Timed>,
) -> interscript_rs::Result<()> {
    if docs.contains_key(map_id) {
        return Ok(());
    }
    let path = locate::locate(lp, map_id)?;
    let source = locate::read_map(&path)?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(map_id).to_string();
    let t = start();
    let tree = grammar::parse_isc(&source).map_err(|(offset, expected)| {
        interscript_rs::Error::Parse { map: stem.clone(), offset, expected }
    })?;
    let parse_w = t.wall_ms();
    let parse_c = t.cpu_ms();
    let targets = interscript_rs::builder::dependency_targets(&tree);
    let mut imports = Vec::new();
    let mut dep_docs = BTreeMap::new();
    for (target, alias) in targets {
        walk_closure(lp, &target, docs, per_map)?;
        let dep = docs.get(&target).cloned().unwrap();
        match alias {
            Some(name) => {
                dep_docs.insert(name, dep);
            }
            None => imports.push(dep),
        }
    }
    let t = start();
    let doc = Rc::new(interscript_rs::builder::build(&tree, &stem, &imports, &dep_docs)?);
    let build_w = t.wall_ms();
    let build_c = t.cpu_ms();
    per_map.insert(stem.clone(), Timed { parse_w, parse_c, build_w, build_c });
    docs.insert(map_id.to_string(), doc);
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let val = |flag: &str| -> Option<String> {
        args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1).cloned())
    };
    let maps_repo = val("--maps-repo").unwrap_or_else(|| "../maps".into());
    let lp = load_path(&maps_repo);
    let chars: usize = val("--chars").and_then(|s| s.parse().ok()).unwrap_or(2000);
    let golden_path = val("--golden").unwrap_or_else(|| "tests/golden/isc-wf0.jsonl".into());

    if let Some(dir) = val("--write-heads") {
        let golden = std::fs::read_to_string(&golden_path).expect("golden jsonl");
        std::fs::create_dir_all(&dir).expect("heads dir");
        for (id, src, dst, map) in GROUPS {
            let head = group_head(&golden, src, dst, chars);
            std::fs::write(std::path::Path::new(&dir).join(format!("{id}.txt")), &head)
                .expect("write head");
            eprintln!("{id}\t{map}\t{} chars", head.chars().count());
        }
        return;
    }

    if has("--grammar-init") {
        let t = start();
        let ok = grammar::parse_isc(r#"system "T:tiny:1" { stage main { parallel { sub "a" "b" } } }"#)
            .is_ok();
        println!(
            "{{\"grammar_init_wall_ms\":{:.3},\"grammar_init_cpu_ms\":{:.3},\"ok\":{}}}",
            r3(t.wall_ms()),
            r3(t.cpu_ms()),
            ok
        );
        return;
    }

    if let Some(f) = val("--parse-only") {
        let source = std::fs::read_to_string(&f).expect("source");
        let gi = start();
        let _ = grammar::parse_isc(r#"system "T:tiny:1" { stage main { parallel { sub "a" "b" } } }"#);
        let ginit = gi.cpu_ms();
        let t = start();
        let tree = grammar::parse_isc(&source).expect("parse");
        let wall = t.wall_ms();
        let cpu = t.cpu_ms();
        let bt = start();
        let doc = interscript_rs::builder::build(&tree, "x", &[], &BTreeMap::new()).expect("build");
        println!(
            "{{\"file\":{:?},\"bytes\":{},\"lines\":{},\"grammar_init_cpu_ms\":{:.1},\"parse_wall_ms\":{:.1},\"parse_cpu_ms\":{:.1},\"build_cpu_ms\":{:.1},\"stages\":{}}}",
            f,
            source.len(),
            source.lines().count(),
            r3(ginit),
            r3(wall),
            r3(cpu),
            r3(bt.cpu_ms()),
            doc.stages.len()
        );
        return;
    }

    if has("--one") {
        let map = val("--one").expect("--one MAP");
        let text = match val("--text-file") {
            Some(f) => {
                let raw = std::fs::read_to_string(&f).expect("text file");
                raw.chars().take(chars).collect::<String>()
            }
            None => val("--text").unwrap_or_default(),
        };
        let compiled = val("--compiled");
        let rt = Runtime::new(lp);
        let (artifact_bytes, read_c, parse_preload_c) = match &compiled {
            Some(path) => {
                let tr = start();
                let json = std::fs::read_to_string(path).expect("compiled bundle");
                let bytes = json.len();
                let read_c = tr.cpu_ms();
                let tp = start();
                let report = rt.preload_compiled_json(&json).expect("parse compiled bundle");
                assert!(report.is_ok(), "preload: {:?}", report.failed);
                (bytes, read_c, tp.cpu_ms())
            }
            None => (0, 0.0, 0.0),
        };
        let t0 = start();
        let load = rt.load(&map);
        let load_w = t0.wall_ms();
        let load_c = t0.cpu_ms();
        let (ok, out_len, out_hash, first_w, first_c, err) = match load {
            Ok(_) => {
                let t1 = start();
                match rt.transliterate(&map, &text) {
                    Ok(out) => {
                        let fw = t1.wall_ms();
                        let fc = t1.cpu_ms();
                        (true, out.chars().count(), fnv(&out), fw, fc, None)
                    }
                    Err(e) => (
                        false,
                        0,
                        String::new(),
                        t1.wall_ms(),
                        t1.cpu_ms(),
                        Some(e.to_string()),
                    ),
                }
            }
            Err(e) => (false, 0, String::new(), 0.0, 0.0, Some(e.to_string())),
        };
        println!(
            "{{\"map\":{:?},\"compiled\":{},\"artifact_bytes\":{},\"artifact_read_cpu_ms\":{:.2},\"artifact_parse_preload_cpu_ms\":{:.2},\"load_wall_ms\":{:.2},\"load_cpu_ms\":{:.2},\"first_wall_ms\":{:.2},\"first_cpu_ms\":{:.2},\"total_cpu_ms\":{:.2},\"total_wall_ms\":{:.2},\"ok\":{},\"out_len\":{},\"out_hash\":{:?},\"error\":{}}}",
            map,
            compiled.is_some(),
            artifact_bytes,
            r3(read_c),
            r3(parse_preload_c),
            r3(load_w),
            r3(load_c),
            r3(first_w),
            r3(first_c),
            r3(read_c + parse_preload_c + load_c + first_c),
            r3(load_w + first_w),
            ok,
            out_len,
            out_hash,
            match err {
                Some(e) => format!("{:?}", e),
                None => "null".to_string(),
            }
        );
        return;
    }

    // --profile: in-process, grammar init isolated first.
    let gi = start();
    let _ = grammar::parse_isc(r#"system "T:tiny:1" { stage main { parallel { sub "a" "b" } } }"#);
    let grammar_w = gi.wall_ms();
    let grammar_c = gi.cpu_ms();

    let golden = std::fs::read_to_string(&golden_path).expect("golden jsonl");
    let mut rows = Vec::new();
    for (id, src, dst, map) in GROUPS {
        let head = group_head(&golden, src, dst, chars);
        let t0 = start();
        let rt = Runtime::new(lp.clone());
        let load = rt.load(map);
        let load_w = t0.wall_ms();
        let load_c = t0.cpu_ms();
        let (ok, out_len, first_w, first_c, err) = match &load {
            Ok(_) => {
                let t1 = start();
                match rt.transliterate(map, &head) {
                    Ok(out) => (true, out.chars().count(), t1.wall_ms(), t1.cpu_ms(), None),
                    Err(e) => (false, 0, t1.wall_ms(), t1.cpu_ms(), Some(e.to_string())),
                }
            }
            Err(e) => (false, 0, 0.0, 0.0, Some(e.to_string())),
        };
        let mut docs: BTreeMap<String, Rc<interscript_rs::Document>> = BTreeMap::new();
        let mut per_map = BTreeMap::new();
        let walk = walk_closure(&lp, map, &mut docs, &mut per_map);
        let deps: Vec<serde_json::Value> = per_map
            .iter()
            .map(|(name, t)| {
                serde_json::json!({
                    "map": name,
                    "parse_wall_ms": r3(t.parse_w),
                    "parse_cpu_ms": r3(t.parse_c),
                    "build_wall_ms": r3(t.build_w),
                    "build_cpu_ms": r3(t.build_c),
                })
            })
            .collect();
        rows.push(serde_json::json!({
            "group": id,
            "map": map,
            "head_chars": head.chars().count(),
            "grammar_init_wall_ms": r3(grammar_w),
            "grammar_init_cpu_ms": r3(grammar_c),
            "load_wall_ms": r3(load_w),
            "load_cpu_ms": r3(load_c),
            "first_wall_ms": r3(first_w),
            "first_cpu_ms": r3(first_c),
            "total_wall_ms": r3(load_w + first_w),
            "total_cpu_ms": r3(load_c + first_c),
            "ok": ok,
            "out_len": out_len,
            "error": err,
            "closure_maps": per_map.len(),
            "walk_error": walk.as_ref().err().map(|e| e.to_string()),
            "per_map": deps,
        }));
    }
    println!("{}", serde_json::to_string_pretty(&rows).unwrap());
}
