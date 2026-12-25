# Structure guide: keep generated code organized

Status: approved by the user on 2026-12-24. Nothing is built yet.

## Intent

The user wants a cleaner file layout, no 2,000-line files, fewer and shorter comments, and rules
that keep it that way. New features planned and built through Thrust should follow the repo's
structure by check, not by an agent's memory of a prompt.

Measured on 2026-12-24, over 283 source files without test files and inline tests: 68 exceed 500
lines, 29 exceed 800, 20 exceed 1,000 (blank lines included, so the rule below counts slightly
fewer). Comments are about 7% of lines, but 67 file headers exceed
10 lines. Nothing in Thrust checks file size, and the planner's `minimal` angle asks for the fewest
files and no task that only moves code.

## Goals

1. A repo states its structure once, in `.thrust/structure.json`.
2. The planner, plan lint, workers, the merge gate and CI all use that one file.
3. No change makes the structure worse. Old violations do not block unrelated work.
4. This repo adopts it and splits its largest files without changing behavior.

## Non-goals

- Judging whether a comment is useful. That stays with review.
- Function length: the repo's own linter does that (Clippy here).
- Moving code automatically.
- Regrouping `crates/thrust/tests`: it would change the `--test <name>` commands plans use.

## Anti-goals

- A rule that exists only in a prompt.
- A limit that a worker can relax to pass its own check.
- Splits that only satisfy a number, such as `part1.rs`.

## When to split

Split by responsibility. The line count triggers a review; it is not a target. No study found gives
an ideal file size for agents, so these bands are judgment calls:

| Non-blank production lines | Guidance |
|---|---|
| under 100 | fine with a clear purpose; question it if it only forwards calls |
| 150-500 | normal |
| 500-800 | split if it holds several responsibilities |
| over 800 | split, or a person records the reason in `allow` |

A split is good when the new file's job can be named without "and", "utils" or "part 2", it exposes
much less than it contains, and a typical change touches fewer unrelated lines without touching
more files. The planner and workers get this test as text; no check enforces it.

## Approaches

- **In Thrust, for every repo (picked by the user).** The planner and plan lint can use it. More
  work than a script.
- **Only this repo:** an `xtask` check and a `CLAUDE.md` section. Quicker, but the planner prompt
  does not include `CLAUDE.md`, so plans would still put code into large files.

For old violations:

- **Compare with the base commit (chosen here).** A change fails only if it adds a violation or
  worsens one. There is no extra file to maintain.
- **A stored baseline file (first proposed, dropped).** Workers may not write `.thrust/*`, so a
  worker that split a file could not shrink the baseline, and parallel tasks would conflict on it.

## The file

```json
{
  "version": 1,
  "mode": "block",
  "limits": { "fileLines": 800, "headerLines": 10, "commentBlock": 5 },
  "areas": [
    { "path": "crates/thrust-core/src/**", "owns": "pure logic, no I/O" },
    { "path": "crates/thrust/src/service/**", "owns": "board operations",
      "mayNotImport": ["crates/thrust/src/cli/**"] }
  ],
  "placement": ["New command: cli/<name>.rs, with its logic in service/<name>.rs"],
  "allow": [{ "path": "src/generated.rs", "rule": "FILE_TOO_LARGE", "reason": "generated table" }]
}
```

- Every field except `version` is optional. A missing limit is not checked. `mode` is `warn`
  (default) or `block`.
- `path` and `mayNotImport` are globs with the syntax of a task's `writeScope`. If several areas
  match a file, the one with the longest literal prefix wins.
- An entry whose last segment has no `*` or `?` also covers everything under it (`src/db` is
  `src/db` and `src/db/**`); a trailing slash is an error that says to write `src/db/**`.
- An unknown key, unknown version or bad glob is an error that names the key.
- `allow` needs a reason. `.thrust` is protected, so only a person edits this file.
- No file means no feature: no output changes anywhere.

## Rules

| Code | Fails when | Languages |
|---|---|---|
| `FILE_TOO_LARGE` | non-blank lines exceed `fileLines`; Rust inline tests do not count | all the map reads |
| `HEADER_TOO_LONG` | the comment block at the top of the file exceeds `headerLines` | Rust first |
| `COMMENT_TOO_LONG` | any other run of comment lines exceeds `commentBlock` | Rust first |
| `FORBIDDEN_IMPORT` | a file imports a path in its area's `mayNotImport` | those with resolved imports |
| `MISPLACED_FILE` | a new source file matches no area (only when `areas` is set) | all the map reads |

Two more findings are always warnings, in either mode:

- `THIN_FILE`: a new file under 30 non-blank lines that only one file imports. Module roots and
  binaries are exempt.
- `CHANGES_TOGETHER`: two files the map's change history couples strongly, listed by `--all` and in
  the planner prompt. It suggests a wrong boundary. Plan lint's `COUPLED_SCOPES` still covers tasks.

A comment block is a run of consecutive lines that hold only a comment (`//`, `///` or `//!`). Code
or a blank line ends it. Item docs count: only 37 blocks outside headers exceed 5 lines today.

Files the architecture map marks as tests are exempt from all rules. A license header does not
count toward `headerLines`.

A change is judged against its base commit. In the merge gate that is the target tip the task was
rebased onto, so a second queued task is judged with the first one's growth included. A batch is
judged as a whole against the same tip.

