// wasm parity harness — the SAME `engine_bg.wasm` binary run under Node, a
// headless Chromium and workerd, against the native CLI, on a fixed subset
// of the frozen golden capture. One row at a time, byte for byte.
//
//   node tools/wasm-parity/parity.mjs all [--pkg DIR] [--iscrs PATH]
//   node tools/wasm-parity/parity.mjs native | node | browser | workerd
//
// Every runner returns the same shape ({runner, rows, timings}); the
// DRIVER hashes them, so there is exactly one sha implementation and the
// comparison is not "two hashes agree" but "these bytes are equal".
//
// The row set is derived, never committed: the first 20 golden rows of
// each of the 10 maps below (200 rows exactly — every map carries at
// least 20), taken from the frozen capture in file order. The maps are chosen for coverage, not convenience — scripts
// (Han, Ethiopic, Arabic, Greek, Cyrillic, Armenian, Devanagari, Hangul),
// dependency shapes (a library import, an aliased map dependency and a
// two-level chain), and the stdlib funcalls (compose/downcase) that need
// the Unicode normalization tables.
//
// Cost of a run: native is one CLI process per row (map re-parsed every
// time — that is the number the artifact-channel section quotes), so
// `all` takes a few seconds.

import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(here, "../..");
const GOLDEN = join(ROOT, "tests/golden/isc-wf0.jsonl");
const MAPS = [join(ROOT, "../maps/maps"), join(ROOT, "../maps/libs")];

