// Lays out the `@interscript/engine-wasm` npm package around a wasm-pack
// payload, and prints what will be published (file list, sizes, sha256 of
// the module) so a release log carries the identity of the binary.
//
//   node tools/wasm/prepare-pkg.mjs <OUT_DIR> [version]
//
// The manifest lives HERE, in the repo, as a reviewable object — not as an
// inline `node -e` string in a workflow. The generated dir is gitignored;
// this file is what a reviewer reads to know what ships.

import { createHash } from "node:crypto";
import { copyFileSync, existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(resolve(fileURLToPath(import.meta.url)));
const outDir = resolve(process.argv[2] ?? "wasm");
const version = process.argv[3];
if (!version) {
  console.error("usage: prepare-pkg.mjs <OUT_DIR> <version>");
  process.exit(2);
}

// The payload files wasm-pack emits for `--out-name engine`. `files` is
// allow-listed so nothing stray in the build dir can ship.
const PAYLOAD = ["engine.js", "engine_bg.wasm", "engine.d.ts", "engine_bg.wasm.d.ts"];

const missing = PAYLOAD.filter((f) => !existsSync(join(outDir, f)));
if (missing.length) {
  console.error(`prepare-pkg: missing wasm-pack output in ${outDir}: ${missing.join(", ")}`);
  process.exit(1);
}

const files = [...PAYLOAD, "README.md", ...(existsSync(join(outDir, "snippets")) ? ["snippets/*"] : [])];

const pkg = {
  name: "@interscript/engine-wasm",
  version,
  description:
    "Interscript ISC map engine compiled to WebAssembly — the interscript-rs runtime, source-string API (no fs, no env, no paths)",
  license: "BSD-3-Clause",
  type: "module",
  repository: {
    type: "git",
    url: "https://github.com/interscript/interscript-rs",
    directory: "tools/wasm",
  },
  homepage: "https://github.com/interscript/interscript-rs",
  bugs: "https://github.com/interscript/interscript-rs/issues",
  keywords: [
    "interscript",
    "transliteration",
    "isc",
    "wasm",
    "webassembly",
    "i18n",
    "rust",
  ],
  files,
  module: "engine.js",
  types: "engine.d.ts",
  exports: {
    ".": {
      types: "./engine.d.ts",
      default: "./engine.js",
    },
    "./package.json": "./package.json",
  },
  // The glue is the module's whole effect; the snippets dir (if any)
  // stays side-effectful so bundlers do not tree-shake it away.
  sideEffects: files.filter((f) => f.startsWith("snippets")),
};

writeFileSync(join(outDir, "package.json"), `${JSON.stringify(pkg, null, 2)}\n`);
copyFileSync(join(here, "README.md"), join(outDir, "README.md"));

// Report the publish set: the same numbers the release log and the
// size budget in the README quote.
let total = 0;
const rows = [];
for (const name of readdirSync(outDir).sort()) {
  const path = join(outDir, name);
  if (!statSync(path).isFile()) continue;
  const bytes = statSync(path).size;
  total += bytes;
  rows.push([name, bytes, createHash("sha256").update(readFileSync(path)).digest("hex")]);
}
for (const [name, bytes, sha] of rows) {
  console.log(`${String(bytes).padStart(9)}  ${sha}  ${name}`);
}
console.log(`${String(total).padStart(9)}  ${"".padEnd(64)}  total (uncompressed)`);
