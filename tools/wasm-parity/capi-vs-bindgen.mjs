// C-ABI vs wasm-bindgen, byte for byte — the direct comparison between the
// two facades of the same module.
//
// `tests/wasm_capi.rs` drives the C exports in wasmtime and, with
// ISCRS_CAPI_DUMP set, records what it produced:
//
//   target/iscrs-capi-random-rows.jsonl   {map, src, out} — the random-input leg
//   target/iscrs-capi-golden.tsv          map \t src \t out — the golden-capture leg
//
// This script replays those exact rows through the wasm-bindgen glue (the
// same engine_bg.wasm, `initSync`, Node) and compares. An engine error is a
// value on both sides (`\0error:<message>`, the tests/golden_capture.rs
// convention), so error paths compare like outputs.
//
//   node tools/wasm-parity/capi-vs-bindgen.mjs random [--pkg DIR]
//   node tools/wasm-parity/capi-vs-bindgen.mjs golden [--pkg DIR] [--iscrs PATH]
//
// `golden` also hashes the 200-row subset tools/wasm-parity/parity.mjs
// records (first 20 golden rows of each of its 10 maps, in file order) over
// the C-ABI stream AND over the bindgen stream — the same sha as the four
// runner rows in parity.mjs, so a fifth host joins that table.
//
// Run the Rust leg first:
//   ISCRS_CAPI_DUMP=1 cargo test --no-default-features --features capi --test wasm_capi

import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(here, "../..");
const pkgDir = resolve(process.argv.includes("--pkg") ? process.argv[process.argv.indexOf("--pkg") + 1] : join(ROOT, "wasm"));
const iscrs = process.env.ISCRS ?? join(ROOT, "target/release/iscrs");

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
const ROWS_PER_MAP = 20;

/// The vendored corpus (tests/corpus) as a bundle — what the random leg loaded.
function vendoredBundle() {
  const dir = join(ROOT, "tests/corpus");
  const maps = {};
  for (const name of readdirSync(dir).filter((f) => f.endsWith(".isc")).sort()) {
    maps[name.slice(0, -4)] = readFileSync(join(dir, name), "utf8");
  }
  return JSON.stringify({ format: "interscript-isc-bundle", version: 1, maps });
}

/// The whole load path as one bundle — what the golden leg loaded — packed
/// by the CLI exactly as tests/wasm_capi.rs packs it (`collect_bundle`).
function corpusBundle() {
  const cached = join(ROOT, "target/capi-corpus-bundle.json");
  execFileSync(iscrs, ["bundle", "-o", cached, "--maps", join(ROOT, "../maps/maps"), "--maps", join(ROOT, "../maps/libs")], {
    cwd: ROOT,
    stdio: ["ignore", "ignore", "ignore"],
  });
  return readFileSync(cached, "utf8");
}

/// The wasm-pack payload dir (default ./wasm, tools/wasm/build.sh output).
function glueDir() {
  for (const f of ["engine.js", "engine_bg.wasm"]) {
    if (!existsSync(join(pkgDir, f))) throw new Error(`no wasm-pack payload at ${pkgDir} (${f}); run tools/wasm/build.sh`);
  }
  return pkgDir;
}

function readRows(mode) {
  if (mode === "random") {
    const path = join(ROOT, "target/iscrs-capi-random-rows.jsonl");
    if (!existsSync(path)) throw new Error(`no ${path}; run the Rust leg with ISCRS_CAPI_DUMP=1`);
    return readFileSync(path, "utf8").split("\n").filter((l) => l.trim()).map((l) => JSON.parse(l));
  }
  const path = join(ROOT, "target/iscrs-capi-golden.tsv");
  if (!existsSync(path)) throw new Error(`no ${path}; run the Rust leg with ISCRS_CAPI_DUMP=1 (needs the maps sibling)`);
  // `map \t src \t out \n`: src AND out may hold tabs and newlines, so a
  // row's end is the next row's known head (from the golden capture's
  // (map, src) pairs, in file order), not the next newline.
  const golden = readFileSync(join(ROOT, "tests/golden/isc-wf0.jsonl"), "utf8").split("\n").filter((l) => l.trim()).map((l) => JSON.parse(l));
  const stream = readFileSync(path, "utf8");
  const rows = [];
  let pos = 0;
  for (const [i, v] of golden.entries()) {
    const head = `${v.map}\t${v.src}\t`;
    if (!stream.startsWith(head, pos)) throw new Error(`golden stream out of order at ${pos} (${v.map})`);
    pos += head.length;
    let end;
    if (i + 1 < golden.length) {
      const nextHead = `\n${golden[i + 1].map}\t${golden[i + 1].src}\t`;
      end = stream.indexOf(nextHead, pos);
      if (end < 0) throw new Error(`cannot find the end of row ${i} (${v.map})`);
    } else {
      end = stream.length - 1;
    }
    rows.push({ map: v.map, src: v.src, out: stream.slice(pos, end) });
    pos = end + 1;
  }
  return rows;
}

