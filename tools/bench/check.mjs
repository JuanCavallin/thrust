#!/usr/bin/env node
// Validates the bench fixtures without a model (fixture.json v2, see FIXTURES.md).
//
//   node tools/bench/check.mjs [--root <fixtures dir>] [--fixture <name>]... [--jobs N]
//                              [--strict] [--json] [--keep]
//
// For each fixture: the metadata is complete and agrees with plan.json and solution/; the hidden
// tests fail on the untouched repo (the no-op, at least f2p of them failing) and all pass on
// repo/ + solution/ (the oracle), where the fixture's own tests pass too; the number of hidden
// tests run is hiddenCount; each criterion of a long fixture names hidden tests that the no-op
// fails. Hidden tests are copied in from the pristine hidden/ last, over anything the solution
// wrote. A fixture whose toolchain (python with pytest, cargo) is missing is skipped with the
// reason; --strict turns a skip into a failure. A v1 fixture (no `schema: 2`) is reported as
// legacy and not run.
//
// Exit 0 when nothing failed, 1 when a fixture failed (each line names the fixture and the
// reason), 2 on a usage error. No network, no model, nothing outside a temp dir is written.

import { spawn, spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { availableParallelism, tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));

const KINDS = ["clear-board", "clear-single", "boundary", "trap", "long"];
const ROUTES = ["single", "board"];
const PARSERS = ["junit", "cargo", "tap"];
const STRATA = ["waveWidth", "criticalPathShare", "estTotalMin", "coupling", "files", "loc", "f2p", "p2p"];

function usage(msg) {
  console.error(`check.mjs: ${msg}`);
  console.error("usage: check.mjs [--root dir] [--fixture name]... [--jobs n] [--strict] [--json] [--keep]");
  process.exit(2);
}

function parseArgs(argv) {
  const o = { root: join(here, "fixtures"), fixtures: [], jobs: Math.max(1, Math.min(4, Math.floor(availableParallelism() / 2))), strict: false, json: false, keep: false };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const val = () => {
      if (i + 1 >= argv.length) usage(`${a} needs a value`);
      return argv[++i];
    };
    if (a === "--root") o.root = resolve(val());
    else if (a === "--fixture") o.fixtures.push(val());
    else if (a === "--jobs") {
      o.jobs = Number(val());
      if (!Number.isInteger(o.jobs) || o.jobs < 1) usage("--jobs must be a positive integer");
    } else if (a === "--strict") o.strict = true;
    else if (a === "--json") o.json = true;
    else if (a === "--keep") o.keep = true;
    else usage(`unknown argument ${a}`);
  }
  return o;
}

// ---------------------------------------------------------------------------------------------
// Metadata

const isNum = (x) => typeof x === "number" && Number.isFinite(x);
const isInt = (x) => Number.isInteger(x) && x >= 0;
const isArgv = (x) => Array.isArray(x) && x.length > 0 && x.every((s) => typeof s === "string" && s.length > 0);

