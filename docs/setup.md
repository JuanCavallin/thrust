# thrust setup

`thrust setup` looks at a repo and reports what a board needs: the stack, the verify command,
the Claude Code agents, skills and MCP servers already there, tool versions and a summary of the
architecture map. With `--write` it writes `.thrust/settings.json` and `.thrust/architecture.md`.
The `/thrust-board:setup` skill drives it: a short intake, the report, plugin installs the person
confirms one by one, then `thrust setup --write`.

```
thrust setup [--json] [--write] [--force] [--skills] [--no-intake]
             [--mode shared|worktree] [--approval auto|manual] [--workers auto|auto:N|N]
thrust skill lint <path>...
```

- `--json`: the report as one JSON line. Without `--write` setup writes no file.
- `--write`: write `.thrust/settings.json` and `.thrust/architecture.md`. A file that exists and
  differs from what setup would write (an edited file) is refused unless `--force` is given.
- `--skills` (with `--write`): also write the generated repo skills (see below).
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
`warning`) and, unless `--no-intake`, the intake questions to its output. Repo-derived text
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
| `workers` | How many headless workers may run at once? | `auto`, `1`, `2`, `4` (any `auto:N` or `N`) | `auto` |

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

Every field is optional when read; a missing field takes its default. Unknown fields are ignored.

| Field | Default | Meaning |
| --- | --- | --- |
| `version` | `1` | The format version. |
| `verify` | detected, else `null` | The board verify command as an argv (no shell). `null`: none; `board create` needs one given. |
| `workers` | `"auto"` | `thrust run --workers`: `auto` (memory-aware admission), `auto:N` (at most N) or `N` (fixed). |
| `mode` | `"worktree"` | Board mode: `worktree` (a worktree per task, merge queue) or `shared` (one checkout). |
| `approval` | `"auto"` | Worktree boards: `auto` lands a verified task; `manual` waits for a person. |
| `rails.turnCap` | `null` | `thrust run --turn-cap` per session; `null` for no cap. |
| `rails.timeout` | `"30m"` | `thrust run --timeout` per session (`30m`, `2h`). |
| `rails.fixLimit` | `2` | Fix tasks the merge queue may add to one chain, 0 to 3 (`ui set --fix-limit`). |
| `rails.maxDepth` | `2` | Child-board nesting depth below the root board. |
| `rails.maxChildren` | `1` | Unsettled child boards per task. |
| `rails.maxDescendants` | `16` | Boards under one root board. |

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

## Generated skills (D4)

`thrust setup --write --skills` writes into the target repo:

- `.claude/skills/self-test/SKILL.md`: how to run the repo's verify command and read failures.
- `.claude/skills/repo-architecture/SKILL.md`: the architecture summary and where things live.

Both must pass `thrust skill lint`. Repo-derived text in them (paths, module names, commands)
appears only inside `<untrusted-board-content>`, with `<` escaped as `&lt;`. Like the settings
file, an edited skill is not overwritten without `--force`.
