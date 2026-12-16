# Planner fixtures

Used by `crates/thrust/tests/planner_e2e.rs` (spec 2026-12-15 planner, section 9).

- `broken/`: plans with the mechanical errors planning agents make: non-kebab keys and
  references spelled differently from their key, unknown and self dependencies, duplicate keys,
  Windows `\` scopes, `./` prefixes and `//`, blank or padded fields, unordered scope conflicts,
  and drafts that mix several of them. Three must stay invalid after repair (a real cycle, a
  blank title, a missing title) so the repair rate is measured against plans repair is meant to
  fix.
- `corpus.json`: one entry per file in `broken/`: its error kinds, the problem codes `plan check`
  reports before repair (`INVALID` when the plan schema refuses the file), whether repair is
  meant to fix it, and a `gap` note for a known miss. The test fails when the list and the
  directory disagree.
- `route/`: `chain-2.json` (two 30-minute tasks in a chain, routes to one session) and
  `independent-6x40.json` (six independent 40-minute tasks, routes to a board).

## Provenance

Every plan here is synthetic, written for these tests from the error kinds above; none is copied
from a real project. The lab runs under zephyr-dev `docs/metrics` were looked at read-only: their
plans are in that tool's own format (`id`, `dependsOn`), not thrust plan files, so none was
adapted.