// Every problem with fixture.json alone, as short sentences.
export function metadataProblems(fx) {
  const p = [];
  if (fx.schema !== 2) p.push("schema must be 2");
  if (!KINDS.includes(fx.kind)) p.push(`kind must be one of ${KINDS.join("|")}`);
  if (!ROUTES.includes(fx.expectedRoute)) p.push(`expectedRoute must be single|board`);
  if (fx.kind === "clear-board" && fx.expectedRoute !== "board") p.push("a clear-board fixture expects route board");
  if (fx.kind === "clear-single" && fx.expectedRoute !== "single") p.push("a clear-single fixture expects route single");
  if (fx.kind === "boundary" && !(isNum(fx.tolerance) && fx.tolerance > 0 && fx.tolerance < 1)) p.push("a boundary fixture needs tolerance in (0, 1)");
  if (fx.kind === "trap" && !(typeof fx.trap === "string" && fx.trap.trim())) p.push("a trap fixture needs trap (what goes wrong)");
  const s = fx.strata;
  if (!s || typeof s !== "object") p.push("strata is missing");
  else {
    for (const k of STRATA) if (!isNum(s[k])) p.push(`strata.${k} is missing`);
    if (isNum(s.waveWidth) && !(isInt(s.waveWidth) && s.waveWidth >= 1)) p.push("strata.waveWidth must be a positive integer");
    if (isNum(s.criticalPathShare) && !(s.criticalPathShare > 0 && s.criticalPathShare <= 1)) p.push("strata.criticalPathShare must be in (0, 1]");
    if (isNum(s.coupling) && !(isInt(s.coupling) && s.coupling <= 100)) p.push("strata.coupling must be an integer 0..100");
    for (const k of ["files", "loc", "f2p", "p2p"]) if (isNum(s[k]) && !isInt(s[k])) p.push(`strata.${k} must be a non-negative integer`);
    if (s.f2p === 0) p.push("strata.f2p is 0: a fixture with no fail-to-pass test measures nothing");
    if (isInt(s.f2p) && isInt(s.p2p) && fx.hiddenCount !== s.f2p + s.p2p) p.push(`hiddenCount ${fx.hiddenCount} is not f2p + p2p (${s.f2p + s.p2p})`);
  }
  if (!(isInt(fx.hiddenCount) && fx.hiddenCount >= 1)) p.push("hiddenCount must be a positive integer");
  if (!isArgv(fx.own)) p.push("own must be a command (argv array)");
  if (!isArgv(fx.hidden)) p.push("hidden must be a command (argv array)");
  if (!PARSERS.includes(fx.parse)) p.push(`parse must be one of ${PARSERS.join("|")}`);
  if (fx.hiddenDest !== undefined && (typeof fx.hiddenDest !== "string" || fx.hiddenDest.includes(".."))) p.push("hiddenDest must be a relative path");
  const c = fx.caps;
  if (!c || !(isNum(c.maxWallSec) && c.maxWallSec > 0) || !(isNum(c.maxCostUsd) && c.maxCostUsd > 0)) p.push("caps.maxWallSec and caps.maxCostUsd must be positive numbers");
  if (fx.checkEnv !== undefined && (typeof fx.checkEnv !== "object" || Object.values(fx.checkEnv).some((v) => typeof v !== "string"))) p.push("checkEnv must map names to strings");
  if (fx.kind === "long") {
    if (!(isInt(fx.expectedTurns) && fx.expectedTurns >= 100)) p.push("a long fixture needs expectedTurns >= 100");
    if (!Array.isArray(fx.criteria) || fx.criteria.length < 8) p.push("a long fixture needs at least 8 criteria");
  }
  if (fx.criteria !== undefined) {
    if (!Array.isArray(fx.criteria)) p.push("criteria must be an array");
    else {
      const ids = new Set();
      const tests = new Set();
      for (const [i, cr] of fx.criteria.entries()) {
        if (!(typeof cr?.id === "string" && cr.id)) p.push(`criteria[${i}].id is missing`);
        else if (ids.has(cr.id)) p.push(`criteria id ${cr.id} is repeated`);
        else ids.add(cr.id);
        if (!(typeof cr?.text === "string" && cr.text)) p.push(`criteria[${i}].text is missing`);
        if (!(typeof cr?.hidden === "string" && cr.hidden)) p.push(`criteria[${i}].hidden (a hidden test id substring) is missing`);
        else if (tests.has(cr.hidden)) p.push(`criteria hidden ${cr.hidden} is shared: each criterion needs its own hidden test`);
        else tests.add(cr.hidden);
      }
    }
  }
  return p;
}

// Wave width, critical-path share and total work of a plan, on the estimate modes, as
// `thrust plan route` measures them.
export function planStrata(plan) {
  const tasks = plan?.tasks;
  if (!Array.isArray(tasks) || tasks.length === 0) throw new Error("plan.json has no tasks");
  const byKey = new Map();
  for (const t of tasks) {
    if (typeof t.key !== "string") throw new Error("plan.json has a task without a key");
    if (byKey.has(t.key)) throw new Error(`plan.json repeats task ${t.key}`);
    const mode = t.estimate?.mode;
    if (!isNum(mode) || mode <= 0) throw new Error(`plan task ${t.key} has no positive estimate.mode`);
    byKey.set(t.key, t);
  }
  const level = new Map();
  const finish = new Map();
  const visiting = new Set();
  const visit = (k) => {
    if (level.has(k)) return;
    if (visiting.has(k)) throw new Error(`plan.json has a dependency cycle at ${k}`);
    visiting.add(k);
    const t = byKey.get(k);
    let lv = 0;
    let start = 0;
    for (const d of t.dependsOnKeys ?? []) {
      if (!byKey.has(d)) throw new Error(`plan task ${k} depends on unknown ${d}`);
      visit(d);
      lv = Math.max(lv, level.get(d) + 1);
      start = Math.max(start, finish.get(d));
    }
    visiting.delete(k);
    level.set(k, lv);
    finish.set(k, start + t.estimate.mode);
  };
  for (const k of byKey.keys()) visit(k);
  const widths = new Map();
  for (const lv of level.values()) widths.set(lv, (widths.get(lv) ?? 0) + 1);
  const total = tasks.reduce((a, t) => a + t.estimate.mode, 0);
  const cp = Math.max(...finish.values());
  return { waveWidth: Math.max(...widths.values()), criticalPathShare: cp / total, estTotalMin: total, tasks: tasks.length };
}

