#!/usr/bin/env node
// End-to-end benchmark of a thrust board run against one native Claude Code session.
//
//   node tools/bench/bench.mjs --arm thrust|native|auto [--fixture textstats] [--workers 2]
//                              [--thrust <exe>] [--out <dir>] [--label <text>]
//
// Each run copies tools/bench/fixtures/<fixture>/repo into a fresh git repo under --out
// (default: <tmp>/thrust-bench), runs one arm, then scores the result with the fixture's hidden
// tests (never visible to the run). One JSON line per run is appended to <out>/results.jsonl.
//
// - thrust: an isolated THRUST_BOARD_DB, `board create plan.json --mode worktree --approval
//   auto`, `board start`, `thrust run --workers N`; the score runs on the target branch (main).
// - native: `claude -p <request.md>` in the repo with the person's own Claude Code setup,
//   edits accepted, Bash allowed in its throwaway repo (as a thrust worker's gate allows inside its
//   worktree), and the same isolation and tool set as a thrust worker, so neither arm loads the
//   person's plugins, hooks or user CLAUDE.md; the score runs on the working tree.
//
// Spends plan usage: never part of CI.

import { spawnSync, spawn } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, writeFileSync, appendFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { DatabaseSync } from "node:sqlite";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..", "..");

function args(argv) {
  const o = { fixture: "textstats", workers: "2", out: join(tmpdir(), "thrust-bench"), label: "" };
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i].replace(/^--/, "");
    o[k] = argv[++i];
  }
  if (!["thrust", "native", "auto"].includes(o.arm)) {
    console.error("usage: bench.mjs --arm thrust|native|auto [--fixture f] [--workers n] [--out dir]");
    process.exit(2);
  }
  o.thrust ??= join(root, "target", "release", process.platform === "win32" ? "thrust.exe" : "thrust");
  return o;
}

function run(cmd, argv, opts = {}) {
  const r = spawnSync(cmd, argv, { encoding: "utf8", maxBuffer: 256 << 20, ...opts });
  if (r.error) throw r.error;
  return r;
}

function git(cwd, ...a) {
  const r = run("git", a, { cwd });
  if (r.status !== 0) throw new Error(`git ${a.join(" ")}: ${r.stderr}`);
  return r.stdout.trim();
}

// A fresh repo with the fixture committed on main, LF endings kept.
function makeRepo(fixtureDir, dir) {
  mkdirSync(dir, { recursive: true });
  cpSync(join(fixtureDir, "repo"), dir, { recursive: true });
  git(dir, "init", "-q", "-b", "main");
  git(dir, "config", "core.autocrlf", "false");
  git(dir, "config", "user.name", "bench");
  git(dir, "config", "user.email", "bench@localhost");
  git(dir, "add", "-A");
  git(dir, "commit", "-qm", "fixture");
}

// The fixture's own tests, then its hidden tests, in a clean copy of `ref` (or of the working
// tree). Hidden passed / total, by the fixture's parser: pytest's junit XML or cargo's
// `test result:` line. A build or collection error scores as nothing passed.
function score(repo, fixtureDir, ref, scoreDir) {
  const fx = JSON.parse(readFileSync(join(fixtureDir, "fixture.json"), "utf8"));
  if (ref) {
    run("git", ["worktree", "add", "-q", "--detach", scoreDir, ref], { cwd: repo });
  } else {
    cpSync(repo, scoreDir, { recursive: true, filter: (p) => !/[\\/](\.git|target)([\\/]|$)/.test(p) });
  }
  const opts = { cwd: scoreDir, timeout: 600_000, env: { ...process.env, CARGO_TARGET_DIR: join(scoreDir, "target") } };
  const own = run(fx.own[0], fx.own.slice(1), opts);
  cpSync(join(fixtureDir, "hidden"), join(scoreDir, "tests"), { recursive: true });
  const r = run(fx.hidden[0], fx.hidden.slice(1), opts);
  let passed = 0;
  if (fx.parse === "junit") {
    const xml = join(scoreDir, "hidden-junit.xml");
    if (existsSync(xml)) {
      const m = readFileSync(xml, "utf8").match(/<testsuite [^>]*>/)?.[0] ?? "";
      const n = (k) => Number((m.match(new RegExp(`${k}="(\\d+)"`)) ?? [])[1] ?? 0);
      passed = Math.max(0, n("tests") - n("failures") - n("errors") - n("skipped"));
    }
  } else {
    const m = `${r.stdout}\n${r.stderr}`.match(/test result: \w+\. (\d+) passed/);
    passed = m ? Number(m[1]) : 0;
  }
  return {
    hiddenPassed: passed,
    hiddenTotal: fx.hiddenCount,
    ownTestsGreen: own.status === 0,
    hiddenTail: `${r.stdout}\n${r.stderr}`.trim().split("\n").slice(-6).join("\n"),
  };
}

