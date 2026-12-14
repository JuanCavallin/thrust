#!/usr/bin/env node
// Builds tests/fixtures/node-v3.sqlite: a board DB written by the Node plugin (schema v3), used by
// tide-store's `opens_node_v3_db_fixture`. Two repos, one board each, with claims, notes, a
// verified task (test evidence) and messages.
//
//   node tools/record-golden/make-node-v3.mjs --bundle <path to tide-board.mjs>
import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const outFile = join(root, 'tests/fixtures/node-v3.sqlite');

const argv = process.argv.slice(2);
const bi = argv.indexOf('--bundle');
const bundle = bi >= 0 ? resolve(argv[bi + 1] ?? '') : '';
if (!bundle || !existsSync(bundle)) throw new Error('--bundle <path to tide-board.mjs> is required');

const FIXED_DATE = '2026-01-01T00:00:00+00:00';
const tmp = mkdtempSync(join(tmpdir(), 'tide-node-v3-'));
const db = join(tmp, 'board.sqlite');
const home = join(tmp, 'home');
mkdirSync(home, { recursive: true });
writeFileSync(join(home, '.gitconfig'), '[core]\n\tautocrlf = false\n');

const keep = ['path', 'systemroot', 'windir', 'comspec', 'pathext', 'systemdrive', 'temp', 'tmp'];
const env = {};
for (const [k, v] of Object.entries(process.env))
  if (keep.includes(k.toLowerCase()) && v !== undefined) env[k] = v;
Object.assign(env, {
  HOME: home,
  USERPROFILE: home,
  LANG: 'C',
  LC_ALL: 'C',
  TIDE_BOARD_DB: db,
  GIT_CONFIG_NOSYSTEM: '1',
  GIT_CONFIG_GLOBAL: join(home, '.gitconfig'),
  GIT_AUTHOR_NAME: 'Golden',
  GIT_AUTHOR_EMAIL: 'golden@example.invalid',
  GIT_COMMITTER_NAME: 'Golden',
  GIT_COMMITTER_EMAIL: 'golden@example.invalid',
  GIT_AUTHOR_DATE: FIXED_DATE,
  GIT_COMMITTER_DATE: FIXED_DATE,
});

function run(cmd, args, cwd) {
  const r = spawnSync(cmd, args, { cwd, env, encoding: 'utf8', windowsHide: true });
  if (r.error) throw r.error;
  return r;
}
function git(args, cwd) {
  const r = run('git', args, cwd);
  if (r.status !== 0) throw new Error(`git ${args.join(' ')} failed: ${r.stderr}`);
}
/** One CLI call; returns parsed --json output. Throws on a non-zero exit unless allowed. */
function tide(cwd, args, { allowFail = false } = {}) {
  const r = run('node', ['--no-warnings', bundle, ...args, '--json'], cwd);
  if (r.status !== 0 && !allowFail)
    throw new Error(`tide-board ${args.join(' ')} exited ${r.status}: ${r.stderr}${r.stdout}`);
  return r.stdout.trim() ? JSON.parse(r.stdout) : null;
}

const GREEN = ['git', 'show-ref', '--verify', '--quiet', 'refs/heads/main'];
const RED = ['git', 'show-ref', '--verify', '--quiet', 'refs/heads/nope'];
const T = (key, deps = []) => ({
  key,
  title: `Do ${key}`,
  acceptance: 'works',
  writeScope: [`src/${key}.ts`],
  dependsOnKeys: deps,
  workflowId: 'default',
});

function mkRepo(name) {
  const dir = join(tmp, name);
  git(['init', '-q', '-b', 'main', dir], tmp);
  writeFileSync(join(dir, 'README.md'), 'fixture\n');
  git(['add', 'README.md'], dir);
  git(['commit', '-q', '-m', 'init'], dir);
  return dir;
}

function boardIn(repo, file, plan, session) {
  writeFileSync(join(tmp, file), JSON.stringify(plan));
  const b = tide(repo, ['board', 'create', join(tmp, file), '--session', session]);
  tide(repo, ['board', 'start', '--session', session]);
  return b;
}

// Board 1: a planner, two workers, a verified task, a failed verify, notes and messages.
const repo1 = mkRepo('repo1');
boardIn(repo1, 'plan1.json', { request: 'fixture one', verify: GREEN, tasks: [T('a'), T('b'), T('c', ['a'])] }, 'sess-planner');
const a = tide(repo1, ['task', 'claim', '--session', 'sess-w1', '--agent', 'worker-1']);
tide(repo1, ['task', 'note', a.id, 'halfway <there>', '--session', 'sess-w1']);
tide(repo1, ['task', 'done', a.id, '--session', 'sess-w1']);
tide(repo1, ['task', 'verify', a.id]);
const b = tide(repo1, ['task', 'claim', '--session', 'sess-w2']);
tide(repo1, ['msg', 'send', '--session', 'sess-w2', '--to', 'sess-planner', 'need help on b']);
tide(repo1, ['msg', 'send', '--session', 'sess-planner', 'broadcast: keep going']);
tide(repo1, ['task', 'release', b.id, '--session', 'sess-w2']);

// Board 2: a red verify leaves failing evidence; one task still claimed.
const repo2 = mkRepo('repo2');
boardIn(repo2, 'plan2.json', { request: 'fixture two', verify: RED, tasks: [T('x'), T('y')] }, 'sess-p2');
const x = tide(repo2, ['task', 'claim', '--session', 'sess-w3']);
tide(repo2, ['task', 'done', x.id, '--session', 'sess-w3']);
tide(repo2, ['task', 'verify', x.id], { allowFail: true });
tide(repo2, ['task', 'claim', '--session', 'sess-w4']);
tide(repo2, ['msg', 'send', '--session', 'sess-w4', 'hello board two']);

// Every CLI process has exited, so SQLite checkpointed and removed the WAL on its last close.
for (const ext of ['-wal', '-shm'])
  if (existsSync(db + ext)) throw new Error(`${db}${ext} still exists; the copy would miss rows`);
mkdirSync(dirname(outFile), { recursive: true });
copyFileSync(db, outFile);
rmSync(tmp, { recursive: true, force: true });
console.log(`wrote ${outFile}`);
