#!/usr/bin/env node
// Replays tests/golden/scenarios/*.json against the TS tide-board bundle and writes the
// normalized outputs to tests/golden/expected/<name>.json (one {exit, stdout, stderr} per step).
//
//   node tools/record-golden/record.mjs --bundle <tide-board.mjs> [--out tests/golden/expected]
//        [--scenarios tests/golden/scenarios] [--only a,b] [--no-source]
//
// Each scenario gets a fresh temp root holding `repo/` (git init -b main, one commit by a fixed
// author at a fixed date), its worktrees, `plain/` (not a repository), `home/` (HOME and
// USERPROFILE, with an isolated git config) and `board.sqlite` (TIDE_BOARD_DB).
//
// Step kinds:
//   {"argv": [...]}            node --no-warnings <bundle> ...argv  (`session` appends --session)
//   {"argv": ["hook", Event]}  same; an object `stdin` gets session_id and cwd filled in
//   {"git": [...]}             git ...args in the step's cwd
//   {"sql": "..."}             a statement on the DB: rows as one sorted-key JSON object per line
// Common fields: cwd ("repo", "repo/sub", "wt1", "plain", ...), stdin, files, env.
// `<repo>`, `<wt1>`, `<db>`, `<tmp>`, `<b1>`, `<t2>` ... in argv, stdin, files and sql expand to
// the raw paths and ids, using the same table the normalizer fills.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';
import { addLiteral, addPath, expand, makeCtx, normalize } from './normalize.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, '../..');

function parseArgs(argv) {
  const o = {
    out: join(root, 'tests/golden/expected'),
    scenarios: join(root, 'tests/golden/scenarios'),
    only: null,
    source: true,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const v = () => {
      const x = argv[++i];
      if (x === undefined) throw new Error(`${a} needs a value`);
      return x;
    };
    if (a === '--bundle') o.bundle = resolve(v());
    else if (a === '--out') o.out = resolve(v());
    else if (a === '--scenarios') o.scenarios = resolve(v());
    else if (a === '--only') o.only = new Set(v().split(','));
    else if (a === '--no-source') o.source = false;
    else throw new Error(`unknown argument ${a}`);
  }
  if (!o.bundle) throw new Error('--bundle <path to tide-board.mjs> is required');
  return o;
}

const FIXED_DATE = '2026-01-01T00:00:00+00:00';

/** A minimal, fixed environment: nothing from the caller's git or tide config leaks in. */
function baseEnv(tmp) {
  const keep = ['path', 'systemroot', 'windir', 'comspec', 'pathext', 'systemdrive', 'temp', 'tmp'];
  const env = {};
  for (const [k, v] of Object.entries(process.env))
    if (keep.includes(k.toLowerCase()) && v !== undefined) env[k] = v;
  const home = join(tmp, 'home');
  return {
    ...env,
    HOME: home,
    USERPROFILE: home,
    LANG: 'C',
    LC_ALL: 'C',
    TIDE_BOARD_DB: join(tmp, 'board.sqlite'),
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_CONFIG_GLOBAL: join(home, '.gitconfig'),
    GIT_AUTHOR_NAME: 'Golden',
    GIT_AUTHOR_EMAIL: 'golden@example.invalid',
    GIT_COMMITTER_NAME: 'Golden',
    GIT_COMMITTER_EMAIL: 'golden@example.invalid',
    GIT_AUTHOR_DATE: FIXED_DATE,
    GIT_COMMITTER_DATE: FIXED_DATE,
  };
}

function git(args, cwd, env) {
  const r = spawnSync('git', args, { cwd, env, encoding: 'utf8', windowsHide: true });
  if (r.status !== 0) throw new Error(`git ${args.join(' ')} failed: ${r.stderr}`);
  return r;
}

function writeFiles(dir, files, ctx) {
  for (const [rel, content] of Object.entries(files ?? {})) {
    const file = join(dir, expand(rel, ctx));
    mkdirSync(dirname(file), { recursive: true });
    const text =
      typeof content === 'string' ? expand(content, ctx) : JSON.stringify(expandDeep(content, ctx));
    writeFileSync(file, text);
  }
}

