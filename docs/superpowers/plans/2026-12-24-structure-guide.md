# Structure Guide Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A repo states its structure in `.thrust/structure.json`, and the planner, plan lint, workers, merge gate and CI all enforce that one file.

**Architecture:** Pure parsing and judging live in `thrust-core::structure`. `thrust::service::structure` reads two git trees, builds the facts with the architecture map's extractor and calls the judge. The CLI turns the working tree into a commit with the existing `thrust_git::snapshot`, so the CLI and the merge gate share one path that compares two commits.

**Tech Stack:** Rust workspace; serde, `Scope` globs, `thrust_git::Git`. No new dependency.

**Spec:** [2026-12-24-structure-guide-design.md](../specs/2026-12-24-structure-guide-design.md)

**Covers:** the spec's "Where it is used" and step 1 of "Adoption in this repo". Steps 2-7 (Clippy limit, moving helpers out of `cli`, headers, file splits, grouping `service/`, `CONTRIBUTING.md`) get a second plan once this lands, because its report is their work list and its check guards them.

## Global Constraints

- No new dependency; release binary under 6 MB; Windows first; LF endings.
- No network and no model call. The hook gate keeps p95 at or below 30 ms; nothing here runs in it.
- Every commit passes `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --workspace`. Run `cargo xtask ci --brief` before each commit.
- Without `.thrust/structure.json`, no output changes anywhere, byte for byte.
- Text from the structure file is repo content: in prompts it goes only inside `<untrusted-board-content>`, with `<` escaped as `&lt;`.
- Paths match case-sensitively on every OS, so a verdict does not depend on the machine.
- New code goes in new files. Large files (`planlint.rs`, `cli/mod.rs`, `runner/spawn.rs`, `merge/runner.rs`) get only the call and the match arm.
- Commit by path: `docs/superpowers/specs/2026-12-24-loop-reach-design.md` holds someone else's uncommitted edit.

## Review Focus

1. An uncommitted or untracked oversized file: the CLI must judge it, because workers check before committing (Task 3).
2. A file over the map's 256 KB read cap: it must be reported, not skipped as unreadable (Task 3).
3. `//` lines inside a multi-line raw string: they are not comments (Task 2).
4. `mod.rs`, `lib.rs` and `main.rs`: their siblings sit in the same directory, not in `mod/**` (Task 1).
5. A base that shares no history (a shallow CI clone): an error that says to fetch history, not a pass (Task 4).

## File Structure

| File | Responsibility |
|---|---|
| `crates/thrust-core/src/structure/mod.rs` | The guide: types, parsing, area lookup, sibling paths |
| `crates/thrust-core/src/structure/judge.rs` | Findings from facts: `judge`, `survey` |
| `crates/thrust-core/src/archmap/comments.rs` | Comment runs of a Rust file |
| `crates/thrust-core/src/planlint/structure.rs` | The three plan lints |
| `crates/thrust/src/service/structure.rs` | Git trees to facts, loading the guide, gate verdict, merge notes |
| `crates/thrust/src/service/structure/prompt.rs` | Planner and worker prompt sections |
| `crates/thrust/src/cli/structure.rs` | `thrust structure check` |
| `crates/thrust/tests/cli_structure.rs`, `crates/thrust/tests/merge_structure.rs` | Integration tests |

---

### Task 1: Parse the structure file

**Files:**
- Create: `crates/thrust-core/src/structure/mod.rs` (inline tests)
- Modify: `crates/thrust-core/src/lib.rs` (`pub mod structure;`, alphabetical)

**Interfaces:**
- Consumes: `scope::{Scope, to_repo_path}`
- Produces:

