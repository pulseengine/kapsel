// Transpiles the kapsel-check-web component to an ES module with jco's
// library (@bytecodealliance/jco-transpile, pinned by package-lock.json),
// the code path of `jco transpile`, without the jco CLI and its tree:
//   node scripts/check-web/transpile.mjs COMPONENT.wasm OUT_DIR
// The options are the CLI's for `jco transpile COMPONENT --name kapsel-check
// -o OUT_DIR --map ...` (jco 1.42.0, cmd/transpile.js prepOpts and
// typegen-options.js): every WASI namespace the component imports maps to the
// shipped ./preview2-shim/ module.

import { transpile, writeFiles } from "@bytecodealliance/jco-transpile";

const [component, outDir] = process.argv.slice(2);
if (!component || !outDir) {
  console.error("usage: transpile.mjs COMPONENT.wasm OUT_DIR");
  process.exit(2);
}

const { files, imports } = await transpile(component, {
  name: "kapsel-check",
  outDir,
  map: {
    "wasi:cli/*": "./preview2-shim/cli.js#*",
    "wasi:clocks/*": "./preview2-shim/clocks.js#*",
    "wasi:io/*": "./preview2-shim/io.js#*",
    "wasi:random/*": "./preview2-shim/random.js#*",
  },
  // As jco 1.42.0's CLI sets them (component errors wrapped; the
  // non-breaking type-generation defaults).
  noComponentErrorWrapping: false,
  nominalResources: false,
  asyncImportsMayReturnSync: false,
  typedErrorClasses: false,
  separateInterfaceTypes: false,
  optionalResultPayloads: false,
});
await writeFiles(files);
console.log(`transpile: ${Object.keys(files).length} files, imports: ${imports.join(", ")}`);