function filesUnder(dir) {
  const out = [];
  const walk = (d) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      const p = join(d, e.name);
      if (e.isDirectory()) walk(p);
      else out.push(p);
    }
  };
  if (existsSync(dir)) walk(dir);
  return out;
}

const lines = (s) => s.replace(/\r\n/g, "\n").split("\n").filter((l) => l.trim() !== "");

// Files the solution writes, and lines it adds or changes over repo/ (a multiset line diff).
export function solutionSize(fixtureDir) {
  const sol = join(fixtureDir, "solution");
  const files = filesUnder(sol);
  let loc = 0;
  for (const f of files) {
    const rel = relative(sol, f);
    const before = join(fixtureDir, "repo", rel);
    const old = new Map();
    if (existsSync(before)) for (const l of lines(readFileSync(before, "utf8"))) old.set(l, (old.get(l) ?? 0) + 1);
    for (const l of lines(readFileSync(f, "utf8"))) {
      const n = old.get(l) ?? 0;
      if (n > 0) old.set(l, n - 1);
      else loc++;
    }
  }
  return { files: files.length, loc };
}

// Problems with the fixture's files and how its metadata agrees with them.
function layoutProblems(dir, fx) {
  const p = [];
  for (const f of ["plan.json", "request.md"]) if (!existsSync(join(dir, f))) p.push(`${f} is missing`);
  for (const d of ["repo", "hidden", "solution"]) if (filesUnder(join(dir, d)).length === 0) p.push(`${d}/ is missing or empty`);
  if (p.length) return p;
  let plan;
  try {
    plan = JSON.parse(readFileSync(join(dir, "plan.json"), "utf8"));
    const got = planStrata(plan);
    const s = fx.strata;
    if (got.waveWidth !== s.waveWidth) p.push(`strata.waveWidth ${s.waveWidth} but plan.json gives ${got.waveWidth}`);
    if (Math.abs(got.criticalPathShare - s.criticalPathShare) > 0.02) p.push(`strata.criticalPathShare ${s.criticalPathShare} but plan.json gives ${got.criticalPathShare.toFixed(3)}`);
    if (Math.abs(got.estTotalMin - s.estTotalMin) > 0.5) p.push(`strata.estTotalMin ${s.estTotalMin} but plan.json gives ${got.estTotalMin}`);
  } catch (e) {
    p.push(e.message);
  }
  const size = solutionSize(dir);
  if (size.files !== fx.strata.files) p.push(`strata.files ${fx.strata.files} but solution/ has ${size.files}`);
  if (Math.abs(size.loc - fx.strata.loc) > Math.max(5, fx.strata.loc * 0.1)) p.push(`strata.loc ${fx.strata.loc} but solution/ adds or changes ${size.loc} lines`);
  return p;
}

// ---------------------------------------------------------------------------------------------
// Running tests

const toolCache = new Map();
function have(cmd, args) {
  const k = `${cmd} ${args.join(" ")}`;
  if (!toolCache.has(k)) {
    const r = spawnSync(cmd, args, { encoding: "utf8", timeout: 60_000 });
    toolCache.set(k, !r.error && r.status === 0);
  }
  return toolCache.get(k);
}

// Why the fixture cannot run here, or null.
function missingToolchain(fx) {
  for (const argv of [fx.own, fx.hidden]) {
    const [cmd, ...rest] = argv;
    if (cmd === "node") continue;
    if (cmd === "cargo") {
      if (!have("cargo", ["--version"])) return "cargo is not installed";
    } else if (/^python3?$/.test(cmd) && rest[0] === "-m" && rest[1] === "pytest") {
      if (!have(cmd, ["-m", "pytest", "--version"])) return `${cmd} with pytest is not installed`;
    } else if (!have(cmd, ["--version"])) return `${cmd} is not installed`;
  }
  return null;
}