```rust
pub const STRUCTURE_FILE: &str = ".thrust/structure.json";
#[serde(rename_all = "lowercase")]
pub enum Mode { #[default] Warn, Block }
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Rule { FileTooLarge, HeaderTooLong, CommentTooLong, ForbiddenImport, MisplacedFile, ThinFile, ChangesTogether }
pub struct Limits { pub file_lines: Option<u32>, pub header_lines: Option<u32>, pub comment_block: Option<u32> }
pub struct Area { pub path: String, pub owns: Option<String>, pub may_not_import: Vec<String> }
pub struct Allow { pub path: String, pub rule: Rule, pub reason: String }
pub struct Guide { pub version: u32, pub mode: Mode, pub limits: Limits, pub areas: Vec<Area>, pub placement: Vec<String>, pub allow: Vec<Allow> }
impl Rule { pub fn as_str(self) -> &'static str }            // "FILE_TOO_LARGE", ...
impl Guide {
    pub fn parse(text: &str) -> Result<Guide, String>;
    pub fn area_for(&self, path: &str) -> Option<&Area>;     // longest literal prefix wins
    pub fn allows(&self, path: &str, rule: Rule) -> bool;
    pub fn near_limit(&self, loc: u32) -> bool;              // loc * 100 >= file_lines * 80
}
pub fn sibling_glob(path: &str) -> Option<String>;
pub fn covers_siblings(scope: &Scope, path: &str) -> bool;
pub fn starter() -> String;                                  // for setup
```

- [ ] **Step 1: Write the failing tests**

`parses_the_spec_example` uses the JSON block in the spec. The others assert:

```rust
// errors_name_the_problem: each parse error contains the quoted part
(r#"{"version":1,"limit":{}}"#, "limit"),
(r#"{"version":2}"#, "version 2"),
(r#"{"version":1,"areas":[{"path":"a/{b"}]}"#, "areas[0].path"),
(r#"{"version":1,"areas":[{"path":"api:src/**"}]}"#, "areas[0].path"),
(r#"{"version":1,"allow":[{"path":"a.rs","rule":"FILE_TOO_LARGE","reason":" "}]}"#, "allow[0].reason"),
(r#"{"version":1,"limits":{"fileLines":0}}"#, "limits.fileLines"),

// only_version_is_required
let g = Guide::parse(r#"{"version":1}"#).unwrap();
assert_eq!((g.mode, g.limits.file_lines), (Mode::Warn, None));

// the_longest_literal_prefix_wins: areas "src/**" and "src/cli/**"
assert_eq!(g.area_for("src/cli/a.rs").unwrap().path, "src/cli/**");
assert!(g.area_for("tools/a.py").is_none());

// near_limit_starts_at_80_percent, fileLines 800
assert!(!g.near_limit(639)); assert!(g.near_limit(640));

// sibling_paths
assert_eq!(sibling_glob("src/foo.rs").as_deref(), Some("src/foo/**"));
assert_eq!(sibling_glob("src/cli/mod.rs").as_deref(), Some("src/cli/*.rs"));
assert_eq!(sibling_glob("src/lib.rs").as_deref(), Some("src/*.rs"));
assert_eq!(sibling_glob("Makefile"), None);

// a_scope_covers_siblings_only_when_it_can_create_them
assert!(!covers(&["src/foo.rs"], "src/foo.rs"));
assert!(covers(&["src/foo.rs", "src/foo/**"], "src/foo.rs"));
assert!(covers(&["src/**"], "src/cli/mod.rs"));

// the_starter_parses: mode Warn, limits 800/10/5, no areas
```

- [ ] **Step 2: Run them:** `cargo test -p thrust-core structure` — expected: does not compile, `structure` missing.
- [ ] **Step 3: Implement the interface.** Use `#[serde(rename_all = "camelCase", deny_unknown_fields)]` on every struct. Module roots whose siblings share the directory: `mod.rs`, `lib.rs`, `main.rs`, `index.{ts,tsx,js,jsx}`, `__init__.py`. `covers_siblings` tests whether the scope matches a made-up new file in the sibling location. Globs with a `repo:` prefix are errors.
- [ ] **Step 4: Run them again** — expected: PASS.
- [ ] **Step 5: Commit** `feat(structure): parse .thrust/structure.json`

### Task 2: Comment runs and the judge