function expandDeep(v, ctx) {
  if (typeof v === 'string') return expand(v, ctx);
  if (Array.isArray(v)) return v.map((x) => expandDeep(x, ctx));
  if (v && typeof v === 'object')
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, expandDeep(x, ctx)]));
  return v;
}

/** Recursively sorted keys, so the Rust harness (serde_json's sorted maps) prints the same. */
function sortKeys(v) {
  if (Array.isArray(v)) return v.map(sortKeys);
  if (v && typeof v === 'object')
    return Object.fromEntries(
      Object.keys(v)
        .sort()
        .map((k) => [k, sortKeys(v[k])]),
    );
  return v;
}

function runSql(dbFile, sql) {
  if (!existsSync(dbFile)) return { exit: 1, stdout: '', stderr: 'no database\n' };
  const db = new DatabaseSync(dbFile);
  try {
    const stmt = db.prepare(sql);
    if (/^\s*(select|with|pragma)\b/i.test(sql)) {
      const rows = stmt.all().map((r) => {
        const o = {};
        // `*_json` columns hold JSON text: parse them so paths are escaped once, not twice.
        for (const [k, v] of Object.entries(r))
          o[k] = k.endsWith('_json') && typeof v === 'string' ? JSON.parse(v) : v;
        return JSON.stringify(sortKeys(o));
      });
      return { exit: 0, stdout: rows.map((l) => l + '\n').join(''), stderr: '' };
    }
    const r = stmt.run();
    return { exit: 0, stdout: JSON.stringify({ changes: Number(r.changes) }) + '\n', stderr: '' };
  } finally {
    db.close();
  }
}

function setupRepo(tmp, scenario, env, ctx) {
  const home = join(tmp, 'home');
  mkdirSync(home, { recursive: true });
  writeFileSync(join(home, '.gitconfig'), '[core]\n\tautocrlf = false\n');
  mkdirSync(join(tmp, 'plain'));
  const repo = join(tmp, 'repo');
  const spec = scenario.repo ?? {};
  const mkRepo = (dir, files) => {
    git(['init', '-q', '-b', 'main', dir], tmp, env);
    writeFiles(dir, files ?? { 'README.md': 'golden\n' }, ctx);
    git(['add', '-A'], dir, env);
    git(['commit', '-q', '--allow-empty', '-m', 'init'], dir, env);
  };
  mkRepo(repo, spec.files);
  for (const name of spec.worktrees ?? []) {
    const wt = join(tmp, name);
    git(['worktree', 'add', '-q', '-b', name, wt], repo, env);
    addPath(ctx, name, wt);
  }
  for (const name of spec.others ?? []) {
    const dir = join(tmp, name);
    mkRepo(dir, null);
    addPath(ctx, name, dir);
  }
}

function resolveCwd(tmp, cwd) {
  const [first, ...rest] = (cwd ?? 'repo').split('/');
  const base = first === 'tmp' ? tmp : join(tmp, first);
  return join(base, ...rest);
}

