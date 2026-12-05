// Smoke test of the transpiled kapsel-check-web bundle (REQ-KS-067):
//   node scripts/check-web-smoke.mjs BUNDLE_DIR
// BUNDLE_DIR holds the bundle's files (scripts/build-check-web.sh writes them
// to target/check-web/kapsel-check-web/, or extract kapsel-check-web.tar.gz).
// It runs check() on the cases of crates/kapsel-check-web/src/tests.rs and
// asserts the outcome and finding fields; with KAPSEL_BIN=path/to/kapsel it
// also compares the plan with the native binary on every committed check
// input. Exit 0 when every case holds.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const dir = resolve(process.argv[2] ?? "target/check-web/kapsel-check-web");
const { check } = await import(pathToFileURL(join(dir, "kapsel-check.js")).href);

// After the module (and its core wasm) has loaded, a check must not reach
// the network: any fetch from here on fails the test.
globalThis.fetch = () => {
  throw new Error("check() called fetch");
};

const PROFILE = JSON.stringify({
  schema: "zwinger.grants.v1",
  read: ["/usr"],
  write: ["/w"],
  deny_read: ["/w/.env"],
  deny_write: [],
  noexec: [],
  exec: [],
});

function run(command, grants) {
  const text = grants === undefined ? check(command) : check(command, grants);
  assert.equal(typeof text, "string");
  const r = JSON.parse(text);
  assert.equal(r.schema, "kapsel.check-web.v1", text);
  assert.ok(Array.isArray(r.findings), text);
  assert.equal(typeof r.diagnostics, "string", text);
  return r;
}

const cases = {
  "planned command"() {
    const r = run("echo hi > out.txt");
    assert.equal(r.outcome, "plan");
    assert.equal(r.plan.outcome, "plan");
    assert.equal(r.plan.schema, "kapsel.plan.v0");
    assert.deepEqual(r.plan.grants.write, ["out.txt"]);
    assert.equal(r.plan.diagnostics.schema, "kapsel.diag.v0");
    assert.deepEqual(r.findings, []);
    assert.equal(r.diagnostics, "");
    assert.equal(r.grants.source, "standalone");
    assert.deepEqual(r.grants.write, ["."]);
  },
  "refused command (KS-R001)"() {
    const r = run("cat x || true");
    assert.equal(r.outcome, "refused");
    assert.equal(r.plan.outcome, "refused");
    const f = r.findings[0];
    assert.equal(f.rule, "KS-R001");
    assert.equal(f.severity, "refuse");
    assert.equal(f.line, 1);
    assert.equal(f.col, 7);
    assert.equal(typeof f.help, "string");
    assert.ok(r.diagnostics.startsWith("error[KS-R001]: "), r.diagnostics);
    assert.ok(r.diagnostics.includes("--> -c:1:7"), r.diagnostics);
    assert.ok(!r.diagnostics.includes("\x1b"), "ANSI colour in diagnostics");
  },
  "parse error (KS-R000)"() {
    const r = run("echo ok\ngreet() { echo hi; }");
    assert.equal(r.outcome, "refused");
    assert.equal(r.findings[0].rule, "KS-R000");
    assert.equal(r.findings[0].line, 2);
    assert.equal(r.findings[0].col, 1);
    assert.ok(r.diagnostics.startsWith("error[KS-R000]: "), r.diagnostics);
  },
  "grants profile"() {
    const r = run("echo hi > out.txt", PROFILE);
    assert.equal(r.outcome, "plan");
    assert.deepEqual(r.grants, {
      source: "zwinger",
      read: ["/usr"],
      write: ["/w"],
      deny_read: ["/w/.env"],
      deny_write: [],
      noexec: [],
    });
    assert.deepEqual(r.plan, run("echo hi > out.txt").plan);
  },
  "invalid profile"() {
    const bad = PROFILE.replace('"exec":[]', '"exec":["/bin/sh"]');
    const r = run("echo hi", bad);
    assert.equal(r.outcome, "error");
    assert.deepEqual(Object.keys(r).sort(), ["diagnostics", "findings", "outcome", "schema"]);
    assert.deepEqual(r.findings, []);
    assert.ok(r.diagnostics.startsWith("kapsel: grants: `exec` is not empty"), r.diagnostics);
    assert.ok(r.diagnostics.includes("see `kapsel explain run:grants`"), r.diagnostics);
    for (const p of ["", "{", "[]"]) {
      assert.equal(run("echo hi", p).outcome, "error", JSON.stringify(p));
    }
  },
};

