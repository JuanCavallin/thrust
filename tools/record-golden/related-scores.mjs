#!/usr/bin/env node
// Records the TS related-work matcher's hits for every case in related-cases.json, for Task 5's
// `scores_match_ts_within_1e9`. The bundle does not export the matcher, so this compiles
// packages/board-core/src/relatedWork.ts with the source repo's own esbuild and calls it.
//
//   node tools/record-golden/related-scores.mjs --src <tide checkout> [--out tests/fixtures]
//
// Writes <out>/related-cases.json (a copy of the eval set) and <out>/related-scores.json.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
let src = null;
let out = resolve(here, '../../tests/fixtures');
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--src') src = resolve(argv[++i]);
  else if (argv[i] === '--out') out = resolve(argv[++i]);
  else throw new Error(`unknown argument ${argv[i]}`);
}
if (!src) throw new Error('--src <tide checkout> is required');

const matcher = join(src, 'packages/board-core/src/relatedWork.ts');
const casesFile = join(src, 'packages/board-core/src/__fixtures__/related-cases.json');
const { build } = createRequire(join(src, 'package.json'))('esbuild');

const tmp = mkdtempSync(join(tmpdir(), 'tide-related-'));
try {
  const bundled = join(tmp, 'related.mjs');
  await build({
    entryPoints: [matcher],
    bundle: true,
    format: 'esm',
    platform: 'node',
    outfile: bundled,
    logLevel: 'warning',
  });
  const { findRelated, RELATED_THRESHOLDS, RELATED_WEIGHTS, MAX_RELATED } = await import(
    pathToFileURL(bundled).href
  );
  const casesText = readFileSync(casesFile, 'utf8');
  const { cases } = JSON.parse(casesText);
  const results = cases.map((c) => ({
    id: c.id,
    hits: findRelated(c.request, c.board.tasks, c.board.commits),
  }));
  const sha = (b) => createHash('sha256').update(b).digest('hex');
  const head = spawnSync('git', ['rev-parse', 'HEAD'], { cwd: src, encoding: 'utf8' }).stdout.trim();
  mkdirSync(out, { recursive: true });
  writeFileSync(join(out, 'related-cases.json'), casesText);
  writeFileSync(
    join(out, 'related-scores.json'),
    JSON.stringify(
      {
        source: {
          matcher: 'packages/board-core/src/relatedWork.ts',
          matcherSha256: sha(readFileSync(matcher)),
          casesSha256: sha(casesText),
          commit: head || 'unknown',
        },
        thresholds: RELATED_THRESHOLDS,
        weights: RELATED_WEIGHTS,
        maxRelated: MAX_RELATED,
        cases: results,
      },
      null,
      2,
    ) + '\n',
  );
  process.stdout.write(`recorded related hits for ${results.length} cases\n`);
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
