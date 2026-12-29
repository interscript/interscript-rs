// Smoke test for the wasm-bindgen facade over the built module. The
// entries that return JS values (`transliterateEach` -> `string[]`,
// thrown errors as JS strings) cannot run under `cargo test` on the host
// target — wasm-bindgen's runtime is wasm32-only — so this drives the
// module `tools/wasm/build.sh` just built, the way a Node host does.
//
//   node tools/wasm/facade-smoke.mjs [OUT_DIR]

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

const out = resolve(process.argv[2] ?? "wasm");
const mod = await import(pathToFileURL(join(out, "engine.js")).href);
mod.initSync({ module: readFileSync(join(out, "engine_bg.wasm")) });

const EACH = `system "T:each:1" {
stage main {
  sub "X" any(["a", "b"])
  sub "Y" any(["c", "d"])
}
stage alt { sub "X" "z" }
}`;
const REV = `system "T:rev-Cyrl-Latn:1" {
stage main { sub "а" "a" }
stage alt { sub "б" "b" }
}`;

const engine = new mod.Engine();
engine.loadMap("each", EACH);
engine.loadMap("t-rev-Cyrl-Latn-1", REV);

// transliterateEach: Ruby enumeration order (first choice slowest), stage
// defaulting to `main`, and the language selection (undeclared = inert).
assert.deepEqual(engine.transliterateEach("each", "XY", "main"), ["ac", "ad", "bc", "bd"]);
assert.deepEqual(engine.transliterateEach("each", "XY"), ["ac", "ad", "bc", "bd"]);
assert.deepEqual(engine.transliterateEach("each", "XY", "alt"), ["zY"]);
assert.deepEqual(engine.transliterateEach("each", "XY", "main", "und"), ["ac", "ad", "bc", "bd"]);
let thrown;
try {
  engine.transliterateEach("each", "XY", "nope");
} catch (e) {
  thrown = e;
}
assert.match(String(thrown), /nope/);

// transliterateReverse: the document reversed; the reverse-name lookup
// serves the swapped code forward, and reverse mode on the swapped code
// is the CLI's load + reverse (reversed twice = forward).
assert.equal(engine.transliterateReverse("t-rev-Cyrl-Latn-1", "main", "a"), "а");
assert.equal(engine.transliterateReverse("t-rev-Cyrl-Latn-1", "alt", "b"), "б");
assert.equal(engine.transliterate("t-rev-Latn-Cyrl-1", "a"), "а");
assert.equal(engine.transliterateReverse("t-rev-Latn-Cyrl-1", "main", "а"), "a");

// The module-level functions run on the process-wide default engine.
mod.loadMap("each-default", EACH);
mod.loadMap("t-rev-default-Cyrl-Latn-1", REV);
assert.deepEqual(mod.transliterateEach("each-default", "XY", "main"), ["ac", "ad", "bc", "bd"]);
assert.equal(mod.transliterateReverse("t-rev-default-Cyrl-Latn-1", "main", "a"), "а");

console.log(`facade smoke: transliterateEach + transliterateReverse ok (version ${mod.version()})`);
