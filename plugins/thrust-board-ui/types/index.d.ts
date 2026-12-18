// The mod's contract: the shape of `thrust board map --json` (v 1, made by
// thrust-core::map::render_json) and what the mod keeps in $.state.

export type TaskStatus =
  'pending' | 'ready' | 'queued' | 'running' | 'review' | 'done' | 'blocked' | 'failed' | 'cancelled'

/** One task in a layer. `key` and `title` are untrusted board content. */
export type MapTaskRef = {
  id: string
  key: string
  title: string
  status: TaskStatus
}

export type MapCounts = {
  total: number
  pending: number
  ready: number
  queued: number
  running: number
  review: number
  done: number
  blocked: number
  failed: number
  cancelled: number
}

/** A merge-queue entry (worktree mode): the task's key and its queue state. */
export type MapMerge = { key: string; state: string }

export type MapJson = {
  ui?: Snapshot
  v: 1
  /** The open board's id; null (or absent) when the repository has no open board. */
  board: string | null
  counts: MapCounts
  /** Task refs per layer; layer = longest dependency depth. */
  layers: MapTaskRef[][]
  /** `[dependencyKey, dependentKey]` pairs. */
  edges: [string, string][]
  /** Keys on the critical path (longest chain of not-done tasks), in order. */
  critical: string[]
  merge: MapMerge[]
  /** Worker proposals awaiting the planner; absent from an older binary. */
  proposals?: { open: number }
}

declare module 'claude-code' {
  interface PluginState {
    'thrust-board-ui': {
      redraw: number
      /** The last map read, or null before the first read and after a failed one. */
      map: MapJson | null
      /** Why the last read failed (missing binary, failed run, wrong JSON version), else null. */
      error: string | null
      /** When the last read finished, in ms ($.clock.now); 0 before the first. */
      at: number
    }
  }
}

export type Snapshot = {
  /** The database the read opened; absent from an older binary. */
  db?: string
  version: 1
  /** Every open board of the repository, for the switcher. Titles are untrusted. */
  boards: BoardSummary[]
  state: string
  role: 'worker' | 'planner' | null
  title: string
  managed: boolean
  mode: string
  approval: string
  windows: boolean
  paused: string | null
  questions: { id: string; body: string; from: string }[]
  proposals: {
    id: string
    title: string | null
    taskId: string | null
    reason: string
    acceptance: string | null
    writeScope: string[] | null
    dependsOnKeys: string[]
    possibleDuplicateOf: string | null
  }[]
  rows: Row[]
  /** The merge target branch of a worktree board, null for a shared one; absent from older binaries. */
  target?: string | null
  /** Fix generations the merge queue tries before it stops; absent from older binaries. */
  fix_limit?: number
  /** The live worker cap a planner set (`ui set --workers`), null for each run's own; absent from older binaries. */
  workers?: string | null
  /** Task ids whose problem the person marked resolved at their current revision; absent from older binaries. */
  resolved?: string[]
}
/** One tool step of a headless run, as the runner recorded it. Every string is untrusted. */
export type RunStep = { at: string; tool: string; summary: string; result: string | null }
/** The task's latest headless run session: time, spend and what it did last. */
export type RunInfo = {
  session: string
  started: string
  ended: string | null
  tokens_in: number
  tokens_out: number
  cost: number | null
  text: string | null
  step: RunStep | null
}
/** `thrust ui activity`: a run's recent steps, oldest first. */
export type ActivityJson = { v: 1; task: string; run: RunInfo | null; steps: RunStep[] }
/** `thrust ui changes`: the task's files against its base. */
export type ChangesJson = {
  v: 1
  task: string
  base: string
  files: { path: string; added: number | null; removed: number | null }[]
  note: string | null
}
export type Row = {
  createdBy?: 'claude' | 'codex'
  executor?: 'claude' | 'codex'
  runningWith?: 'claude' | 'codex' | null
  usagePaused?: boolean
  id: string
  rev: string
  owner: string | null
  agent: string | null
  label: string | null
  headless: boolean
  start: string | null
  updated: string
  note: string
  reason: string
  evidence: string | null
  until: string | null
  merge: string | null
  gate: string
  fix: string | null
  branch: string | null
  scope: string[]
  acceptance?: string
  estimate?: { low: number; mode: number; high: number; tokens: number; source: string }
  /** The latest headless run of this task; absent from older binaries. */
  run?: RunInfo | null
  /** The fix generation reached in this task's chain, 0 when none; absent from older binaries. */
  attempt?: number
}

export type BoardSummary = {
  id: string
  title: string
  state: string
  counts: { total: number; done: number; running: number; attention: number }
}