// With KAPSEL_BIN set to a native `kapsel` of the same commit: the bundle's
// `plan` equals `kapsel check --json -c TEXT` for every committed check input
// (the inputs of kapsel-cli's check_web_agrees test).
if (process.env.KAPSEL_BIN) {
  cases["plan equals native kapsel check --json on every committed input"] = () => {
    const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
    const td = join(root, "testdata/kapsel");
    const sh = (d) =>
      readdirSync(join(td, d))
        .filter((f) => f.endsWith(".sh"))
        .sort()
        .map((f) => join(td, d, f));
    const inputs = [];
    for (const id of readdirSync(join(td, "rules")).sort()) {
      for (const f of ["planted.sh", "control.sh"]) {
        const p = join(td, "rules", id, f);
        if (existsSync(p)) inputs.push(p);
      }
    }
    inputs.push(...sh("parse/accept"), ...sh("parse/refuse"), ...sh("errors/ci"), ...sh("corpus"));
    const cwd = mkdtempSync(join(tmpdir(), "check-web-"));
    const env = { ...process.env };
    delete env.ZWINGER_PROFILE;
    delete env.ZWINGER_GRANTS;
    const seen = { plan: 0, refused: 0 };
    for (const p of inputs) {
      const text = readFileSync(p, "utf8");
      const native = spawnSync(process.env.KAPSEL_BIN, ["check", "--json", "-c", text], {
        cwd,
        env,
        encoding: "utf8",
      });
      const want = JSON.parse(native.stdout);
      const got = run(text);
      assert.deepEqual(got.plan, want, p);
      assert.equal(got.outcome, want.outcome, p);
      assert.equal(native.status, want.outcome === "plan" ? 0 : 65, p);
      seen[want.outcome] += 1;
    }
    console.log(`     ${inputs.length} inputs: ${seen.plan} plans, ${seen.refused} refusals`);
    assert.ok(seen.plan >= 30 && seen.refused >= 30, JSON.stringify(seen));
  };
}

// After a trap (docs/check-web.md). Runs last: a trap leaves the instance
// unusable. A release bundle has no planted trap, so TRAP_COMMAND is checked
// like any command (control). A bundle built with CHECK_WEB_FEATURES=test-trap
// and run with CHECK_WEB_TRAP=1 traps on it (planted): the call throws, every
// later call on that instance throws "cannot enter component instance", and
// a fresh instance (the module imported again, as a new Web Worker would)
// works.
const TRAP_COMMAND = "kapsel-check-web-test-trap";
if (process.env.CHECK_WEB_TRAP === "1") {
  cases["after a trap the instance is unusable and a fresh one works"] = async () => {
    assert.throws(() => check(TRAP_COMMAND), /unreachable/);
    assert.throws(() => check("echo hi"), /cannot enter component instance/);
    const url = pathToFileURL(join(dir, "kapsel-check.js")).href + "?fresh";
    const fresh = await import(url);
    assert.equal(JSON.parse(fresh.check("echo hi")).outcome, "plan");
  };
} else {
  cases["the trap command does not trap in this build"] = () => {
    const r = run(TRAP_COMMAND);
    assert.ok(["plan", "refused"].includes(r.outcome), r.outcome);
    assert.equal(run("echo hi").outcome, "plan");
  };
}

const version = readFileSync(join(dir, "VERSION"), "utf8").trim();
let failed = 0;
for (const [name, fn] of Object.entries(cases)) {
  try {
    await fn();
    console.log(`ok   ${name}`);
  } catch (e) {
    failed += 1;
    console.log(`FAIL ${name}: ${e.message}`);
  }
}
console.log(`kapsel-check-web ${version}: ${Object.keys(cases).length - failed} ok, ${failed} failed`);
process.exit(failed === 0 ? 0 : 1);