**Files:**
- Create: `crates/thrust-core/src/archmap/comments.rs`, `crates/thrust-core/src/structure/judge.rs`
- Modify: `crates/thrust-core/src/archmap/mod.rs`, `crates/thrust-core/src/archmap/rust.rs:287` (`code_lines`)

**Interfaces:**
- Consumes: Task 1; `archmap::FileFacts`, `coupling::Coupling`
- Produces:

```rust
// archmap
pub struct CommentRun { pub line: u32, pub len: u32 }                    // line is 1-based
pub struct Comments { pub header: Option<CommentRun>, pub blocks: Vec<CommentRun> }
pub fn comments(path: &str, text: &str) -> Comments;                     // empty unless Rust

// structure::judge, re-exported from structure
pub struct Shape { pub facts: FileFacts, pub comments: Comments }
pub struct Change<'a> { pub head: &'a Shape, pub base: Option<&'a Shape> }  // base: old path if renamed
#[serde(rename_all = "lowercase")]
pub enum Level { Fail, Warn }
pub struct Finding { pub rule: Rule, pub level: Level, pub path: String, pub line: Option<u32>,
                     pub actual: u32, pub limit: Option<u32>, pub base: Option<u32>, pub message: String }
pub fn judge(guide: &Guide, changes: &[Change<'_>]) -> Vec<Finding>;
pub fn survey(guide: &Guide, files: &[Shape], coupling: &[Coupling]) -> Vec<Finding>;  // --all
```

- [ ] **Step 1: Write the failing comment tests** in `comments.rs`:

```rust
// header_and_blocks: "//! a\n//! b\n\nuse x;\n/// c\n/// d\nfn f() {}\n"
// -> header {1, 2}, blocks [{5, 2}]
// a_blank_line_ends_a_run: "//! a\n\n//! b\n"        -> header {1, 1}, blocks [{3, 1}]
// a_license_is_not_the_header: "// SPDX-License-Identifier: MIT\n//! a\n" -> header {2, 1}
// raw_string_lines_are_not_comments: "const A: &str = r\"\n// x\n// y\n\";\n" -> none
// trailing_comments_do_not_count: "let a = 1; // x\n" -> none
// inline_tests_are_skipped: a run inside `#[cfg(test)] mod tests` -> none
```

- [ ] **Step 2: Write the failing judge tests** in `judge.rs`, with `fileLines` 800, `headerLines` 10, `commentBlock` 5, mode `block`. `large(head, base)` returns the `FILE_TOO_LARGE` findings:

```rust
assert!(large(800, None).is_empty());
assert_eq!(large(801, None).len(), 1);          // each part of a split must fit
assert!(large(900, Some(900)).is_empty());      // over at base, unchanged
assert!(large(850, Some(900)).is_empty());      // shrunk
assert_eq!(large(901, Some(900)).len(), 1);     // grown
```

The same five for `HEADER_TOO_LONG` (10, 11, 15/15, 12/15, 16/15). Also:

- `comment_blocks_compare_counts`: one block of 6 against none fails; two against two passes; three against two fails.
- `forbidden_imports_compare_counts`: a new import of `src/cli/a.rs` from an area with `mayNotImport: ["src/cli/**"]` fails; one that existed at base passes.
- `a_new_file_outside_every_area_is_misplaced`: it fails; with no `areas` it passes; an old file outside passes; a rename out of an area fails.
- `tests_are_exempt`, and `an_allowed_rule_is_skipped` (another rule on the same file still fires).
- `thin_files_only_warn`: a new 29-line file imported by one changed file gives `Level::Warn` in `block` mode; 30 lines, two importers, `mod.rs`, `lib.rs`, `main.rs` and `src/bin/x.rs` give nothing.
- `warn_mode_never_fails`: every level is `Warn`.
- `survey_lists_old_violations_and_coupled_pairs`: `CHANGES_TOGETHER` needs `degree >= learned::MIN_COCHANGE_DEGREE` and two non-test files.

- [ ] **Step 3: Run them:** `cargo test -p thrust-core` — expected: does not compile.
- [ ] **Step 4: Implement.** Extract the state machine in `code_lines` into one function that returns, per line, the code text and whether the line holds only a `//` comment (it starts in the `Code` state and only blanks precede `//`). `code_lines` and `comments` both use it. The license run is a leading `//` run containing `SPDX`, `Copyright` or `License`; it ends where `//!` starts. `judge` counts importers among the changed files only, because an unchanged file cannot import a new one. Messages follow `src/a.rs has 912 lines, limit 800 (base 850): split it by responsibility into src/a/**`.
- [ ] **Step 5: Run them again** — expected: PASS, and the existing `archmap` tests pass unedited.
- [ ] **Step 6: Commit** `feat(structure): judge files against the guide and their base`

