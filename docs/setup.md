# thrust setup

`thrust setup` looks at a repo and reports what a board needs: the stack, the verify command,
the Claude Code agents, skills and MCP servers already there, tool versions and a summary of the
architecture map. With `--write` it writes `.thrust/settings.json`, `.thrust/architecture.md`,
the [worker profile](#the-worker-profile) under `.thrust/worker/` and, where the repo has none, a
starter [`.thrust/structure.json`](#thruststructurejson).
The `/thrust-board:setup` skill drives it: a short intake, the report, plugin installs the person
confirms one by one, then `thrust setup --write`.

```
thrust setup [--json] [--write] [--force] [--skills] [--no-intake]
             [--mode shared|worktree] [--approval auto|manual] [--workers auto|auto:N|N|unlimited]
thrust skill lint <path>...
```

- `--json`: the report as one JSON line. Without `--write` setup writes no file.
- `--write`: write `.thrust/settings.json`, `.thrust/architecture.md`, the worker profile and a
  missing `.thrust/structure.json`. A file someone edited since setup last wrote it is refused
  unless `--force` is given; an edited worker profile file is kept instead, and an existing
  structure file is never touched (see [Writing and edits](#writing-and-edits)).
- `--skills` (with `--write`): also write the generated repo skills (see
  [Generated skills](#generated-skills-d4)).
- `--no-intake`: leave the intake questions out of the report. Workers and headless runs pass
  it; the answers then take their defaults.
- `--mode`, `--approval`, `--workers`: the intake answers, written into `settings.json`.

Setup never opens or creates the board DB and makes no network call, `--session` included.
`--force` and `--skills` without `--write` are usage errors (exit 2).

`thrust skill lint` checks each skill file for frontmatter (`name`, `description`), the size
limit, and repo text outside `<untrusted-board-content>`; it prints each problem with its line
and exits 1 on any problem.

## Who installs plugins (D1)

thrust never runs `claude plugin install`. The report lists each recommendation's install
command as an argv (`["claude", "plugin", "install", "<plugin>@<marketplace>"]`). The setup skill
shows each one, and runs it only after the person confirms that plugin. Workers and headless
runs install nothing.

## The report (`--json`)

```json
{
  "stacks": [{"name": "rust", "root": "", "manager": "cargo", "frameworks": []}],
  "verify": ["cargo", "xtask", "ci"],
  "claude": {"agents": ["reviewer"], "skills": ["self-test"], "mcpServers": ["db"],
             "claudeMd": true},
  "tools": {"cargo": "cargo 1.89.0", "git": "git version 2.47.0"},
  "architecture": {"files": 120, "modules": ["crates/thrust"], "contracts": [], "hotspots": []},
  "warnings": []
}
```

| Field | Meaning |
| --- | --- |
| `stacks[]` | One per manifest root: `name` (`rust`, `node`, `python`, `go`), `root` (repo-relative directory, `""` for the root), `manager` (`cargo`, `pnpm`, `npm`, `yarn`, `bun`, `uv`, `poetry`, `pip`, `go`, or `null`), `frameworks` (lower-case names such as `react`, `next`, `django`). |
| `verify` | The board verify command as an argv, or `null` when none was found. |
| `claude` | Names only, sorted: `agents` (`.claude/agents/<name>.md`), `skills` (`.claude/skills/<name>/SKILL.md`), `mcpServers` (`.mcp.json` `mcpServers` keys), `claudeMd` (a root `CLAUDE.md` exists). |
| `tools` | Program name to its `--version` output. |
| `architecture` | From the cached architecture map, or `null`: `files` covered, up to 10 each of `modules` (by rank), `contracts` and `hotspots`. |
| `warnings` | What detection could not settle. |

The setup command adds the recommendations (`name`, `description`, `install`, `reason`,
`warning`), `workerProfile` (`mcpServers`: the repo MCP servers workers get, `leftOut`: those
the catalog does not approve, `pluginDir`) and, unless `--no-intake`, the intake questions to its
output. A planner reads `workerProfile` and `claude` to name the repo's tooling on its tasks. Repo-derived text
(paths, names, descriptions) appears in text output only inside `<untrusted-board-content>`.

Detection reads only the listing: every tracked path, plus the content (at most 64 KiB each,
the first 200 in path order) of manifests and toolchain pins by file name at any depth
(`Cargo.toml`, `package.json`, `pnpm-workspace.yaml`, `pyproject.toml`, `requirements.txt`,
`setup.cfg`, `go.mod`, `go.work`, `Makefile`, `justfile`, `rust-toolchain[.toml]`, `.nvmrc`,
`.node-version`, `.python-version`, `.tool-versions`) and, at the root, `.cargo/config.toml`,
`.cargo/config`, `.mcp.json`, `.claude/settings.json`, `.claude/agents/*.md` and
`.claude/skills/<name>/SKILL.md`.

## The intake

At most three questions, each with a default; `--no-intake`, workers and headless runs take the
defaults without asking.

| Id | Question | Options | Default |
| --- | --- | --- | --- |
| `mode` | Run each task in its own worktree with a merge queue, or all in one checkout? | `worktree`, `shared` | `worktree` |
| `approval` | Land verified tasks automatically, or wait for your approval? | `auto`, `manual` | `auto` |
| `workers` | How many headless workers may run at once? | `auto`, `1`, `2`, `4` (any `auto:N` or `N`), `unlimited` | `auto` |

## `.thrust/settings.json`

```json
{
  "version": 1,
  "verify": ["cargo", "xtask", "ci"],
  "workers": "auto",
  "mode": "worktree",
  "approval": "auto",
  "rails": {
    "turnCap": null,
    "timeout": "30m",
    "fixLimit": 2,
    "maxDepth": 2,
    "maxChildren": 1,
    "maxDescendants": 16
  }
}
```

Every field is optional when read; a missing or `null` field takes its default. Unknown fields are
ignored. `board create` refuses a value it would use but cannot read in `mode`, `approval`,
`autonomy` or `rails`; `thrust run` does so for `workers`, `run.mode`, `rails.turnCap`,
`rails.timeout` and `experiments`. Elsewhere such a value means the default.

A flag beats an environment variable, which beats the value saved on the board, then this file, then
the built-in default. `mode`, `approval`, `autonomy`, `rails.fixLimit` and the nesting limits are
copied onto a board when it is created, and a child board copies its parent's: editing the file later
changes new boards only (`thrust ui set` changes an open one). `thrust doctor` prints each setting's
effective value and where it comes from.

| Field | Default | Meaning |
| --- | --- | --- |
| `version` | `1` | The format version. |
| `verify` | detected, else `null` | The board verify command as an argv (no shell). `null`: none; `board create` needs one given. |
| `workers` | `"auto"` | `thrust run --workers`: `auto` (memory-aware admission), `auto:N` (at most N), `N` (fixed) or `unlimited` (ready tasks and memory limit sessions). |
| `mode` | `"worktree"` | Board mode: `worktree` (a worktree per task, merge queue) or `shared` (one checkout). |
| `approval` | `"auto"` | Worktree boards: `auto` lands a verified task; `manual` waits for a person. |
| `merge.batch` | `4` | The most queued items of a board the merge queue verifies together, in one run of the verify ([docs/operations.md](operations.md#batched-merge-verification)). `1` verifies each item alone. |
| `rails.turnCap` | `null` | `thrust run --turn-cap` per session; `null` for no cap. |
| `rails.timeout` | `"30m"` | `thrust run --timeout` per session (`30m`, `2h`). |
| `rails.fixLimit` | `2` | Fix tasks the merge queue may add to one chain, 0 to 3 (`ui set --fix-limit`). |
| `rails.maxDepth` | `2` | Child-board nesting depth below the root board. |
| `rails.maxChildren` | `1` | Unsettled child boards per task. |
| `rails.maxDescendants` | `16` | Boards under one root board. |
| `run.mode` | absent | `default`, `overnight`, `thrifty` or `turbo`. `thrust run`'s execution mode when `--mode` is not given ([operations.md](operations.md#execution-modes)). Not written by `thrust setup`; `--write` keeps it. Absent means `default`. |
| `autonomy` | absent | `manual` or `bounded`: the autonomy a new board starts with ([autonomy.md](autonomy.md)). Absent means `manual`. Not written by `thrust setup`; `--write` keeps it. |
| `learn` | absent | `on` or `off`. `off`: sessions here record no failed commands, checks, edits or commits, and are shown no lessons ([PRIVACY.md](PRIVACY.md)). Absent means `on`. |
| `loop.protected`, `loop.todo` | absent | More paths whose changes the loop holds for you, and the TODO file it reads (`TODO.md` when absent); see `thrust help loop`. |
| `experiments.verifier`, `experiments.judge` | absent | `off` or `shadow`. `THRUST_VERIFIER` and `THRUST_JUDGE` win. |
| `experiments.adaptiveRoute` | absent | `off`, `shadow` or `on`. `--adaptive-route` wins. |
| `experiments.subagentHint` | absent | `off` or `on`. `THRUST_SUBAGENT_HINT` wins. |
| `verifier.mode`, `verifier.model` | absent | `mode` is the earlier name of `experiments.verifier`, which wins when both are set. `shadow` turns on the fresh read-only verifier that reviews each gated task's diff and changes nothing; `model` names the model, `sonnet` by default. `THRUST_VERIFIER` and `THRUST_VERIFIER_MODEL` win ([operations.md](operations.md#fresh-read-only-verifier-shadow)). Not written by `thrust setup`; `--write` keeps them. |

## `.thrust/structure.json`

A repo states its structure here. A person owns it; `.thrust` is protected, so workers cannot
write it. Without the file nothing is checked.

`thrust setup --write` creates a starter one (`warn` mode, limits only) when the path holds
nothing. From then on the file is the person's: no setup run replaces, refuses or deletes it,
with or without `--force`, even if it cannot be parsed or is a dangling link.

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

- Every field except `version` is optional. A missing limit is not checked.
- `mode` is `warn` (the default) or `block`.
- `path` and `mayNotImport` are globs with the syntax of a task's `writeScope`. If several areas
  match a file, the one with the longest literal prefix wins.
- A `path` or `mayNotImport` entry whose last segment has no `*` or `?` also covers everything
  under it (`src/db` is `src/db` and `src/db/**`); a trailing slash is an error.
- The gate reads the file at the target branch and a worker reads its worktree's, so commit it to
  the target branch.
- An unknown key, unknown version or bad glob is an error that names it.
- `allow` needs a reason.

| Code | Fails when |
| --- | --- |
| `FILE_TOO_LARGE` | non-blank lines exceed `fileLines`; Rust inline tests do not count |
| `HEADER_TOO_LONG` | the comment block at the top of the file exceeds `headerLines` |
| `COMMENT_TOO_LONG` | another run of comment lines exceeds `commentBlock` |
| `FORBIDDEN_IMPORT` | a file imports a path in its area's `mayNotImport` |
| `MISPLACED_FILE` | a new source file is in no area (only when `areas` is set) |

`THIN_FILE` (a new file under 30 non-blank lines with one importer; module roots and binaries are
exempt) and `CHANGES_TOGETHER` (two files the history couples, only with `--all`) are warnings in
either mode. Test files are exempt from all rules.

### `thrust structure check`

```
thrust structure check [--base <rev>] [--all] [--json]
```

It judges the working tree, untracked files included, with the working tree's guide. A change
fails only if it adds a violation or worsens one. The base is `git merge-base HEAD <rev>`; without
`--base` it is the common ancestor nearest to `HEAD` of `main`, `master`, `origin/HEAD`,
`origin/main` and `origin/master`. A shallow clone needs its full history.

- Exit 1: a new violation in `block` mode, an invalid file, or no usable base.
- `--all` lists every current violation. It is a report, so it exits 0 when the file is valid.
  It compares with no base, so `--all` with `--base` is refused.
- Without the file it says so and exits 0.
- It leaves `HEAD`, the index and your files alone, but stores a snapshot of the tree in git's
  object database. It never opens the board DB.

`--json` prints `{ "v": 1, "mode", "base", "ok", "findings" }`. `mode` is the file's, and `base`
is the commit compared with (`null` with `--all`; both are `null` without the file). A finding has
`rule`, `level`, `path`, `line`, `actual`, `limit`, `base` and `message`. `actual` and `base` are
line counts for size rules, but violation counts for `COMMENT_TOO_LONG` and `FORBIDDEN_IMPORT`.
For `THIN_FILE` they are lines, and for `CHANGES_TOGETHER` the coupling degree.

### When to split

Split by responsibility. The line count triggers a review; it is not a target. These bands are
judgment calls:

| Non-blank production lines | Guidance |
| --- | --- |
| under 100 | fine with a clear purpose; question it if it only forwards calls |
| 150-500 | normal |
| 500-800 | split if it holds several responsibilities |
| over 800 | split, or a person records the reason in `allow` |

A split is good when the new file's job can be named without "and", "utils" or "part 2", it exposes
much less than it contains, and a typical change touches fewer unrelated lines without touching
more files.

## The plugin catalog

The catalog is `plugins/thrust-board/catalog.toml`, a hand-written text file. Its format is a
strict subset of TOML that thrust parses itself (no TOML crate is a dependency), so the file
stays valid TOML:

```toml
# Comments and blank lines are ignored.
[[plugin]]
name = "rust-analyzer-lsp"
description = "Rust language server for go-to-definition and diagnostics"
install = ["claude", "plugin", "install", "rust-analyzer-lsp@claude-plugins-official"]
when = "stack:rust"

[[plugin]]
name = "heavy-thing"
description = "Deep reviews"
install = ["claude", "plugin", "install", "heavy-thing@some-marketplace"]
when = "warn"
warn = "Adds several seconds to every session start."
```

The rules, each enforced with the offending line in the error:

- A line is blank, a comment (first non-space character `#`), the header `[[plugin]]`, or one
  `key = value` pair. No other TOML (tables, inline tables, dotted keys, multi-line values,
  literal `'...'` strings, trailing comments) is accepted.
- Every pair belongs to the `[[plugin]]` header above it; a pair before the first header is an
  error.
- A value is a basic string in double quotes (escapes `\"` and `\\` only) or a one-line array of
  such strings: `["a", "b"]`.
- Keys: `name` (string, required, unique in the catalog, letters, digits, `-`, `_`, `.`),
  `description` (string, required), `install` (array, required, starting `"claude", "plugin",
  "install"` and naming one plugin), `when` (string, required), `warn` (string, required exactly
  when `when = "warn"`). An unknown or repeated key is an error.
- `when` is `"always"` (every repo), `"stack:<a>[,<b>...]"` (when a detected stack's `name` or
  one of its `frameworks` is listed, compared in lower case), or `"warn"` (every repo, shown with
  the `warn` text).

A missing required key is reported at its entry's `[[plugin]]` line; an empty file is a catalog
with no entries. Recommendations keep catalog order. Each one's `reason` is `always`,
`stack:<matched name>` or `warn`.

An `[[mcp]]` header instead approves a repo MCP server for the worker profile: its keys are
`name` (the `.mcp.json` `mcpServers` key, unique among `[[mcp]]` entries) and `description`,
both required; any other key is an error. The shipped catalog approves none, so by default
workers get only thrust's own server.

```toml
[[mcp]]
name = "db"
description = "The repo's database server, read-only"
```

## The worker profile

`--write` writes three files under `.thrust/worker/` for headless workers (`thrust run`):

- `mcp.json`: the worker's `--mcp-config`. Server `thrust` runs this thrust binary as
  `thrust mcp`, taking the session, DB and headless flag from the worker's environment. Each
  `.mcp.json` server the catalog's `[[mcp]]` list approves is copied as it is, minus `env`
  entries that would bill an API account (`ANTHROPIC_*`, `CLAUDE_CODE_*`, `OPENAI_*`, `CODEX_*`,
  `AI_GATEWAY_*`, `AWS_BEARER_TOKEN_BEDROCK`). A repo server named `thrust` is always left out.
- `CLAUDE.md`: a short worker brief (scope, `run_check` with a filter, `task done`, a 5-line
  final message). Fixed text, no repo content.
- `plugin-dir.json`: `{"version": 1, "pluginDir": ...}`, the thrust-board plugin directory for
  `--plugin-dir`: `THRUST_PLUGIN_DIR` when it is a plugin directory, else `plugins/thrust-board`
  when the repo carries the plugin, else `null`.

The runner uses `.thrust/worker/mcp.json` when the worktree has one, else thrust's server alone.
These files are the person's to edit: setup never overwrites an edited one (it reports `kept`).

## Writing and edits

`.thrust/setup.lock` records, for each file setup wrote, a hash of its content as written
(FNV-1a 64 of the text with CRLF read as LF, so a `core.autocrlf` checkout is no edit):

```json
{"version": 1, "files": {".thrust/settings.json": "fnv1a64:...", ".thrust/architecture.md": "fnv1a64:..."}}
```

On `--write` each file is, in this order of checks:

| Action | When |
| --- | --- |
| `created` | It does not exist. |
| `unchanged` | It already holds exactly the new content; not touched. |
| `updated` | It still matches the hash in the lock (setup's own output), and the new content differs; replaced. |
| `overwritten` | It matches neither (someone edited it, or it has no lock entry), and `--force` was given. |
| `kept` | A worker profile file as above without `--force`: left as it is, no error, no lock change. |
| refused | Any other file as above without `--force`: CONFLICT naming each such file, exit 1, and nothing is written. |

So a file that merely differs from what setup would write now (new answers, a changed repo) is
replaced as long as nobody edited it; only an edit since setup's last write, or a file setup
never wrote, needs `--force`. The lock is rewritten only when a hash changes. A file or a link
where one of setup's directories should be (`.thrust`, `.claude/skills/<name>`) is refused with
INVALID before anything is written. `--json` lists each file's `path` and `action` in
`written`: settings, architecture, the skills with `--skills`, the structure file when this run
creates it, then the three worker profile files.

The [structure file](#thruststructurejson) is outside this rule: an existing one is not read,
compared or listed.

`thrust map arch --write` writes `.thrust/architecture.md` through the same writer and records
its hash in the lock, so the next `thrust setup --write` replaces it as setup's own output.

## Generated skills (D4)

`thrust setup --write --skills` writes into the target repo, through the same lock and edit
rule:

- `.claude/skills/self-test/SKILL.md` (`name: self-test`): what "done" means (the verify command
  passes and the criteria tests pass, never claimed without running them), the verify argv, each
  stack's test commands, where the tests live (test directories and test files by naming
  convention from the listing, with file counts), the packages from the map's manifests with
  their test scripts, and how to run one test per detected stack.
- `.claude/skills/repo-architecture/SKILL.md` (`name: repo-architecture`): the map's modules by
  rank with their dependencies, contract files, hotspots, entry points (`main`, `lib`, `index`,
  `__main__` files and `src/bin/`, by rank) and how to keep parallel tasks' write scopes
  disjoint, with one suggested scope per module. Outside git (no map) it lists the detected
  stacks and says why there is no map.

The frontmatter (`name`, `description`) and the prose are fixed by thrust; the descriptions say
when to use each skill. Repo-derived text (paths, package and module names, commands, scripts)
appears only as list items inside `<untrusted-board-content>` blocks, made single-line with `<`
escaped as `&lt;` and each backtick as `'` (so no name can close the block, open a fence or end
a code span); the skills contain no fenced blocks. Each list shows at most 12 items and counts
the rest, and each name is cut at a fixed length, so any repo stays far under the lint's
500-line and 32 KiB caps.

Both are checked with `thrust skill lint` before anything is written; a generated skill that
fails it is a thrust bug and the run stops with INVALID and every problem, writing nothing. A
skill already in the repo that setup did not write (a hand-written `self-test`) is refused like
any edited file unless `--force` is given.