function runScenario(scenario, opts) {
  const tmp = realpathSync.native(mkdtempSync(join(tmpdir(), 'tide-golden-')));
  const ctx = makeCtx();
  // Longest first is the normalizer's job; registration order only breaks ties.
  addPath(ctx, 'repo', join(tmp, 'repo'));
  addPath(ctx, 'db', join(tmp, 'board.sqlite'));
  addPath(ctx, 'tmp', tmp);
  addLiteral(ctx, 'cli', `node --no-warnings "${opts.bundle}"`);
  addPath(ctx, 'bundle', opts.bundle);
  const env = baseEnv(tmp);
  const records = [];
  try {
    setupRepo(tmp, scenario, env, ctx);
    for (const [n, step] of scenario.steps.entries()) {
      const cwd = resolveCwd(tmp, step.cwd);
      if (step.cwd !== undefined || !existsSync(cwd)) mkdirSync(cwd, { recursive: true });
      writeFiles(cwd, step.files, ctx);
      const stepEnv = { ...env, ...expandDeep(step.env ?? {}, ctx) };
      let r;
      if (step.sql !== undefined) {
        r = runSql(env.TIDE_BOARD_DB, expand(step.sql, ctx));
      } else {
        let input = '';
        let argv;
        if (step.git) argv = step.git.map((a) => expand(a, ctx));
        else {
          argv = step.argv.map((a) => expand(a, ctx));
          const isHook = argv[0] === 'hook';
          if (step.session !== undefined && !isHook) argv.push('--session', step.session);
          if (typeof step.stdin === 'string') input = expand(step.stdin, ctx);
          else if (step.stdin && typeof step.stdin === 'object') {
            const o = expandDeep(step.stdin, ctx);
            if (isHook && step.session !== undefined && !('session_id' in o))
              o.session_id = step.session;
            if (isHook && !('cwd' in o)) o.cwd = cwd;
            input = JSON.stringify(o);
          }
        }
        const unresolved = [...argv, input].join(' ').match(/<[a-z]\d+>/);
        if (unresolved)
          throw new Error(`${scenario.name} step ${n + 1}: ${unresolved[0]} has not appeared yet`);
        const p = step.git
          ? spawnSync('git', argv, { cwd, env: stepEnv, encoding: 'utf8', windowsHide: true })
          : spawnSync('node', ['--no-warnings', opts.bundle, ...argv], {
              cwd,
              env: stepEnv,
              input,
              encoding: 'utf8',
              windowsHide: true,
              timeout: 120_000,
            });
        if (p.error) throw new Error(`${scenario.name} step ${n + 1}: ${p.error.message}`);
        r = { exit: p.status, stdout: p.stdout, stderr: p.stderr };
      }
      records.push({
        exit: r.exit,
        stdout: normalize(r.stdout, ctx),
        stderr: normalize(r.stderr, ctx),
      });
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  }
  return records;
}

/** The normalizer's shared vectors: the Rust twin runs the same file. */
function selfTest() {
  const file = join(root, 'tests/golden/normalize-cases.json');
  const cases = JSON.parse(readFileSync(file, 'utf8'));
  for (const c of cases) {
    const ctx = makeCtx();
    for (const [name, p] of c.paths) addPath(ctx, name, p);
    for (const [name, t] of c.literals) addLiteral(ctx, name, t);
    c.inputs.forEach((input, i) => {
      const got = normalize(input, ctx);
      if (got !== c.expected[i])
        throw new Error(`normalize case ${c.name}[${i}]: got ${JSON.stringify(got)}`);
    });
    for (const [from, to] of c.expand) {
      const got = expand(from, ctx);
      if (got !== to) throw new Error(`expand case ${c.name}: got ${JSON.stringify(got)}`);
    }
  }
  return cases.length;
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const nCases = selfTest();
  const files = readdirSync(opts.scenarios)
    .filter((f) => f.endsWith('.json'))
    .sort();
  mkdirSync(opts.out, { recursive: true });
  let steps = 0;
  let count = 0;
  for (const f of files) {
    const scenario = JSON.parse(readFileSync(join(opts.scenarios, f), 'utf8'));
    if (scenario.name !== f.replace(/\.json$/, ''))
      throw new Error(`${f}: name must match the file name`);
    if (opts.only && !opts.only.has(scenario.name)) continue;
    const records = runScenario(scenario, opts);
    writeFileSync(join(opts.out, f), JSON.stringify(records, null, 2) + '\n');
    steps += records.length;
    count++;
  }
  if (opts.source && !opts.only) {
    const sha = createHash('sha256').update(readFileSync(opts.bundle)).digest('hex');
    const head = spawnSync('git', ['rev-parse', 'HEAD'], {
      cwd: dirname(opts.bundle),
      encoding: 'utf8',
    }).stdout.trim();
    writeFileSync(
      join(root, 'tests/golden/SOURCE'),
      [
        'bundle: plugins/tide-board/dist/tide-board.mjs',
        `sha256: ${sha}`,
        `tide commit: ${head || 'unknown'}`,
        `node: ${process.version}`,
        '',
      ].join('\n'),
    );
  }
  process.stdout.write(
    `recorded ${count} scenarios, ${steps} steps (normalizer self-test: ${nCases} cases)\n`,
  );
}

main();
