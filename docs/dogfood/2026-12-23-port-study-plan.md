# Port study: repos for a 20 to 40 repo comparison (2026-12-23)

Goal: compare the baseline and candidate planners on real "port this to Rust" work, one task per
repo, each graded by tests the workers never see.

## Recommendation

- The repos suggested so far (TheWatcher, world-compiler) are not enough. Use the public pull
  requests below: 31 repos with TheWatcher, enough for a target of 24 after dropouts.
- Start with group A. Its tests run the built program, so they can grade any implementation.
- Run three pilots before setting a budget for the rest. The live pairs so far are small fixtures
  at $0.13 to $0.40 a pair and say nothing about what a real port costs.

## How they were chosen

108 merged pull requests were checked from GitHub metadata and the merged file trees. Nothing was
built or run. A repo is listed when the merged code has Rust integration tests (`tests/*.rs`).
"Tests" counts the test functions in those files, reading at most 60 files.

**Not checked for any repo below:** that the tests pass on the merged code and fail before it,
that it builds on Windows, and that every hidden test is independent of the original's internals.

## Group A: at least some tests run the built program (18)

| pull request | from | lines | tests | licence | note |
|---|---|---:|---:|---|---|
| [srstevenson/nb-clean#364](https://github.com/srstevenson/nb-clean/pull/364) | Python | +2,624 / -2,773 | 19 | ISC | small, pilot |
| [orendi84/mambu-api-scraper#4](https://github.com/orendi84/mambu-api-scraper/pull/4) | Python | +8,940 / -4,908 | 150 | MIT | pilot |
| [kawana77b/bookmark#39](https://github.com/kawana77b/bookmark/pull/39) | Go | +1,997 / -2,007 | 9 | MIT | small |
| [jehna/humanify#744](https://github.com/jehna/humanify/pull/744) | TypeScript | +7,887 / -8,776 | 9 | MIT | few tests |
| [fajarhide/contexere#23](https://github.com/fajarhide/contexere/pull/23) | Zig, TypeScript | +12,765 / -11,526 | 20 | Apache-2.0 |  |
| [t4t5/owly#77](https://github.com/t4t5/owly/pull/77) | Python, C | +38,438 / -4,315 | 91 | MIT | Linux packages |
| [vitsalis/PyCG#332](https://github.com/vitsalis/PyCG/pull/332) | Python | +443,538 / -4,478 | 78 | Apache-2.0 | most added lines are test inputs |
| [Optiroc/SuperFamiconv#67](https://github.com/Optiroc/SuperFamiconv/pull/67) | C++ | +8,775 / -41,362 | 7 | MIT | few tests |
| [schacon/ticgit#30](https://github.com/schacon/ticgit/pull/30) | Ruby | +6,872 / -3,817 | 5 | MIT | few tests |
| [Binoui/pepite#50](https://github.com/Binoui/pepite/pull/50) | Python | +2,831 / -11,770 | 8 | MIT | part of the app; CI on Arch Linux |
| [yohkuri/oss-sidecar#137](https://github.com/yohkuri/oss-sidecar/pull/137) | Python | +733 / -171 | 92 | MIT | one module |
| [1bye/rake#43](https://github.com/1bye/rake/pull/43) | Python | +2,174 / -6 | 75 | Apache-2.0 | one module |
| [FelixKrueger/Bismark#913](https://github.com/FelixKrueger/Bismark/pull/913) | Perl | +4,074 / -1 | 10 | GPL-3.0 | one module |
| [joelmoss/workroom#711](https://github.com/joelmoss/workroom/pull/711) | Go | +2,633 / -52 | 31 | MIT | one module |
| [rustyardorg/rustyard#476](https://github.com/rustyardorg/rustyard/pull/476) | CI scripts | +1,750 / -633 | 8 | MIT | few tests |
| [plusplusoneplusplus/shortcuts#2403](https://github.com/plusplusoneplusplus/shortcuts/pull/2403) | TypeScript | +3,671 / -1,119 | 152 | MIT | one module, very large repo |
| [LodyAI/Lody#4967](https://github.com/LodyAI/Lody/pull/4967) | TypeScript | +6,776 / -75 | 24 | Apache-2.0 | needs the iOS Simulator |
| [vgough/encfs#679](https://github.com/vgough/encfs/pull/679) | C++ | +10,255 / -373 | 53 | LGPL-3.0 | adds the port, keeps C++; likely Linux only |

## Group B: tests call the Rust code directly (9, plus TheWatcher)

The request must give workers the exact public names and types the tests use. TheWatcher
(`eval/external/thewatcher-alerting`) belongs here and is the only one with a task written.
Checked on this machine: its 188 hidden tests pass on the real port, three times out of three, and
do not compile on the code from before it. A clean build with tests takes about 2 minutes.

Run every task with one plain session as well as with a board (see
[the live pairs](2026-12-23-live-planner-pairs.md#against-one-plain-session)).

| pull request | from | lines | tests | licence | note |
|---|---|---:|---:|---|---|
| [Trystan-SA/forgebox#14](https://github.com/Trystan-SA/forgebox/pull/14) | Go | +20,597 / -14,586 | 89 | Apache-2.0 | rest of the backend |
| [doorman-dev/doorman#157](https://github.com/doorman-dev/doorman/pull/157) | Python | +10,902 / -1,408 | 119 | Apache-2.0 | part of the server |
| [Stewart86/hamr#32](https://github.com/Stewart86/hamr/pull/32) | QML, Python | +77,636 / -40,801 | 269 | MIT | likely Linux desktop only |
| [wevm/zyzz#431](https://github.com/wevm/zyzz/pull/431) | TypeScript | +113,055 / -19,940 | 184 | MIT | compiler port |
| [Osmantic/ODS#821](https://github.com/Osmantic/ODS/pull/821) | Python | +12,608 / -11,235 | 51 | Apache-2.0 | web API |
| [recipeyak/recipeyak#1646](https://github.com/recipeyak/recipeyak/pull/1646) | Python | +8,799 / -20 | 18 | AGPL-3.0 | one module; #1648 is a second one |
| [getminga/minga#5638](https://github.com/getminga/minga/pull/5638) | Go | +6,448 / -5,201 | 19 | MIT | one module |
| [WillIsback/grammaria-rc#1](https://github.com/WillIsback/grammaria-rc/pull/1) | Java engine | +191,065 / -18,205 | 27 | LGPL-2.1 | large |
| [wecode-ai/Wegent#5630](https://github.com/wecode-ai/Wegent/pull/5630) | Python | +109,721 / -47,126 | 14 | Apache-2.0 | huge |

## Group C: whole-app ports of hundreds of thousands of lines (3)

Run one at most, after the study works on smaller repos.

| pull request | from | lines | tests | licence | note |
|---|---|---:|---:|---|---|
| [tolimsuite/BrainID#109](https://github.com/tolimsuite/BrainID/pull/109) | Java | +227,733 / -132,476 | 53 | GPL-3.0 | 577 Rust files; some tests run the program |
| [celestiaorg/recur#53](https://github.com/celestiaorg/recur/pull/53) | Go, Svelte | +903,591 / -383,543 | 679 | unclear | 1,471 Rust files; at least this many tests |
| [athasdev/athas#791](https://github.com/athasdev/athas/pull/791) | TypeScript | +304,213 / -476,464 | 33 | AGPL-3.0 | desktop app |

Left out: NoCompiler (no original code to port from), OpenUCL (empty before the port), bpftime
(needs a GPU toolchain), and pull requests with fewer than five Rust integration tests.
GitGuardian/ggshield#1861 could be added if its Python tests can drive the Rust program.

## Steps

1. **Check each repo, no model cost.** In a scratch folder outside this repo, build the merged
   code, run its integration tests there and before the port, and keep the repo only if they pass
   after and fail before. Drop what cannot build on this machine.
2. **Write the task.** Request text, hidden tests and caps, as in `thewatcher-alerting`. Workers
   must not see the port: remove the remote and later history from their copy.
3. **Pilot three:** nb-clean, mambu-api-scraper and TheWatcher. Measure cost, time and memory.
4. **Set the budget from the pilots**, then run group A, then B. Alternate which planner goes
   first. Keep every valid pair, wins and losses; rerun only for a fault in the setup, and say so.
5. **Report** landed or not for each repo, then cost and time where both landed, split by
   whole-app and one-module ports.

## Risks

- The models may have seen these public repos. Prefer ports merged after the model's cutoff, and
  compare planners with each other, not against the original authors.
- 16 GB of memory limits this machine to two workers, and low memory has already kept the second
  one from starting. Time comparisons need enough free memory for both.
- 24 pairs can show a large difference in how often work lands, not a small one.

## What Tide already measured (added 2026-12-23)

The user turned down a study at the $20,000 scale and asked not to repeat Tide's tests. Tide's
`docs/BENCHMARKS.md`, `docs/metrics/redis-rust-it8-2026-12.md` and `docs/metrics/plan-cost-2026-12-05.md`
already hold the Redis final and build-end scores, cost, time, speed, memory and code reviews.
Don't rerun those.

The one gap was the single agent's score after an hour. Its saved builds were regraded, with no
model use, at the last commit made within 60 minutes of the repository's first commit:

| Single agent | Commit graded | Passed | Final | Later gain |
| ------------ | ------------- | ------ | ----- | ---------- |
| A-1          | 28 min        | 1249   | 1267  | 18         |
| A-2          | 33 min        | 1262   | 1269  | 7          |
| A-3          | 50 min        | 1251   | 1255  | 4          |

Scores are out of 1,279. Regrading one tree can move its score by up to 3.

- An hour is enough to tell a working build from a broken one: all three were within 1.4 points of
  their final score. It is not enough to rank good builds: A-3 led A-1 by 2 at the hour and trailed
  it by 12 at the end.
- Uncommitted work is not counted. The cost at that point is unknown because the transcripts are gone.
- Redis is too easy to separate good setups by score. Use a harder task.

Step times from five boards that ran one 21-step plan:

- The same step's time varied by a median 13% between runs. A 6-worker simulation from measured times
  came in about 10% under the real build time. It says nothing about correctness.
- The average was 1.33 minutes per scoped file; the reward assumes 5. On 19 to 21 matched steps, lines
  added in four other builds tracked time at a rank correlation of 0.76 to 0.86, against 0.55 for file count.
- All five boards used one plan, so they cannot show which plan is better.

Tide's `ccompiler`, `sqlengine` and `raftkv` projects have graders, but no run records were found.
Tide also warns that small tasks favor a single agent, so a short wave can reject a setup but not
prove one.

## Size and grading of the large ports (checked 2026-12-24)

Counted from the files at each pull request's base and head, blank lines left out. Nothing was built.

| repo | hand-written Rust added | grading | result |
|---|---:|---|---|
| wevm/zyzz | about 65,500 | Rust tests use the port's internals; the public TypeScript tests already pass before the port | dropped: also under 100,000 lines |
| tolimsuite/BrainID | about 145,000 | HTTP contract, but only about 160 lines of browser tests; needs PostgreSQL, Redis, RabbitMQ and Elasticsearch | dropped: too few neutral tests |
| celestiaorg/recur | about 484,000 | desktop app for macOS and Linux only | dropped: cannot run here |
| Stewart86/hamr | about 44,600 | - | too small |
| WillIsback/grammaria-rc | about 26,000 | - | too small |
| wecode-ai/Wegent | about 61,000 net | - | Rust before and after, not a port |
| athasdev/athas | about 314,700 | desktop app, not examined further | not chosen |

The pull request totals are misleading: zyzz's 113,000 lines include about 19,000 generated ones.
Better candidates have a public test suite that is independent of any one implementation.