function thrustArm(o, fixtureDir, dir) {
  const repo = join(dir, "repo");
  makeRepo(fixtureDir, repo);
  const env = { ...process.env, THRUST_BOARD_DB: join(dir, "board.sqlite") };
  const T = (a, extra = {}) => run(o.thrust, a, { cwd: repo, env, ...extra });
  // `--effort`: every task of the plan gets it, as a planner would set it.
  let planPath = join(fixtureDir, "plan.json");
  if (o.effort) {
    const plan = JSON.parse(readFileSync(planPath, "utf8"));
    for (const t of plan.tasks) t.effort = o.effort;
    planPath = join(dir, "plan.json");
    writeFileSync(planPath, JSON.stringify(plan, null, 2));
  }
  const created = T(["board", "create", planPath, "--mode", "worktree", "--approval", "auto", "--title", "bench", "--json"]);
  if (created.status !== 0) throw new Error(`board create: ${created.stderr}`);
  const board = JSON.parse(created.stdout).board.id;
  const started = T(["board", "start", "--board", board]);
  if (started.status !== 0) throw new Error(`board start: ${started.stderr}`);
  const t0 = Date.now();
  return new Promise((done) => {
    const child = spawn(o.thrust, ["run", "--board", board, "--workers", o.workers], { cwd: repo, env });
    let out = "";
    let err = "";
    child.stdout.on("data", (d) => (out += d));
    child.stderr.on("data", (d) => (err += d));
    child.on("close", (code) => {
      const wallSec = (Date.now() - t0) / 1000;
      writeFileSync(join(dir, "run.stdout.txt"), out);
      writeFileSync(join(dir, "run.stderr.txt"), err);
      const report = JSON.parse(T(["board", "report", "--board", board, "--json"]).stdout);
      writeFileSync(join(dir, "report.json"), JSON.stringify(report, null, 2));
      const db = JSON.parse(T(["db", "check", "--json"]).stdout || "{}");
      const refusals = JSON.parse(T(["gate", "refusals", "--json"]).stdout || "{}");
      writeFileSync(join(dir, "refusals.json"), JSON.stringify(refusals, null, 2));
      const show = JSON.parse(T(["board", "show", "--board", board, "--json"]).stdout);
      const statuses = {};
      for (const t of show.tasks) statuses[t.key] = t.status;
      const sessions = sessionsOf(env.THRUST_BOARD_DB);
      const fixTasks = report.fix?.fixTasks ?? 0;
      const notDone = Object.values(statuses).filter((s) => s !== "done").length;
      const errors = {
        runExit: code === 0 ? 0 : 1,
        tasksNotDone: notDone,
        failed: report.totals?.failed ?? 0,
        fixTasks,
        gateRetried: report.totals?.retried ?? 0,
        dbErrors: (db.errors ?? []).length,
        gateRefusals: refusals.total ?? 0,
        sessionsNotDone: sessions.filter((x) => x.outcome !== "done").length,
      };
      done({
        board,
        runExit: code,
        boardStatus: show.board.status,
        statuses,
        wallSec,
        tokens: report.tokens,
        sessions,
        errors,
        score: score(repo, fixtureDir, "main", join(dir, "score")),
      });
    });
  });
}

// Every headless session of the run, from the isolated DB (read-only).
function sessionsOf(dbPath) {
  const db = new DatabaseSync(dbPath, { readOnly: true });
  try {
    return db
      .prepare(
        `SELECT t.key, s.outcome, s.tokens_in AS tokensIn, s.tokens_out AS tokensOut, s.cost_usd AS costUsd,
                round((julianday(s.ended_at) - julianday(s.started_at)) * 86400) AS sec
           FROM run_sessions s JOIN tasks t ON t.id = s.task_id ORDER BY s.started_at`,
      )
      .all();
  } finally {
    db.close();
  }
}

// The claude program: THRUST_CLAUDE_BIN, else on Windows the .exe an npm `claude.cmd` shim runs
// (spawn without a shell cannot run a .cmd), else `claude`.
function claudeBin() {
  if (process.env.THRUST_CLAUDE_BIN) return process.env.THRUST_CLAUDE_BIN;
  if (process.platform !== "win32") return "claude";
  for (const d of (process.env.PATH ?? "").split(";")) {
    const shim = join(d, "claude.cmd");
    if (!existsSync(shim)) continue;
    const m = readFileSync(shim, "utf8").match(/"%dp0%\\([^"]+\.exe)"/);
    if (m && existsSync(join(d, m[1]))) return join(d, m[1]);
  }
  return "claude.exe";
}

