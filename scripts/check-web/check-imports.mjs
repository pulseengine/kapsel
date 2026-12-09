// Every module load in the kapsel-check-web bundle is on an allowlist
// (REQ-KS-067):
//   node scripts/check-web/check-imports.mjs BUNDLE_DIR
// Scans each .js file under BUNDLE_DIR for static `import ... from`,
// side-effect `import "x"`, `export ... from` and dynamic `import(...)`.
//
// - kapsel-check.js may import ./preview2-shim/{cli,clocks,io,random}.js, and
//   may contain one dynamic import, exactly `import("node:fs/promises")`:
//   jco's Node.js branch for reading the core wasm, taken only when
//   globalThis.process.versions.node is set (a browser fetches instead).
// - preview2-shim/*.js may import ./NAME.js where NAME.js is shipped next to
//   it.
// Anything else (another specifier, a non-literal dynamic import) fails with
// exit 1 and names the file and the specifier.

import { readdirSync, readFileSync, existsSync } from "node:fs";
import { join, relative, dirname, basename } from "node:path";

const dir = process.argv[2];
if (!dir) {
  console.error("usage: check-imports.mjs BUNDLE_DIR");
  process.exit(2);
}

const MAIN_STATIC = new Set([
  "./preview2-shim/cli.js",
  "./preview2-shim/clocks.js",
  "./preview2-shim/io.js",
  "./preview2-shim/random.js",
]);
const MAIN_DYNAMIC = new Set(['import("node:fs/promises")']);

function jsFiles(d) {
  const out = [];
  for (const e of readdirSync(d, { withFileTypes: true })) {
    const p = join(d, e.name);
    if (e.isDirectory()) out.push(...jsFiles(p));
    else if (e.name.endsWith(".js") || e.name.endsWith(".mjs")) out.push(p);
  }
  return out.sort();
}

const bad = [];
let checked = 0;
for (const file of jsFiles(dir)) {
  const rel = relative(dir, file);
  const src = readFileSync(file, "utf8");
  const isMain = rel === "kapsel-check.js";
  const isShim = dirname(rel) === "preview2-shim";

  const statics = [];
  // import ... from "x" / export ... from "x" (the clause may span lines)
  for (const m of src.matchAll(/\b(import|export)\b(?:[^"'`;()]|\n)*?\bfrom\s*(["'])([^"'\n]*)\2/g)) {
    statics.push(m[3]);
  }
  // import "x" (side effect only)
  for (const m of src.matchAll(/(?:^|[;\n])\s*import\s*(["'])([^"'\n]*)\1/g)) {
    statics.push(m[2]);
  }
  for (const s of statics) {
    checked += 1;
    let ok = false;
    if (isMain) ok = MAIN_STATIC.has(s);
    else if (isShim) ok = /^\.\/[A-Za-z0-9_-]+\.js$/.test(s) && existsSync(join(dirname(file), basename(s)));
    if (!ok) bad.push(`${rel}: import from ${JSON.stringify(s)}`);
  }

  // Dynamic imports: the whole call text `import( ... )` must be allowlisted.
  for (const m of src.matchAll(/\bimport\s*\(/g)) {
    checked += 1;
    const start = m.index;
    let depth = 0;
    let end = -1;
    for (let i = start + m[0].length - 1; i < src.length; i++) {
      if (src[i] === "(") depth += 1;
      else if (src[i] === ")" && --depth === 0) {
        end = i + 1;
        break;
      }
    }
    const call = end < 0 ? src.slice(start, start + 80) : src.slice(start, end);
    const norm = call.replace(/\s+/g, "").replace(/'/g, '"');
    if (!(isMain && MAIN_DYNAMIC.has(norm))) bad.push(`${rel}: dynamic ${call}`);
  }
}

if (bad.length) {
  console.error("check-imports: module loads outside the allowlist:");
  for (const b of bad) console.error(`  ${b}`);
  process.exit(1);
}
console.log(`check-imports: ${checked} module loads, all on the allowlist`);