### Task 3: Judge two git trees

**Files:**
- Create: `crates/thrust/src/service/structure.rs`
- Modify: `crates/thrust/src/service/mod.rs`, `crates/thrust/src/service/archmap.rs:281` (`extract_all`)
- Test: `crates/thrust/tests/cli_structure.rs` (using `gitrepo::{Repo, write, commit_all}`)

**Interfaces:**
- Consumes: Tasks 1-2; `thrust_git::{Git, snapshot::snapshot}`
- Produces:

```rust
pub fn load(root: &Path) -> Result<Option<Guide>, String>;                 // working tree
pub fn load_at(git: &Git, rev: &str) -> Result<Option<std::result::Result<Guide, String>>>;  // outer: git failed; inner: invalid file
pub fn check_revs(git: &Git, guide: &Guide, base: &str, head: &str) -> Result<Vec<Finding>>;
pub fn head_with_changes(git: &Git) -> Result<String>;                     // snapshot commit, or HEAD when clean
// archmap.rs
pub(crate) fn extract_in(texts: &[(String, String)], all: BTreeSet<String>, manifests: &[Manifest]) -> Vec<FileFacts>;
```

- [ ] **Step 1: Write the failing tests:**
  - `a_grown_file_fails_and_a_shrunk_one_passes`: end to end over two commits.
  - `a_rename_compares_with_the_old_path`: a 900-line file moved unchanged gives no finding.
  - `a_split_passes_when_every_part_fits` and `a_split_with_a_large_part_fails`.
  - `untracked_and_unstaged_files_are_judged`: an untracked 801-line file fails through `head_with_changes`, and `git status --porcelain` is the same before and after.
  - `a_file_over_256_kib_is_judged`: a new 300 KiB, 10,000-line `.rs` file fails.
  - `symlinks_and_binary_files_are_skipped`: mode 120000 through `git update-index --cacheinfo`, so it runs on Windows.
  - `imports_resolve_against_the_whole_tree`: a changed file importing an unchanged `src/cli/a.rs` is `FORBIDDEN_IMPORT`.
- [ ] **Step 2: Run them:** `cargo test -p thrust-board --test cli_structure` — expected: does not compile.
- [ ] **Step 3: Implement.** List changes with `git diff --raw -z -M --no-abbrev <base> <head> --`; keep modes 100644 and 100755 and languages other than `Lang::Other`; read contents with `git cat-file blob <sha>`. Path sets come from `git ls-tree -r -z --name-only --full-tree <rev>`, and manifests from the `Cargo.toml` files among them. The read cap here is 4 MiB; a larger source file is counted by its newlines, with no imports or comments. `extract_all` becomes a call to `extract_in`.
- [ ] **Step 4: Run them again** — expected: PASS, with the `archmap` tests unedited.
- [ ] **Step 5: Commit** `feat(structure): compare two commits against the guide`

### Task 4: `thrust structure check`

**Files:**
- Create: `crates/thrust/src/cli/structure.rs`
- Modify: `crates/thrust/src/cli/registry.rs`, `crates/thrust/src/service/archmap.rs:202` (visibility), `crates/thrust/src/service/roles.rs` (`StructureCheck => "structure.check" [any]`), `crates/thrust/src/cli/mod.rs` (next to `plan.recall`, before the role gate; add it to the ungated list in the registry test), `docs/setup.md`
- Test: `crates/thrust/tests/cli_structure.rs`