function nativeArm(o, fixtureDir, dir) {
  const repo = join(dir, "repo");
  makeRepo(fixtureDir, repo);
  const request = readFileSync(join(fixtureDir, "request.md"), "utf8");
  const tools = ["Bash", "Read", "Edit", "Write", "Glob", "Grep"];
  const t0 = Date.now();
  return new Promise((done) => {
    const child = spawn(
      claudeBin(),
      ["-p", "--output-format", "stream-json", "--verbose", "--permission-mode", "acceptEdits", "--strict-mcp-config", "--setting-sources", "project,local",
       "--tools", tools.join(","), ...(o.effort ? ["--effort", o.effort] : []), "--allowedTools", ...tools],
      { cwd: repo, env: process.env, shell: false },
    );
    child.stdin.end(`${request}\nCommit your work with git when the tests pass.`);
    let out = "";
    let err = "";
    child.stdout.on("data", (d) => (out += d));
    child.stderr.on("data", (d) => (err += d));
    child.on("close", (code) => {
      const wallSec = (Date.now() - t0) / 1000;
      writeFileSync(join(dir, "native.stream.jsonl"), out);
      writeFileSync(join(dir, "native.stderr.txt"), err);
      const lines = out.split("\n").filter(Boolean).map((l) => {
        try {
          return JSON.parse(l);
        } catch {
          return null;
        }
      });
      const result = lines.filter((l) => l?.type === "result").at(-1) ?? {};
      const u = result.usage ?? {};
      const input = (u.input_tokens ?? 0) + (u.cache_read_input_tokens ?? 0) + (u.cache_creation_input_tokens ?? 0);
      done({
        exit: code,
        wallSec,
        turns: result.num_turns,
        tokens: {
          input,
          output: u.output_tokens ?? 0,
          cacheRead: u.cache_read_input_tokens ?? 0,
          cacheCreation: u.cache_creation_input_tokens ?? 0,
          costUsd: result.total_cost_usd ?? null,
          sessions: 1,
        },
        errors: {
          runExit: code === 0 ? 0 : 1,
          isError: result.is_error ? 1 : 0,
          permissionDenials: (result.permission_denials ?? []).length,
        },
        score: score(repo, fixtureDir, null, join(dir, "score")),
      });
    });
  });
}

const o = args(process.argv.slice(2));
const fixtureDir = join(here, "fixtures", o.fixture);
const stamp = new Date().toISOString().replace(/[:.]/g, "-");
const dir = join(o.out, `${o.fixture}-${o.arm}-${stamp}`);
mkdirSync(dir, { recursive: true });
const commit = run("git", ["rev-parse", "--short", "HEAD"], { cwd: root }).stdout.trim();
// `auto` does what the plugin does with a plan: `plan route` in the fresh repo (no history, so
// the cost model's defaults), then one session or a board with the route's worker count. Its
// wall time includes the route.
let route = null;
let routeSec = 0;
if (o.arm === "auto") {
  const r0 = Date.now();
  const rrepo = join(dir, "route-repo");
  makeRepo(fixtureDir, rrepo);
  const env = { ...process.env, THRUST_BOARD_DB: join(dir, "route.sqlite") };
  const r = run(o.thrust, ["plan", "route", join(fixtureDir, "plan.json"), "--json"], { cwd: rrepo, env });
  if (r.status !== 0) throw new Error(`plan route: ${r.stderr}`);
  route = JSON.parse(r.stdout).route;
  routeSec = (Date.now() - r0) / 1000;
  if (route.kind !== "single") o.workers = String(route.workers ?? o.workers);
}
const board = o.arm === "thrust" || (o.arm === "auto" && route.kind !== "single");
const res = await (board ? thrustArm(o, fixtureDir, dir) : nativeArm(o, fixtureDir, dir));
res.wallSec += routeSec;
if (route) res.route = route;
const line = { at: new Date().toISOString(), fixture: o.fixture, arm: o.arm, label: o.label, commit, workers: Number(o.workers), dir, ...res };
appendFileSync(join(o.out, "results.jsonl"), `${JSON.stringify(line)}\n`);
const errs = Object.values(res.errors).reduce((a, b) => a + b, 0);
const t = res.tokens ?? {};
console.log(
  `${o.arm} ${o.label}: wall ${res.wallSec.toFixed(0)}s, hidden ${res.score.hiddenPassed}/${res.score.hiddenTotal}, ` +
    `errors ${errs} ${JSON.stringify(res.errors)}, tokens in ${t.input} out ${t.output}, cost ${t.costUsd}`,
);
console.log(`details: ${dir}`);