- `FILE_TOO_LARGE`, `HEADER_TOO_LONG`: fails if the file is over the limit and larger than at base.
- `COMMENT_TOO_LONG`, `FORBIDDEN_IMPORT`: fails if the file has more violations than at base.
- A renamed file is compared with its old path. A new file has no base, so each part of a split
  must be within the limits. A file entering the judged set (a test renamed to production) has no
  base either.

The facts come from the architecture map (`FileFacts.loc`, `FileFacts.imports`), so the planner and
the gate count in the same way. Comment blocks need a new scan next to it.

## Where it is used

1. **Command:** `thrust structure check [--base <rev>] [--all] [--json]`. The default base is the
   merge base with the main branch. `--all` lists every current violation and is a report, so it
   exits 0. Otherwise it exits nonzero on a new violation in `block` mode or an invalid file. An
   unknown base is an error, not a pass. It leaves `HEAD`, the index and the files alone, stores a
   snapshot of the tree in the object database, and needs no board.
2. **Planner prompt:** a Structure section with the areas, placement rules, limits and the likely
   files that are at 80% of the limit or more. It is capped at 3,000 characters. With a
   structure file, the `minimal` angle asks for the fewest responsibilities touched, not the fewest
   files, and permits a split that a limit requires.
3. **Plan lint:**
   - `FILE_NEAR_LIMIT` (warn): a task's scope names a file at 80% or more of the limit but not the
     sibling directory (`foo/**` for `foo.rs`), so the worker would have no room to split it.
   - `FILE_TOO_LARGE` (warn): the same for a file already over it. The message suggests a split
     task first.
   - `MISPLACED_FILE` (error in `block` mode, else warn): a literal new path is in no area.
4. **Worker prompt:** a new section with the areas and limits for the task's write scope, and the
   check command to run before `task done`.
5. **Merge gate:** runs on the rebased tree before the verify cache is read, so a cached green
   cannot hide a violation. In `block` mode a violation is an owned red with the rule, file, count
   and limit. In `warn` mode it is a merge note.
6. **Fix tasks:** the scope of a fix for `FILE_TOO_LARGE` also gets the sibling directory.
   Otherwise the fix could not create the new files and would fail repeatedly.
7. **Setup:** `thrust setup --write` creates a starter file in `warn` mode with limits only, and
   never overwrites one.

The gate reads the structure file from the target branch, not from the task's branch, so a change
cannot loosen the rules it is judged by. Each repo's own file applies to its own files; globs carry
no `repo:` prefix, and a repo without a file is not checked. If the file there is invalid, the gate
adds a note and continues; the CLI and CI fail.

## Adoption in this repo

Built after the feature, one behavior-preserving commit per step:

1. Add `.thrust/structure.json` in `block` mode and a `structure` step in `cargo xtask ci`. The CI
   test job needs full history (`fetch-depth: 0`). On a push to `main` the base is the commit
   before the push.
2. Enable Clippy's `too_many_lines` at 150, with `#[expect]` on existing long functions.
3. Move the shared text helpers from `cli::output`, and `db_path`, out of `cli`. Then forbid
   imports of `cli` from `gate`, `hooks`, `runner` and `service` under `crates/thrust/src` (`gate`
   is the hook gate, not the merge gate). `mcp` runs CLI commands and is
   exempt.
4. Cut the 67 long headers to a short summary and a link to the spec. Keep constraints that no
   spec records.
5. Split the large files, most often changed first. `foo.rs` stays the root and gains
   `foo/<part>.rs`, as `service/report.rs` does. Non-merge commits so far are in brackets:
   `cli/mod.rs` (49), `runner/mod.rs` (34), `runner/spawn.rs` (24), `service/merge/runner.rs` (24),
   `hooks/mod.rs` (20), `service/report.rs` (13), `planlint.rs` (13), then the hook gate's
   `gate/shell.rs` (11), the largest. The counts are not adjusted for file age or size.
   Split `cli/mod.rs` by command, not by layer: `cli/args.rs` changed in the same commit 18 times
   since 2026-12-01, so each command's arguments should sit with its handler where that works.
6. Group the files directly in `service/` into `board`, `learning`, `loop` and `settings`.
7. Add a short layout section to `CONTRIBUTING.md` that points to the structure file.

## Constraints

- The project rules in `CLAUDE.md` hold: no new dependency, binary under 6 MB, Windows first.
- The hook gate keeps p95 at or below 30 ms. Splitting `gate/shell.rs` is checked with the bench.
- Text from the structure file is repo content, so it is escaped as untrusted in prompts.
- No network and no model call.

## Tests

- Each rule at the limit, one over, over at base and unchanged, shrunk, grown, and renamed.
- A split whose parts pass, and one with a part still over the limit.
- A task branch that edits the structure file is still judged by the target's version.
- A cached green verify does not skip the check.
- A fix task for `FILE_TOO_LARGE` can write the sibling directory.
- With no structure file, planner and worker prompts are unchanged byte for byte.
- After each split: the full CI, with no edits to test assertions.

## Measuring the effect (optional)

After splitting `cli/mod.rs`, run the same tasks several times on the trees before and after it.
Compare pass rate, tokens, files opened, repeated reads and merge conflicts. It costs agent runs,
so it needs the user's go-ahead and does not block the other steps.

## Left to the builder

Module names, the JSON output shape, exact messages, and how the map's facts are reused for the
base tree.