/// The engine's message from a wasm-bindgen throw: `into_js` throws a
/// plain JS string (`JsValue::from_str`), not an Error object.
function thrown(e) {
  return typeof e === "string" ? e : (e?.message ?? String(e));
}

/// The parity.mjs subset rule, over an ordered row stream.
function paritySha(rows) {
  const perMap = new Map();
  const hash = createHash("sha256");
  let n = 0;
  for (const r of rows) {
    if (!PARITY_MAPS.includes(r.map)) continue;
    const count = perMap.get(r.map) ?? 0;
    if (count >= ROWS_PER_MAP) continue;
    perMap.set(r.map, count + 1);
    hash.update(`${r.map}\t${r.src}\t${r.out}\n`, "utf8");
    n++;
  }
  return { sha: hash.digest("hex"), rows: n };
}

async function main() {
  const mode = process.argv[2] ?? "random";
  if (mode !== "random" && mode !== "golden") {
    process.stderr.write("usage: capi-vs-bindgen.mjs random|golden [--pkg DIR]\n");
    process.exit(2);
  }
  const rows = readRows(mode);
  const json = mode === "random" ? vendoredBundle() : corpusBundle();

  // initSync with pre-read bytes — the Node boot path of tools/wasm/README.md.
  const dir = glueDir();
  const mod = await import(join(dir, "engine.js"));
  mod.initSync({ module: readFileSync(join(dir, "engine_bg.wasm")) });
  const engine = new mod.Engine();
  const report = engine.loadBundle(json);
  if (mode === "random" && report.failed) {
    throw new Error(`vendored bundle did not load clean: ${report.failures.join(" | ")}`);
  }
  process.stderr.write(`${mode}: ${report.loaded} maps loaded through the bindgen glue${report.failed ? ` (${report.failed} reported, as in the corpus)` : ""}\n`);

  let bad = 0;
  let errors = 0;
  for (const [i, r] of rows.entries()) {
    let out;
    try {
      out = engine.transliterate(r.map, r.src);
    } catch (e) {
      errors++;
      out = `\0error:${thrown(e)}`;
    }
    if (out !== r.out) {
      bad++;
      if (bad <= 5) {
        process.stdout.write(
          `MISMATCH [${i}] ${r.map} ${JSON.stringify(r.src)}\n  capi:    ${JSON.stringify(r.out)}\n  bindgen: ${JSON.stringify(out)}\n`,
        );
      }
    }
  }
  process.stdout.write(
    `${mode}: ${rows.length} rows, ${bad} mismatches between the C ABI (wasmtime) and the wasm-bindgen glue (Node); ${errors} engine errors as values\n`,
  );
  if (mode === "golden") {
    const capi = paritySha(rows);
    const bindgenRows = rows.map((r) => ({ ...r, out: (() => { try { return engine.transliterate(r.map, r.src); } catch (e) { return `\0error:${thrown(e)}`; } })() }));
    const bindgen = paritySha(bindgenRows);
    process.stdout.write(`parity.mjs subset — capi:    ${capi.sha}  rows=${capi.rows}\n`);
    process.stdout.write(`parity.mjs subset — bindgen: ${bindgen.sha}  rows=${bindgen.rows}\n`);
    if (capi.sha !== bindgen.sha) bad++;
  }
  process.stdout.write(bad === 0 ? `C-ABI vs bindgen OK: ${rows.length} rows byte-identical\n` : `C-ABI vs bindgen FAILED: ${bad} mismatches\n`);
  if (bad) process.exitCode = 1;
}

await main();