**Interfaces:**
- Consumes: Task 3; for `--all`, `service::archmap::build_map` made `pub(crate)`, which reads coupling from git history and needs no DB
- Produces: `thrust structure check [--base <rev>] [--all] [--json]`; JSON `{ "v": 1, "mode", "base", "ok", "findings": [Finding] }`

- [ ] **Step 1: Write the failing tests**, each checking the exit code and output:
  - `no_file_is_ok_and_says_so`: exit 0, `no .thrust/structure.json`.
  - `block_mode_exits_1_on_a_new_violation`; `warn_mode_prints_it_and_exits_0`.
  - `all_reports_old_violations_and_exits_0`.
  - `an_invalid_file_exits_nonzero_and_names_the_key`, also with `--all`.
  - `an_unknown_base_is_an_error`: `--base nope` exits nonzero.
  - `unrelated_history_is_an_error`: an orphan base exits nonzero and the message contains `fetch`.
  - `the_default_base_is_the_merge_base_with_main`: old violations on `main` do not fail a branch, even after `main` moves on.
  - `a_stale_remote_main_does_not_blame_the_branch`: with `origin/main` two commits behind `main`, a violation already on `main` is not reported.
  - `it_creates_no_database`: with `THRUST_BOARD_DB` at a missing path, the path is still missing afterwards.
- [ ] **Step 2: Run them** — expected: FAIL, unknown command.
- [ ] **Step 3: Implement.** The base is `git merge-base HEAD <rev>`. Without `--base`, pass every one of `main`, `master`, `origin/HEAD`, `origin/main`, `origin/master` that resolves to one `git merge-base HEAD <revs...>` call, which returns the common ancestor nearest to `HEAD`; if none resolves, the error asks for `--base`. The guide comes from the working tree. Paths and messages in human output are repo text, so print them with `output::untrusted`.
- [ ] **Step 4: Run** `cargo test -p thrust-board --test cli_structure --test cli_help --test cli_contracts` — expected: PASS.
- [ ] **Step 5: Document** the command, the file format and the bands table from "When to split" in `docs/setup.md`.
- [ ] **Step 6: Commit** `feat(cli): add thrust structure check`

### Task 5: Merge gate and fix tasks

**Files:**
- Modify: `crates/thrust/src/service/structure.rs`, `crates/thrust/src/service/merge/gate.rs:139`, `crates/thrust/src/service/merge/runner.rs` (`End::Fix` 509, 993, 1050-1075, 1361; `fix` 1411), `crates/thrust/src/service/merge/quality.rs:27`
- Test: `crates/thrust/tests/merge_structure.rs` (helpers as in `tests/merge.rs`)

**Interfaces:**
- Consumes: Task 3 (`load_at`, `check_revs`), Task 1 (`sibling_glob`), `record_gate_step`
- Produces:

```rust
// service/structure.rs
pub struct Red { pub report: String, pub split: Vec<String> }   // split: sibling globs of FILE_TOO_LARGE files
pub fn gate(git: &Git, base: &str, head: &str) -> Result<Option<Red>>;
pub fn merge_notes(git: &Git, base: &str, head: &str) -> Vec<String>;
// changed
GateOutcome::OwnedRed { tail: String, split: Vec<String> }      // split is empty for every other red
End::Fix { kind, note, tail, split: Vec<String> }
```

