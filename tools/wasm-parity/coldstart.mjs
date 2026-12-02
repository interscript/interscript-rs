// wasm cold-start + footprint measurement — the same phase vocabulary as
// the four-runtime benchmark protocol (docs/benchmarks/PROTOCOL.md), run
// against the wasm build under Node, so the artifact-channel decision and
// the workerd size budget quote measured numbers instead of adjectives.
//
//   node tools/wasm-parity/coldstart.mjs [--pkg DIR] [--corpus FILE]
//
// Emits exactly one JSON object on stdout (the protocol's runner
// interface). Absolute numbers are host-dependent — quote them as
// same-session ratios against the native runner
// (`rs-bench --phase load`), never as cross-machine absolutes.

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(here, "../..");
const pkg = resolve(process.env.WASM_PKG ?? join(ROOT, "wasm"));

const PARITY_MAPS = [
  "iso-rus-Cyrl-Latn-9-2026",
  "alalc-ara-Arab-Latn-1997",
  "alalc-amh-Ethi-Latn-1997",
  "alalc-zho-Hani-Latn-2012",
  "bgnpcgn-ell-Grek-Latn-1962",
  "var-kor-Hang-Latn-mr-1939",
  "alalc-hye-Armn-Latn-2022",
  "un-mar-Deva-Latn-2016",
  "bgnpcgn-mkd-Cyrl-Latn-1981",
  "din-grc-Grek-Latn-31634-2011-t1",
];
const LARGEST_MAP = "acadsin-zho-Hani-Latn-2002";
const TINY_MAP = `system "T:tiny:1" { stage main { parallel { sub "a" "b" } } }`;

const iscrs = process.env.ISCRS ?? join(ROOT, "target/release/iscrs");
function pack(roots, file) {
  execFileSync(iscrs, ["bundle", "-o", file, ...roots], { cwd: ROOT, stdio: ["ignore", "ignore", "ignore"] });
  return readFileSync(file, "utf8");
}
const bundleOf = (json) => ({ format: "interscript-isc-bundle", version: 1, maps: { ...json } });

const mod = await import(join(pkg, "engine.js"));

// ---- phase init: compile + instantiate -----------------------------------
const bytes = readFileSync(join(pkg, "engine_bg.wasm"));
let t = performance.now();
const exports = mod.initSync({ module: bytes });
const init = { ms: performance.now() - t, memory_mib: mib(exports.memory.buffer.byteLength) };

// ---- phase grammar: the one-time .parg compile, isolated -----------------
// A pre-parsed artifact channel would not pay this at all — the grammar is
// compiled to parse maps, not to run them. This is the number that channel
// would save on top of the per-map parse.
t = performance.now();
new mod.Engine().loadBundle(JSON.stringify(bundleOf({ tiny: TINY_MAP })));
const grammar = { ms: performance.now() - t, memory_mib: mib(exports.memory.buffer.byteLength) };

// ---- phase subset: the 10 parity maps + closure --------------------------
const subsetJson = pack(PARITY_MAPS, join(ROOT, "target/cold-subset.json"));
t = performance.now();
const subsetEngine = new mod.Engine();
const subsetReport = subsetEngine.loadBundle(subsetJson);
const subset = {
  ms: performance.now() - t,
  maps: subsetReport.loaded,
  bytes: subsetJson.length,
  memory_mib: mib(exports.memory.buffer.byteLength),
};

// ---- phase corpus: everything -------------------------------------------
// `--maps N` loads only the first N corpus maps (sorted) in a FRESH process,
// which is how the memory curve was measured: wasm linear memory never
// shrinks, so a per-phase number is only meaningful as the first thing an
// isolate does.
const limit = Number(process.argv.includes("--maps") ? process.argv[process.argv.indexOf("--maps") + 1] : 0);
const corpusJson = pack([], join(ROOT, "target/cold-corpus.json"));
const corpusBundle = JSON.parse(corpusJson);
if (limit > 0) {
  // Dependency closure of the first N maps, so every map still builds.
  const keep = {};
  const queue = Object.keys(corpusBundle.maps).sort().slice(0, limit);
  while (queue.length) {
    const name = queue.pop();
    if (keep[name]) continue;
    keep[name] = corpusBundle.maps[name];
    for (const dep of mod.mapDependencies(corpusBundle.maps[name])) {
      if (!keep[dep]) queue.push(dep);
    }
  }
  corpusBundle.maps = keep;
}
t = performance.now();
const corpusEngine = new mod.Engine();
const corpusReport = corpusEngine.loadBundle(JSON.stringify(corpusBundle));
const corpusMs = performance.now() - t;
const corpus = {
  ms: +corpusMs.toFixed(0),
  requested: limit || "all",
  attempted: corpusReport.loaded + corpusReport.failed,
  loaded: corpusReport.loaded,
  failed: [...corpusReport.failures],
  bytes: JSON.stringify(corpusBundle).length,
  per_map_ms: +(corpusMs / corpusReport.loaded).toFixed(1),
  memory_mib: mib(exports.memory.buffer.byteLength),
};

// ---- phase throughput: warm, 200 docs x 5 loops --------------------------
// (--maps N is a load-only run: the curve does not need it)
const rows = [];
{
  const perMap = new Map();
  for (const line of readFileSync(join(ROOT, "tests/golden/isc-wf0.jsonl"), "utf8").split("\n")) {
    if (!line.trim()) continue;
    const v = JSON.parse(line);
    if (!PARITY_MAPS.includes(v.map)) continue;
    const n = perMap.get(v.map) ?? 0;
    if (n >= 20) continue;
    perMap.set(v.map, n + 1);
    rows.push(v);
  }
}
const chars = rows.reduce((n, r) => n + [...r.src].length, 0);
if (limit > 0) {
  process.stdout.write(`${JSON.stringify({ runtime: "wasm-node", wasm_bytes: bytes.length, init, grammar, subset, corpus }, null, 2)}\n`);
  process.exit(0);
}
t = performance.now();
const LOOPS = 5;
for (let i = 0; i < LOOPS; i++) for (const r of rows) corpusEngine.transliterate(r.map, r.src);
const warmMs = performance.now() - t;
const throughput = {
  docs: rows.length,
  chars,
  loops: LOOPS,
  docs_per_sec: +((rows.length * LOOPS) / (warmMs / 1000)).toFixed(1),
  chars_per_sec: +((chars * LOOPS) / (warmMs / 1000)).toFixed(0),
  ms_per_doc: +(warmMs / (rows.length * LOOPS)).toFixed(3),
};

// ---- phase peak: the largest single map, loaded then run once ------------
// (the protocol's peak phase: fresh registry, one map, one transliteration)
const peakJson = pack([LARGEST_MAP], join(ROOT, "target/cold-peak.json"));
const peakDoc = rows.reduce((a, b) => ([...a.src].length > [...b.src].length ? a : b));
t = performance.now();
const peakEngine = new mod.Engine();
peakEngine.loadBundle(peakJson);
peakEngine.transliterate(LARGEST_MAP, peakDoc.src);
const peak = {
  map: LARGEST_MAP,
  bundle_bytes: peakJson.length,
  ms: performance.now() - t,
  memory_mib: mib(exports.memory.buffer.byteLength),
};

process.stdout.write(
  `${JSON.stringify(
    {
      runtime: "wasm-node",
      version: mod.version(),
      wasm_bytes: bytes.length,
      init,
      grammar,
      subset,
      corpus,
      throughput,
      peak,
    },
    null,
    2,
  )}\n`,
);

function mib(bytes) {
  return +(bytes / 1048576).toFixed(1);
}
