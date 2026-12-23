# Evidence loop: projects 2 to 5

**Spec:** `docs/superpowers/specs/2026-12-22-evidence-loop-design.md`. Projects 0 and 1 have their
own plans (`2026-12-22-settings-cleanup.md`, `2026-12-22-ledgers.md`).

| Project | Pure rules (`thrust-core`) | Service and CLI |
|---|---|---|
| 2 Log and lessons | `evlog` | `service/log.rs`, `thrust log` |
| 3 Causes and loop | `looptick`, `protected`, `limits` | `service/{causes,looprun,loopbuild,grant}.rs`, `cli/loopcmd.rs` |
| 4 Studies | `study` | `service/studies.rs`, `.thrust/studies.json`, `tools/planner-rl/study.py` |
| 5 Process improvement | `tuning` (`check_promotion_try`) | `service/calibrate/tuning.rs` |

## Decisions made while building

- Schema v21 to v23, append-only. If `main` takes one first, renumber before merging.
- The loop writes a row before it acts and the result after. A row without a result is an
  interrupted action; an interrupted launch is looked up by job name before anything is retried.
- The grant lives in `~/.thrust/autonomy.json`, outside every repository, and needs a typed
  confirmation at a terminal. Agents are told apart by environment markers and the terminal, not
  by process ancestry; anything running as your account could still write the file.
- Until you judged 10 of its proposals and accepted 7, the loop only proposes, studies included.
- A failed attempt stays on its branch and under `refs/thrust/checkpoints/<key>/<attempt>`. There
  is no separate ref for it.
- The loop plans its own boards. It does not accept proposals workers make on them.
- On Windows the supervisor keeps the executable it was started from locked while the loop runs.
- Undoing a promotion returns to the value before it, not to the default.
- A second `thrust loop` on a repository exits and names the first one's pid.