function exec(argv, cwd, env, timeoutSec) {
  return new Promise((done) => {
    let out = "";
    let child;
    try {
      child = spawn(argv[0], argv.slice(1), { cwd, env, shell: false, windowsHide: true });
    } catch (e) {
      done({ code: null, out: String(e), timedOut: false });
      return;
    }
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill();
    }, timeoutSec * 1000);
    child.stdout.on("data", (d) => (out += d));
    child.stderr.on("data", (d) => (out += d));
    child.on("error", (e) => (out += `\n${e.message}`));
    child.on("close", (code) => {
      clearTimeout(timer);
      done({ code, out, timedOut });
    });
  });
}

const unxml = (s) => s.replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, "&");

// Per-test results of one hidden run: [{ id, ok }]. A build or collection error gives no tests
// (cargo, tap) or failing ones (pytest's junit).
export function parseResults(parse, out, junitXml) {
  const tests = [];
  if (parse === "junit") {
    if (junitXml === null) return tests;
    const re = /<testcase\b([^>]*?)(\/>|>([\s\S]*?)<\/testcase>)/g;
    for (const m of junitXml.matchAll(re)) {
      const attr = (k) => unxml((m[1].match(new RegExp(`\\b${k}="([^"]*)"`)) ?? [])[1] ?? "");
      const body = m[3] ?? "";
      const ok = !/<(failure|error|skipped)\b/.test(body);
      tests.push({ id: `${attr("classname")}::${attr("name")}`, ok });
    }
  } else if (parse === "cargo") {
    for (const m of out.matchAll(/^test (\S+) \.\.\. (ok|FAILED|ignored)\s*$/gm)) tests.push({ id: m[1], ok: m[2] === "ok" });
  } else {
    // TAP from `node --test --test-reporter=tap`: top-level results only (no indentation).
    for (const m of out.matchAll(/^(not )?ok \d+ - (.*?)(\s+#\s*(SKIP|TODO).*)?$/gm)) tests.push({ id: m[2], ok: !m[1] && !m[3] });
  }
  return tests;
}

// Copies repo/ (and solution/) into a fresh dir, runs own (optionally) and the hidden tests.
// Each trial builds in its own target dir: copies keep the source files' mtimes, so a target
// shared with the no-op would take the solution's older-stamped sources as already built.
async function trial(dir, fx, work, name, withSolution, baseEnv, timeoutSec) {
  const cwd = join(work, name);
  const env = { ...baseEnv, CARGO_TARGET_DIR: join(work, `target-${name}`) };
  cpSync(join(dir, "repo"), cwd, { recursive: true });
  if (withSolution) cpSync(join(dir, "solution"), cwd, { recursive: true });
  let own = null;
  if (withSolution) own = await exec(fx.own, cwd, env, timeoutSec);
  cpSync(join(dir, "hidden"), join(cwd, fx.hiddenDest ?? "tests"), { recursive: true });
  const r = await exec(fx.hidden, cwd, env, timeoutSec);
  const xmlPath = join(cwd, "hidden-junit.xml");
  const xml = existsSync(xmlPath) ? readFileSync(xmlPath, "utf8") : null;
  const tests = parseResults(fx.parse, r.out, xml);
  return { own, run: r, tests, passed: tests.filter((t) => t.ok).length };
}

const tail = (s, n = 8) => s.trim().split("\n").slice(-n).join("\n");

async function checkFixture(name, root, o) {
  const dir = join(root, name);
  const res = { fixture: name, status: "ok", reasons: [] };
  const fail = (r) => {
    res.status = "fail";
    res.reasons.push(r);
    return res;
  };
  let fx;
  try {
    fx = JSON.parse(readFileSync(join(dir, "fixture.json"), "utf8"));
  } catch (e) {
    return fail(`fixture.json: ${e.message}`);
  }
  if (fx.schema === undefined || fx.schema === 1) {
    res.status = "legacy";
    res.reasons.push("fixture.json v1 (no schema 2, no solution/): not validated");
    return res;
  }
  const meta = metadataProblems(fx);
  if (meta.length) return Object.assign(fail(meta[0]), { reasons: meta });
  const layout = layoutProblems(dir, fx);
  if (layout.length) return Object.assign(fail(layout[0]), { reasons: layout });
  const missing = missingToolchain(fx);
  if (missing) {
    res.status = o.strict ? "fail" : "skip";
    res.reasons.push(missing);
    return res;
  }

  const work = mkdtempSync(join(tmpdir(), `thrust-check-${name}-`));
  try {
    const env = {
      ...process.env,
      CARGO_TERM_COLOR: "never",
      PYTHONDONTWRITEBYTECODE: "1",
      NO_COLOR: "1",
      ...(fx.checkEnv ?? {}),
    };
    const timeoutSec = fx.checkTimeoutSec ?? 300;
    const noop = await trial(dir, fx, work, "noop", false, env, timeoutSec);
    if (noop.run.timedOut) return fail(`no-op: hidden tests timed out after ${timeoutSec}s`);
    const failedNoop = fx.hiddenCount - noop.passed;
    if (noop.run.code === 0) return fail(`no-op: hidden tests pass on the untouched repo (${noop.passed}/${fx.hiddenCount})`);
    if (failedNoop < fx.strata.f2p) return fail(`no-op: ${noop.passed} hidden tests pass on the untouched repo, more than p2p ${fx.strata.p2p}`);
    const oracle = await trial(dir, fx, work, "oracle", true, env, timeoutSec);
    if (oracle.own.timedOut || oracle.run.timedOut) return fail(`oracle: tests timed out after ${timeoutSec}s`);
    if (oracle.own.code !== 0) return fail(`oracle: own tests fail on repo + solution:\n${tail(oracle.own.out)}`);
    if (oracle.run.code !== 0) return fail(`oracle: hidden tests fail on repo + solution (${oracle.passed}/${oracle.tests.length}):\n${tail(oracle.run.out)}`);
    if (oracle.tests.length !== fx.hiddenCount) return fail(`hiddenCount is ${fx.hiddenCount} but the hidden run has ${oracle.tests.length} tests`);
    if (oracle.passed !== fx.hiddenCount) return fail(`oracle: ${oracle.passed}/${fx.hiddenCount} hidden tests pass`);
    if (noop.tests.length > 0 && noop.passed !== fx.strata.p2p) return fail(`no-op: ${noop.passed} hidden tests pass on the untouched repo, p2p says ${fx.strata.p2p}`);
    for (const cr of fx.criteria ?? []) {
      const mine = oracle.tests.filter((t) => t.id.includes(cr.hidden));
      if (mine.length === 0) return fail(`criterion ${cr.id}: no hidden test matches ${cr.hidden}`);
      const before = noop.tests.filter((t) => t.id.includes(cr.hidden));
      if (before.length > 0 && before.every((t) => t.ok)) return fail(`criterion ${cr.id}: its hidden tests already pass on the untouched repo`);
    }
    res.noop = `${noop.passed}/${fx.hiddenCount}`;
    res.oracle = `${oracle.passed}/${fx.hiddenCount}`;
    return res;
  } catch (e) {
    return fail(`check error: ${e.message}`);
  } finally {
    if (o.keep) res.work = work;
    else rmSync(work, { recursive: true, force: true, maxRetries: 3 });
  }
}

async function main() {
  const o = parseArgs(process.argv.slice(2));
  if (!existsSync(o.root) || !statSync(o.root).isDirectory()) usage(`no fixtures dir ${o.root}`);
  const all = readdirSync(o.root, { withFileTypes: true }).filter((e) => e.isDirectory()).map((e) => e.name).sort();
  for (const f of o.fixtures) if (!all.includes(f)) usage(`no fixture ${f} under ${o.root}`);
  const names = o.fixtures.length ? o.fixtures : all;
  const results = new Array(names.length);
  let next = 0;
  const worker = async () => {
    while (next < names.length) {
      const i = next++;
      results[i] = await checkFixture(names[i], o.root, o);
      if (!o.json) report(results[i]);
    }
  };
  await Promise.all(Array.from({ length: Math.min(o.jobs, names.length) }, worker));
  const count = (s) => results.filter((r) => r.status === s).length;
  const summary = { ok: count("ok"), fail: count("fail"), skip: count("skip"), legacy: count("legacy"), results };
  if (o.json) console.log(JSON.stringify(summary, null, 2));
  else console.log(`check: ${summary.ok} ok, ${summary.fail} failed, ${summary.skip} skipped, ${summary.legacy} legacy`);
  process.exit(summary.fail ? 1 : 0);
}

function report(r) {
  const head = `${r.status.toUpperCase().padEnd(6)} ${r.fixture}`;
  if (r.status === "ok") console.log(`${head}: no-op ${r.noop}, oracle ${r.oracle}`);
  else console.log(`${head}: ${r.reasons.join("; ").split("\n").join(`\n${" ".repeat(7)}`)}`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main();