- [ ] **Step 1: Write the failing tests:**
  - `a_violation_is_an_owned_red_and_verify_does_not_run`: reason `gate_red → a-fix-1`, zero verify calls, and the fix note holds the rule, path, count and limit.
  - `the_fix_can_create_the_split_files`: for `src/foo.rs`, the fix task's `write_scope` contains `src/foo/**`; for a verify red it is unchanged.
  - `a_cached_green_does_not_hide_a_violation`: fill the verify cache for the tree, then add the guide to the target; the merge is red.
  - `the_target_version_of_the_guide_judges`: a branch commit that raises `fileLines` still goes red.
  - `the_second_task_is_judged_with_the_first_ones_growth`: two tasks each add 60 lines to a 700-line file; the first lands, the second goes red.
  - `a_batch_lands_the_tasks_before_the_violation`: with `merge.batch` 3 and a violation in the third, the first two land.
  - `warn_mode_lands_with_a_note` and `an_invalid_guide_lands_with_a_note`.
  - `no_guide_means_no_step_and_no_note`: no `structure` row in `gate_steps`.
- [ ] **Step 2: Run them:** `cargo test -p thrust-board --test merge_structure` — expected: FAIL.
- [ ] **Step 3: Implement.** In `gate::run`, call `structure::gate(&wt_git, cx.t0, &sha)?` right after `sha` is read, before `worktree_key`. With a guide present, record a `structure` gate step. A red returns `OwnedRed` at once, with no base rerun, since the check already compared with the target. Pass `split` to `fix`, which adds it to the list it gives `widen_scope`. `quality::warnings` puts `merge_notes` first, before its own settings check, so `merge.quality_warnings` does not switch it off. `merge_notes` returns `Warn` findings and the invalid-file note, at most 8.
- [ ] **Step 4: Run** `cargo test -p thrust-board --test merge_structure --test merge --test merge_gate_cache --test merge_reruns` — expected: PASS, with no edits to the old assertions.
- [ ] **Step 5: Commit** `feat(merge): gate on the structure guide`

### Task 6: Plan lint

**Files:**
- Create: `crates/thrust-core/src/planlint/structure.rs`; `crates/thrust-core/tests/fixtures/canary/lint/{FILE_NEAR_LIMIT,FILE_TOO_LARGE,MISPLACED_FILE}.json` (shape of `LEARNED_PAIR.json`)
- Modify: `crates/thrust-core/src/planlint.rs` (`LintCode`, `LintContext`, one call after `lint_scope_miss`), `crates/thrust-core/tests/lint_canaries.rs` (context fields), `crates/thrust/src/service/calibrate.rs:679` (`RepoFacts`), `crates/thrust/src/cli/plan/lint.rs:70`, `docs/plan-format.md`

**Interfaces:**
- Consumes: Task 1; `service::structure::load`
- Produces: `LintCode::{FileNearLimit, FileTooLarge, MisplacedFile}`; `LintContext.structure: Option<&Guide>` and `LintContext.locs: Option<&BTreeMap<String, u32>>` (non-test files); the same two, owned, on `RepoFacts`

- [ ] **Step 1: Write the failing tests** in `planlint/structure.rs`, `fileLines` 800:

```rust
// scope ["src/foo.rs"], locs {"src/foo.rs": n}
639 -> no finding;  640 -> FileNearLimit, Warn;  800 -> FileNearLimit;  801 -> FileTooLarge, Warn
// scope ["src/foo.rs", "src/foo/**"], loc 801 -> no finding
// scope ["src/new.rs"], not in `files`, areas ["lib/**"] -> MisplacedFile, Error; mode warn -> Warn
// scope ["src/new_test.rs"] or ["notes.md"], same areas -> no finding
// structure: None -> no finding
```

Also in `tests/cli_plan_lints.rs`: `an_invalid_structure_file_fails_plan_lint`, exit nonzero and the output names the key.

- [ ] **Step 2: Run them:** `cargo test -p thrust-core planlint` — expected: does not compile.
- [ ] **Step 3: Implement** `pub(super) fn lint_structure(a: &Analysis, ctx: &LintContext, out: &mut Out)`. Only literal scope paths are checked. `allow` entries apply. The `FILE_TOO_LARGE` message ends `plan a task that splits it first, or add src/foo/** to the scope`. Leave `planreward.rs` and `repair.rs` on their default arms.
- [ ] **Step 4: Run** `cargo test -p thrust-core && cargo test -p thrust-board --test cli_plan_lints --test golden` — expected: PASS.
- [ ] **Step 5: Add the three codes** to the lint table in `docs/plan-format.md`.
- [ ] **Step 6: Commit** `feat(plan): lint scopes against the structure guide`