const ROWS_PER_MAP = 20;
export const PARITY_MAPS = [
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

const require = createRequire(import.meta.url);

// ----------------------------------------------------------------------
// The row set
// ----------------------------------------------------------------------

/// The recorded subset: first `ROWS_PER_MAP` golden rows per map.
export function rows() {
  const perMap = new Map();
  const out = [];
  for (const line of readFileSync(GOLDEN, "utf8").split("\n")) {
    if (!line.trim()) continue;
    const v = JSON.parse(line);
    if (!PARITY_MAPS.includes(v.map)) continue;
    const n = perMap.get(v.map) ?? 0;
    if (n >= ROWS_PER_MAP) continue;
    perMap.set(v.map, n + 1);
    out.push({ map: v.map, src: v.src, golden: v.out });
  }
  const missing = PARITY_MAPS.filter((m) => !perMap.has(m));
  if (missing.length) throw new Error(`no golden rows for: ${missing.join(", ")}`);
  return out;
}

/// The bundle the wasm runners load: the 10 maps plus their dependency
/// closure, exactly as `iscrs bundle` packs it.
function bundlePath() {
  const cached = join(ROOT, "target/parity-bundle.json");
  const iscrs = process.env.ISCRS ?? join(ROOT, "target/release/iscrs");
  execFileSync(iscrs, ["bundle", "-o", cached, ...PARITY_MAPS], {
    cwd: ROOT,
    stdio: ["ignore", "ignore", "ignore"],
  });
  return cached;
}

/// One sha for a row stream: `map \t src \t out \n`, UTF-8.
export function sha(rows) {
  const hash = createHash("sha256");
  for (const r of rows) hash.update(`${r.map}\t${r.src}\t${r.out}\n`, "utf8");
  return hash.digest("hex");
}

// ----------------------------------------------------------------------
// Native: the CLI, one process per row
// ----------------------------------------------------------------------

function runNative() {
  const iscrs = process.env.ISCRS ?? join(ROOT, "target/release/iscrs");
  const out = [];
  const start = performance.now();
  for (const r of rows()) {
    const t = performance.now();
    // No shell: the rows carry quotes, newlines and combining marks.
    const text = execFileSync(
      iscrs,
      ["transliterate", r.map, r.src, ...MAPS.flatMap((d) => ["--maps", d])],
      { encoding: "utf8", maxBuffer: 1 << 26 },
    );
    out.push({ ...r, out: text.replace(/\n$/, ""), ms: performance.now() - t });
  }
  return { runner: "native", rows: out, wallMs: performance.now() - start };
}

// ----------------------------------------------------------------------
// Node: initSync with pre-read bytes
// ----------------------------------------------------------------------

function pkgDir() {
  const dir = process.env.WASM_PKG ?? join(ROOT, "wasm");
  return resolve(dir);
}

async function loadNodeWasm() {
  const dir = pkgDir();
  const mod = await import(join(dir, "engine.js"));
  const t = performance.now();
  const exports = mod.initSync({ module: readFileSync(join(dir, "engine_bg.wasm")) });
  return { mod, exports, initMs: performance.now() - t, dir };
}

async function runNode() {
  const { mod, exports, initMs, dir } = await loadNodeWasm();
  const json = readFileSync(bundlePath(), "utf8");

  const engine = new mod.Engine();
  const t0 = performance.now();
  const report = engine.loadBundle(json);
  const loadMs = performance.now() - t0;
  if (report.failed) {
    throw new Error(`bundle did not load clean: ${report.failures.join(" | ")}`);
  }

  const out = [];
  const start = performance.now();
  for (const r of rows()) {
    const t = performance.now();
    const text = engine.transliterate(r.map, r.src);
    out.push({ ...r, out: text, ms: performance.now() - t });
  }
  return {
    runner: "node",
    rows: out,
    wallMs: performance.now() - start,
    wasmBytes: readFileSync(join(dir, "engine_bg.wasm")).length,
    initMs,
    loadMs,
    mapsLoaded: report.loaded,
    memoryBytes: exports.memory.buffer.byteLength,
  };
}

// ----------------------------------------------------------------------
// Browser: headless Chromium, the page loading the module over http
// ----------------------------------------------------------------------

async function runBrowser() {
  const dir = pkgDir();
  const type = { ".js": "text/javascript", ".wasm": "application/wasm", ".html": "text/html" };
  // The page is generated in memory: the package dir stays exactly what
  // `npm pack` ships (the harness must not add files to it).
  // The named sync init — the default export is the async bootstrap, which
  // takes `{module_or_path}` and fetches on its own.
  const html = `<!doctype html><meta charset="utf-8"><title>parity</title>
<script type="module">
  import { initSync, Engine } from "/engine.js";
  const bytes = await (await fetch("/engine_bg.wasm")).arrayBuffer();
  initSync({ module: bytes });
  window.Engine = Engine;
</script>`;
  const server = createServer((req, res) => {
    if (req.url === "/") {
      res.writeHead(200, { "content-type": "text/html" });
      res.end(html);
      return;
    }
    const name = req.url.slice(1);
    try {
      const body = readFileSync(join(dir, name));
      res.writeHead(200, { "content-type": type[name.slice(name.lastIndexOf("."))] ?? "text/plain" });
      res.end(body);
    } catch {
      res.writeHead(404).end("not found");
    }
  });
  await new Promise((ok) => server.listen(0, "127.0.0.1", ok));
  const port = server.address().port;

  const { chromium } = require(process.env.PLAYWRIGHT ?? "playwright");
  const browser = await chromium.launch();
  let result;
  try {
    const page = await browser.newPage();
    await page.goto(`http://127.0.0.1:${port}/`, { waitUntil: "networkidle" });
    // The module script sets window.Engine once the glue is initialized.
    await page.waitForFunction(() => window.Engine, undefined, { timeout: 30000 });
    result = await page.evaluate(async ({ json, rows }) => {
      const engine = new window.Engine();
      const t0 = performance.now();
      const report = engine.loadBundle(json);
      const loadMs = performance.now() - t0;
      if (report.failed) throw new Error(`bundle did not load clean: ${report.failures}`);
      const out = rows.map((r) => {
        const t = performance.now();
        const text = engine.transliterate(r.map, r.src);
        return { ...r, out: text, ms: performance.now() - t };
      });
      return { runner: "browser", rows: out, loadMs, mapsLoaded: report.loaded };
    }, { json: readFileSync(bundlePath(), "utf8"), rows: rows() });
    result.userAgent = await page.evaluate(() => navigator.userAgent);
  } finally {
    await browser.close();
    server.close();
  }
  return result;
}

// ----------------------------------------------------------------------
// workerd: wrangler dev, if a wrangler is around
// ----------------------------------------------------------------------

async function runWorkerd() {
  const candidates = [
    process.env.WRANGLER,
    join(ROOT, "../api/node_modules/.bin/wrangler"),
  ].filter(Boolean);
  const wrangler = candidates.find((p) => existsSync(p));
  if (!wrangler) {
    return { runner: "workerd", skipped: "no wrangler (set WRANGLER=/path/to/wrangler)" };
  }

  // A throwaway worker in a temp dir: import the pkg files verbatim, answer
  // one POST with all rows. The wasm reaches the isolate through a bundle
  // rule, i.e. the way a real worker ships it.
  const tmp = mkdtempSync(join(tmpdir(), "parity-workerd-"));
  const dir = pkgDir();
  mkdirSync(join(tmp, "pkg"));
  for (const f of ["engine.js", "engine_bg.wasm"]) copyFileSync(join(dir, f), join(tmp, "pkg", f));
  writeFileSync(
    join(tmp, "wrangler.jsonc"),
    JSON.stringify(
      {
        name: "parity",
        main: "worker.mjs",
        compatibility_date: "2026-01-01",
        rules: [{ type: "CompiledWasm", globs: ["**/*.wasm"] }],
      },
      null,
      2,
    ),
  );
  writeFileSync(
    join(tmp, "worker.mjs"),
    `import { initSync, Engine } from "./pkg/engine.js";
import wasm from "./pkg/engine_bg.wasm";
export default {
  async fetch(request, env) {
    initSync({ module: wasm });
    const engine = new Engine();
    const { json, rows } = await request.json();
    const t0 = Date.now();
    const report = engine.loadBundle(json);
    const loadMs = Date.now() - t0;
    if (report.failed) return new Response("bundle: " + report.failures.join("|"), { status: 500 });
    const out = rows.map((r) => ({ ...r, out: engine.transliterate(r.map, r.src) }));
    return Response.json({ runner: "workerd", rows: out, loadMs, mapsLoaded: report.loaded });
  },
};`,
  );

  const port = 8787 + Math.floor(Math.random() * 400);
  const child = spawn(wrangler, ["dev", "--port", String(port), "--ip", "127.0.0.1"], {
    cwd: tmp,
    stdio: ["ignore", "pipe", "pipe"],
  });
  let log = "";
  child.stdout.on("data", (d) => (log += d));
  child.stderr.on("data", (d) => (log += d));
  try {
    const url = `http://127.0.0.1:${port}/`;
    for (let i = 0; i < 120; i++) {
      await sleep(500);
      try {
        const res = await fetch(url, { method: "HEAD" });
        if (res.status < 500) break;
      } catch {
        /* not up yet */
      }
    }
    const res = await fetch(url, {
      method: "POST",
      body: JSON.stringify({ json: readFileSync(bundlePath(), "utf8"), rows: rows() }),
    });
    if (!res.ok) throw new Error(`workerd responded ${res.status}: ${await res.text()}`);
    return await res.json();
  } finally {
    child.kill("SIGTERM");
    await sleep(300);
    rmSync(tmp, { recursive: true, force: true });
    if (process.env.WRANGLER_DEBUG) process.stderr.write(log);
  }
}

// ----------------------------------------------------------------------
// Driver
// ----------------------------------------------------------------------

const RUNNERS = { native: runNative, node: runNode, browser: runBrowser, workerd: runWorkerd };

async function main() {
  const which = process.argv[2] ?? "all";
  if (which === "rows") {
    process.stdout.write(`${JSON.stringify(rows(), null, 2)}\n`);
    return;
  }
  const names = which === "all" ? Object.keys(RUNNERS) : [which];
  if (names.some((n) => !RUNNERS[n])) {
    process.stderr.write(`unknown runner (native|node|browser|workerd|all): ${which}\n`);
    process.exit(2);
  }

  const results = [];
  for (const name of names) {
    process.stderr.write(`running ${name}...\n`);
    const result = await RUNNERS[name]();
    results.push(result);
    if (result.skipped) {
      process.stdout.write(`${name}: SKIPPED (${result.skipped})\n`);
      continue;
    }
    const digest = sha(result.rows);
    process.stdout.write(
      `${name}: ${digest}  rows=${result.rows.length}` +
        `  wall=${(result.wallMs ?? 0).toFixed(0)}ms` +
        (result.loadMs ? `  bundleLoad=${result.loadMs.toFixed(0)}ms` : "") +
        (result.initMs ? `  init=${result.initMs.toFixed(0)}ms` : "") +
        (result.memoryBytes ? `  wasmMemory=${(result.memoryBytes / 1048576).toFixed(1)}MiB` : "") +
        "\n",
    );
  }

  const runnable = results.filter((r) => r.rows);
  if (runnable.length > 1) {
    const base = runnable[0];
    let bad = 0;
    for (const other of runnable.slice(1)) {
      for (let i = 0; i < base.rows.length; i++) {
        const a = base.rows[i];
        const b = other.rows[i];
        if (a.out !== b.out) {
          bad++;
          if (bad <= 5) {
            process.stdout.write(
              `MISMATCH ${other.runner}[${i}] ${a.map} ${JSON.stringify(a.src)}\n` +
                `  ${base.runner}: ${JSON.stringify(a.out)}\n` +
                `  ${other.runner}: ${JSON.stringify(b.out)}\n`,
            );
          }
        }
      }
    }
    const digests = new Set(runnable.map((r) => sha(r.rows)));
    process.stdout.write(
      bad === 0 && digests.size === 1
        ? `PARITY OK: ${base.rows.length} rows byte-identical across ${runnable.map((r) => r.runner).join(", ")}\n`
        : `PARITY FAILED: ${bad} mismatched rows, ${digests.size} distinct shas\n`,
    );
    if (bad || digests.size > 1) process.exitCode = 1;
  }
}

const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));

await main();