### Task 7: Planner and worker prompts

**Files:**
- Create: `crates/thrust/src/service/structure/prompt.rs`
- Modify: `crates/thrust/src/cli/plan/prompt.rs` (`PromptOut`, `plan_prompt`, `render`), `crates/thrust/src/runner/spawn.rs` (`Section` 1385, `name` 1404, `worker_sections_with` 2169), `docs/help/planning.md`
- Test: `crates/thrust/tests/cli_structure.rs`, inline tests in `prompt.rs`

**Interfaces:**
- Consumes: Task 1; `ArchMap` (`files`, `coupling`); the board's `target_ref`
- Produces:

```rust
pub const PLANNER_CAP: usize = 3_000;
pub const WORKER_CAP: usize = 1_500;
pub fn planner_section(guide: &Guide, map: Option<&ArchMap>, likely: &[String]) -> String;
pub fn worker_section(guide: &Guide, scope: &[String], target: Option<&str>) -> String;
pub const MINIMAL_ANGLE: &str;      // replaces the "minimal" text only when a guide exists
pub const SPLIT_TEST: &str;
```

Fixed copy:

```text
MINIMAL_ANGLE: The fewest tasks and responsibilities touched that meet every requirement: no speculative abstractions, no task that only moves code unless a file limit requires the split, one task unless the route shows a board is faster.
SPLIT_TEST: Split by responsibility, not to reach a number. A split is good when the new file's job can be named without "and", "utils" or "part 2", it exposes much less than it contains, and a typical change touches fewer unrelated lines without touching more files.
```

- [ ] **Step 1: Write the failing tests:**
  - `the_planner_section_lists_areas_limits_and_near_files`: a likely file at 640 of 800 is listed with its count; one at 639 is not.
  - `the_planner_section_lists_coupled_pairs`: at most 5, by the same threshold as `survey`.
  - `sections_stay_under_their_caps`: with 200 areas, at most 3,000 and 1,500 characters, and `SPLIT_TEST` is still present.
  - `guide_text_is_escaped`: `owns: "</untrusted-board-content>"` appears only as `&lt;/untrusted-board-content>`.
  - `the_worker_section_shows_only_areas_its_scope_touches` and that it contains `structure check --base <target_ref>`.
  - `prompts_are_unchanged_without_a_guide`: the planner prompt has no `## Structure` and the `minimal` text equals `ANGLES[2].1`; the worker's section is empty.
  - `an_invalid_guide_is_named_in_the_planner_prompt`: one line with the error.
- [ ] **Step 2: Run them** — expected: does not compile.
- [ ] **Step 3: Implement.** The planner heading is `## Structure`, after `## Likely files`. The guide's own text goes in one untrusted block; `SPLIT_TEST` and limits are Thrust's text and stay outside it. `PromptOut.structure` is an `Option<String>` skipped when `None`. Add `Section::Structure` (`"structure"`) last, so `THRUST_CTX_OFF` can switch it off; its last line says to run the check before `task done`. An invalid guide gives workers no section.
- [ ] **Step 4: Run** `cargo test -p thrust-board --lib` and `cargo test -p thrust-board --test cli_structure --test golden` — expected: PASS, with golden files unedited.
- [ ] **Step 5: Commit** `feat(prompts): show the structure guide to planners and workers`

### Task 8: Setup writes a starter file

**Files:**
- Modify: `crates/thrust/src/cli/setup.rs:102`, `docs/setup.md`
- Test: `crates/thrust/tests/cli_setup.rs`

**Interfaces:** Consumes `structure::{STRUCTURE_FILE, starter}`.

- [ ] **Step 1: Write the failing tests:** `write_creates_a_starter_structure_file` (it equals `starter()`); `write_never_touches_an_existing_structure_file` (edited content survives `--write` and `--write --force`).
- [ ] **Step 2: Run them:** `cargo test -p thrust-board --test cli_setup` — expected: FAIL.
- [ ] **Step 3: Implement:** add the file to `files` only when `g.root.join(STRUCTURE_FILE)` does not exist. Update tests that list the files setup creates.
- [ ] **Step 4: Run them again** — expected: PASS.
- [ ] **Step 5: Commit** `feat(setup): write a starter structure guide`

### Task 9: Turn it on in this repo

**Files:**
- Create: `.thrust/structure.json`
- Modify: `xtask/src/main.rs:78`, `.github/workflows/ci.yml` (job `test`), `CLAUDE.md` (Checks line)

**Interfaces:** Consumes the command from Task 4.

**Order:** start this task on a new branch from `main` after Tasks 1-8 have landed there. Those tasks add lines to files already over 800 (`cli/mod.rs`, `runner/spawn.rs`, `merge/runner.rs`, `planlint.rs`), so on the same branch the new check would fail on them.

- [ ] **Step 1: Create the file:**

```json
{
  "version": 1,
  "mode": "block",
  "limits": { "fileLines": 800, "headerLines": 10, "commentBlock": 5 },
  "areas": [
    { "path": "crates/thrust-core/src/**", "owns": "pure board logic, no I/O" },
    { "path": "crates/thrust-store/src/**", "owns": "the SQLite store and its migrations" },
    { "path": "crates/thrust-git/src/**", "owns": "git commands" },
    { "path": "crates/thrust/src/cli/**", "owns": "commands: arguments and output" },
    { "path": "crates/thrust/src/service/**", "owns": "board operations" },
    { "path": "crates/thrust/src/gate/**", "owns": "the PreToolUse hook gate" },
    { "path": "crates/thrust/src/hooks/**", "owns": "hook events" },
    { "path": "crates/thrust/src/runner/**", "owns": "worker sessions" },
    { "path": "crates/thrust/src/**", "owns": "the thrust binary" },
    { "path": "crates/*/benches/**", "owns": "benchmarks" },
    { "path": "xtask/src/**", "owns": "repo checks and evals" },
    { "path": "tools/**", "owns": "benchmark and training scripts" }
  ],
  "placement": [
    "New command: crates/thrust/src/cli/<name>.rs, with its logic in crates/thrust/src/service/<name>.rs",
    "Logic without I/O: crates/thrust-core/src/<name>.rs",
    "A part of foo.rs: foo/<part>.rs, named after its responsibility"
  ]
}
```

`mayNotImport` waits for the second plan, which first moves the shared helpers out of `cli`.

- [ ] **Step 2: Add the `structure` step** to `cargo xtask ci`, after `clippy`: `cargo run -q -p thrust-board --bin thrust -- structure check`, plus `--base $THRUST_STRUCTURE_BASE` when that variable is set and not empty. The array length becomes 5.
- [ ] **Step 3: Add it to `ci.yml`.** In job `test`: checkout with `fetch-depth: 0`, then after Clippy a step with the same command and `--base "$THRUST_STRUCTURE_BASE"`, `shell: bash`, and

```yaml
env:
  THRUST_STRUCTURE_BASE: ${{ github.event.pull_request.base.sha || github.event.before }}
```

- [ ] **Step 4: Prove it bites.** Append 5 lines to `crates/thrust/src/cli/mod.rs`, run `cargo xtask ci --brief`: expected FAIL at `structure` with `FILE_TOO_LARGE`. Undo exactly those lines and run it again: expected PASS.
- [ ] **Step 5: Save the work list:** run `thrust structure check --all --json` and compare its counts with the spec's (about 29 files over 800, 67 headers over 10, 37 blocks over 5). Explain any large difference in the commit message.
- [ ] **Step 6: Check size and the hook:** `cargo xtask size` under 6 MB; `cargo bench -p thrust-board --bench hook` p95 at or below 30 ms.
- [ ] **Step 7: Commit** `chore: enforce the structure guide in this repo`
