import { expect, mock, test } from 'claude-code/testing'
import type { AgentInfo, On } from 'claude-code'

import { route } from './model'
import type { Target } from './model'

const row = (id: string, extra: Record<string, unknown> = {}) => ({
  id,
  rev: 'rev-' + id,
  owner: null,
  agent: null,
  label: null,
  headless: false,
  start: '2026-12-15T10:00:00.000Z',
  updated: '2026-12-15T10:05:00.000Z',
  note: '',
  reason: '',
  evidence: null,
  until: null,
  merge: null,
  gate: '',
  fix: null,
  branch: null,
  scope: ['src/' + id + '.ts'],
  ...extra,
})

/** A `thrust ui snapshot` with a native worker (w2), a headless worker (h1), a merge waiting for
 * approval and one open question: two decisions in the inbox. */
const SNAP = {
  v: 1,
  board: 'b1',
  counts: {
    total: 4,
    pending: 0,
    ready: 0,
    queued: 0,
    running: 2,
    review: 1,
    done: 1,
    blocked: 0,
    failed: 0,
    cancelled: 0,
  },
  layers: [
    [{ id: 'root', key: 'root', title: 'Set up auth', status: 'done' }],
    [
      { id: 'left', key: 'left', title: 'Fix expiry handling', status: 'running' },
      { id: 'right', key: 'right', title: 'Update login flow', status: 'review' },
      { id: 'side', key: 'side', title: 'Check cookies', status: 'running' },
    ],
  ],
  edges: [
    ['root', 'left'],
    ['root', 'right'],
    ['root', 'side'],
  ],
  critical: ['root', 'left'],
  merge: [{ key: 'right', state: 'awaiting_approval' }],
  proposals: { open: 0 },
  ui: {
    version: 1,
    db: 'C:/db/board.sqlite',
    title: 'Auth refresh',
    mode: 'worktree',
    approval: 'manual',
    managed: false,
    role: 'planner',
    state: 'running',
    windows: false,
    paused: null,
    boards: [
      {
        id: 'b1',
        title: 'Auth refresh',
        state: 'running',
        counts: { total: 4, done: 1, running: 2, attention: 0 },
      },
      { id: 'b2', title: 'Docs', state: 'paused', counts: { total: 3, done: 0, running: 0, attention: 1 } },
    ],
    questions: [{ id: 'q1', body: 'Keep old tokens valid?', from: 'sess-h' }],
    proposals: [],
    rows: [
      row('root'),
      row('left', { owner: 'sid-main', agent: 'ag1', label: 'w2' }),
      row('right', { owner: 'sess-r', merge: 'awaiting_approval', branch: 'thrust/right' }),
      row('side', { owner: 'sess-h', label: 'h1', headless: true }),
    ],
  },
}

const AGENT = {
  id: 'ag1',
  description: 'Fix expiry handling',
  type: 'general-purpose',
  status: 'running',
  name: 'w2',
  kind: 'local_agent',
  taskStatus: 'running',
  label: 'Running tests',
  startTime: 0,
  cwd: '/',
  tokenCount: 1200,
  tokenSamples: [],
  cost: { usd: 0.31 },
} as unknown as AgentInfo

const PANE = {
  plugin: 'thrust-board-ui',
  surface: 'terminal',
  component: 'Pane',
  requestId: 'thrust-board',
  props: {
    title: 'Thrust',
    isFocused: true,
    bodyColumns: 110,
    placement: 'full',
    scroll: { offset: 0, bodyRows: 30 },
    view: {},
  },
} as const

const BAND = {
  plugin: 'thrust-board-ui',
  surface: 'terminal',
  component: 'AbovePrompt',
  props: {
    hasSurvey: false,
    isCollapsed: false,
    isWorking: false,
    maxRows: 4,
    bodyColumns: 100,
    scroll: { offset: 0, bodyRows: 4 },
    view: {},
  },
} as const

const typed = (command: string, args = '') =>
  ({
    command,
    args,
    origin: { kind: 'composer' },
    presentation: { isFullscreen: false, columns: 100 },
  }) as const

type Reply = { exitCode?: number; stdout?: unknown; stderr?: string }

/** The host beneath the mod. `reply` answers each thrust run by its argv; every run is recorded. */
function host(on: On, reply: (argv: string[]) => Reply | undefined = () => undefined) {
  const runs: string[][] = []
  const sends: { who: string; text: string }[] = []
  const fills: string[] = []
  const draft = { text: '' }
  on('command.register', (_, e) => ({ value: { command: e.name } }))
  on('session.id', () => ({ value: 'sid-main' }))
  on('agent.list', () => ({ value: [AGENT] }))
  const placements: string[] = []
  on('ui.open', (_, e) => {
    placements.push(e.placement ?? 'pane')
    return { value: { isPlaced: true } }
  })
  on('ui.close', () => ({ value: undefined }) as never)
  const views: unknown[] = []
  on('ui.view', (_, e) => {
    views.push({ ...e })
    return { value: {} }
  })
  on('prompt.read', () => ({ value: { text: draft.text, cursor: 0 } }))
  on('prompt.fill', (_, e) => {
    fills.push(e.text)
    return { isFilled: true }
  })
  on('session.send', (_, e) => {
    sends.push({ who: e.agentId ?? e.to, text: e.text })
    return { isDelivered: true }
  })
  on('session.messages', () => ({
    value: [{ role: 'assistant', text: 'Running the expiry tests', toolUses: [{ tool: 'Bash' }] }] as never,
  }))
  on('process.run', (_, e) => {
    const argv = [...e.argv]
    runs.push(argv)
    const r = reply(argv) ?? {}
    const snapshot = argv[1] === 'ui' && argv[2] === 'snapshot'
    const stdout = r.stdout ?? (snapshot ? SNAP : { ok: true })
    return {
      value: {
        exitCode: r.exitCode ?? 0,
        stdout: typeof stdout === 'string' ? stdout : JSON.stringify(stdout),
        stderr: r.stderr ?? '',
        isStdoutTruncated: false,
        isStderrTruncated: false,
      },
    }
  })
  // What `stat` sees of the board database: a size@mtime, or 'refused'. Absent files are ENOENT.
  const files: Record<string, string> = { 'C:/db/board.sqlite': '4096@1' }
  const paths = new Set<string>()
  on('fs.stat', (_, e) => {
    // The host hands hooks native separators.
    const path = e.path.replace(/\\/g, '/')
    paths.add(path)
    const f = files[path]
    if (f === 'refused') return { deny: 'fs.stat failed: EACCES' }
    if (f === undefined) return { deny: 'fs.stat failed: ENOENT' }
    const [size, mtimeMs] = f.split('@').map(Number)
    return { value: { kind: 'file', size, mtimeMs, isLink: false } as never }
  })
  const clock = mock.clock(on)
  return {
    files,
    placements,
    paths,
    runs,
    sends,
    fills,
    draft,
    views,
    clock,
  }
}

const texts = async (ui: { findAll: (q: { type: string }) => Promise<{ text: string }[]> }) =>
  (await ui.findAll({ type: 'Text' })).map(t => t.text).join('\n')

test('band_shows_progress_inbox_and_board_switcher', async ($, on) => {
  const h = host(on)
  await $.command.run(typed('thrust-board'))

  expect(h.runs[0]).toEqual(['thrust', 'ui', 'snapshot', '--json', '--session', 'sid-main'])
  const ui = await $.ui.mount(BAND)
  const shown = await texts(ui)
  expect(shown).toContain('↗ THRUST')
  expect(shown).toContain('1/4 done · 2 running · ~$0.31')
  expect(shown).toContain('Inbox (2)')
  expect(shown).toContain('⇄ 2 boards')
  await ui.unmount()
})

test('older_binary_falls_back_to_the_map_once', async ($, on) => {
  const h = host(on, argv =>
    argv[1] === 'ui'
      ? { exitCode: 2, stdout: '', stderr: 'unknown command: ui snapshot\nusage: thrust ...' }
      : { stdout: { ...SNAP, ui: undefined } },
  )
  await $.command.run(typed('thrust-board'))
  await $.command.run(typed('thrust-board'))

  expect(h.runs.map(r => r.slice(1, 3).join(' '))).toEqual(['ui snapshot', 'board map', 'board map'])
  const ui = await $.ui.mount(BAND)
  expect((await ui.find({ type: 'Text' }))?.text).toBe('board 1/4 · 2 running · 1 review')
  await ui.unmount()
})

test('sessions_rows_show_task_state_time_spend_and_output', async ($, on) => {
  host(on)
  await $.command.run(typed('thrust-board', 'pane'))
  const ui = await $.ui.mount(PANE)
  const shown = await texts(ui)

  expect(shown).toContain('Fix expiry handling')
  expect(shown).toContain('~$0.31')
  expect(shown).toContain('Running tests')
  // Finished work is collapsed into a count.
  expect((await ui.find({ key: 'history' }))?.text).toContain('1 completed')
  expect(shown).not.toContain('Set up auth')
  await ui.unmount()
})

test('approve_needs_a_confirm_and_sends_the_seen_revision', async ($, on) => {
  const h = host(on)
  await $.command.run(typed('thrust-board', 'inbox'))
  const ui = await $.ui.mount(PANE)

  await ui.press({ key: 'issue-right' })
  await ui.press({ key: 'do-approve' })
  expect(h.runs.some(r => r[2] === 'approve')).toBe(false)
  expect(await texts(ui)).toContain('Review this decision, then confirm.')

  await ui.press({ key: 'do-approve' })
  const approve = h.runs.find(r => r[2] === 'approve')
  expect(approve).toEqual([
    'thrust',
    'ui',
    'approve',
    '--key',
    'right',
    '--rev',
    'rev-right',
    '--board',
    'b1',
    '--session',
    'sid-main',
    '--json',
  ])
  expect(await texts(ui)).toContain('Queued for revalidation')
  await ui.unmount()
})

test('a_refused_action_shows_why_and_changes_nothing_else', async ($, on) => {
  host(on, argv =>
    argv[2] === 'approve' ? { exitCode: 1, stderr: 'Board changed. Refresh and review again.' } : undefined,
  )
  await $.command.run(typed('thrust-board', 'inbox'))
  const ui = await $.ui.mount(PANE)
  await ui.press({ key: 'issue-right' })
  await ui.press({ key: 'do-approve' })
  await ui.press({ key: 'do-approve' })

  expect(await texts(ui)).toContain('Board changed')
  // Still on the decision, so the person can review the newer state.
  expect(await ui.find({ key: 'do-approve' })).toBeDefined()
  await ui.unmount()
})

test('message_to_all_reports_each_recipient', async ($, on) => {
  const h = host(on, argv =>
    argv[1] === 'msg' ? { exitCode: 1, stderr: 'session sess-h is not on this board' } : undefined,
  )
  await $.command.run(typed('thrust-board', 'message'))
  const ui = await $.ui.mount(PANE)
  await ui.input({ key: 'message', text: '@all use the shared error type' })

  // The native agent got one queued message; the headless worker's inbox send failed.
  expect(h.sends).toEqual([{ who: 'ag1', text: 'use the shared error type' }])
  const msg = h.runs.find(r => r[1] === 'msg')
  expect(msg?.slice(0, 5)).toEqual(['thrust', 'msg', 'send', '--to', 'sess-h'])
  const shown = await texts(ui)
  expect(shown).toContain('w2 · queued')
  expect(shown).toContain('h1 · Error: session sess-h is not on this board')
  // Only the failed recipient stays selected, so a retry never repeats the delivered send.
  expect(shown).toContain('[h1 ×]')
  expect(shown).not.toContain('[w2 ×]')
  await ui.unmount()
})

test('unaddressed_message_becomes_a_main_draft_and_never_overwrites_one', async ($, on) => {
  const h = host(on)
  await $.command.run(typed('thrust-board', 'message'))
  let ui = await $.ui.mount(PANE)
  h.draft.text = 'half-written prompt'
  await ui.input({ key: 'message', text: 'what is blocking the merge?' })
  expect(h.fills).toEqual([])
  expect(await texts(ui)).toContain('already has a draft')
  await ui.unmount()

  h.draft.text = ''
  await $.command.run(typed('thrust-board', 'message'))
  ui = await $.ui.mount(PANE)
  await ui.input({ key: 'message', text: 'what is blocking the merge?' })
  expect(h.fills).toEqual(['what is blocking the merge?'])
  expect(h.sends).toEqual([])
  await ui.unmount()
})

test('agent_view_loads_activity_on_open_and_returns_to_main', async ($, on) => {
  const h = host(on)
  await $.command.run(typed('thrust-board', 'pane'))
  const ui = await $.ui.mount(PANE)
  await ui.press({ key: 'task-left' })
  const shown = await texts(ui)
  expect(shown).toContain('Running the expiry tests')
  expect(shown).toContain('Bash')
  // Messages from this page go to the agent shown.
  expect(shown).toContain('[w2 ×]')

  await ui.press({ key: 'open' })
  await ui.press({ key: 'home' })
  expect(h.views).toEqual([{ agentId: 'ag1' }, {}])
  expect(h.sends).toEqual([])
  await ui.unmount()
})

test('boards_page_switches_and_pauses_boards', async ($, on) => {
  const h = host(on)
  await $.command.run(typed('thrust-board', 'boards'))
  const ui = await $.ui.mount(PANE)
  const shown = await texts(ui)
  expect(shown).toContain('1/4 done · 2 running')
  expect(shown).toContain('0/3 done · 1 need attention · paused')

  await ui.press({ key: 'state-b1' })
  expect(h.runs).toContainEqual(['thrust', 'board', 'pause', '--board', 'b1', '--session', 'sid-main'])

  await ui.press({ key: 'board-b2' })
  expect(h.runs.at(-1)).toEqual([
    'thrust',
    'ui',
    'snapshot',
    '--json',
    '--session',
    'sid-main',
    '--board',
    'b2',
  ])
  await ui.unmount()
})

test('new_task_checks_related_work_before_adding', async ($, on) => {
  const h = host(on, argv =>
    argv[2] === 'related' ? { stdout: [{ taskId: 'left', score: 0.8 }] } : undefined,
  )
  await $.command.run(typed('thrust-board', 'new'))
  const ui = await $.ui.mount(PANE)
  await ui.input({ key: 'title', text: 'Validate missing cookies', kind: 'change' })
  await ui.input({ key: 'acceptance', text: 'No cookie returns 401', kind: 'change' })
  await ui.input({ key: 'scope', text: 'src/cookies.ts', kind: 'change' })
  await ui.press({ key: 'create' })
  expect(h.runs.some(r => r[2] === 'add')).toBe(false)
  expect(await texts(ui)).toContain('Related · Fix expiry handling')

  await ui.input({ key: 'why', text: 'Different file and failure', kind: 'change' })
  await ui.press({ key: 'create' })
  const add = h.runs.find(r => r[2] === 'add')
  expect(add).toContain('--related')
  expect(add).toContain('Different file and failure')
  await ui.unmount()
})

test('unknown_arguments_print_the_map_instead_of_opening_a_page', async ($, on) => {
  host(on)
  const r = await $.command.run(typed('thrust-board', 'toString'))
  expect(r.isTextDisplayOnly).toBe(true)
  expect(r.text).toContain('<untrusted-board-content>')
})

test('route_resolves_addresses_without_guessing', () => {
  const targets: Target[] = [
    { key: 'a1', agent: 'ag1', title: 'w2', worker: true },
    { key: 'a2', agent: 'ag2', title: 'planner', worker: false },
    { key: 's1', session: 'sess-h', title: 'h1', worker: true, headless: true },
  ]
  expect(route('@w2 @h1 sync up', targets, [])).toEqual({ ids: ['a1', 's1'], body: 'sync up' })
  expect(route('@workers hi', targets, []).ids).toEqual(['a1', 's1'])
  expect(route('@all hi', targets, []).ids).toEqual(['a1', 'a2', 's1'])
  expect(route('just a question', targets, [])).toEqual({ ids: ['main'], body: 'just a question' })
  // An unknown address is an error, never a broadcast.
  expect(() => route('@w9 hi', targets, [])).toThrow('Unknown or ambiguous @w9')
  expect(() => route('@main @w2 hi', targets, [])).toThrow('Send to main separately.')
  expect(() => route('@w2', targets, [])).toThrow('Enter a message.')
  // Text that merely contains an @ is not an address.
  expect(route('email a@b.c', targets, ['a1'])).toEqual({ ids: ['a1'], body: 'email a@b.c' })
})

test('an_unchanged_database_is_not_read_again_until_it_changes', async ($, on) => {
  const h = host(on)
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  on('ui.panes', () => ({
    value: [{ id: 'thrust-board', title: 'Thrust', isShown: true, isFocused: false, isPlaced: true }],
  }))
  const reads = () => h.runs.filter(r => r[2] === 'snapshot').length

  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await h.clock.settle()
  expect(reads()).toBe(1)
  // The first read learns where the database is; the next one records its signature.
  await h.clock.advance(2000)
  expect(reads()).toBe(2)
  await h.clock.advance(6000)
  expect(reads()).toBe(2)

  // A write shows in the WAL: read at the next tick.
  expect([...h.paths]).toEqual(['C:/db/board.sqlite', 'C:/db/board.sqlite-wal'])
  h.files['C:/db/board.sqlite-wal'] = '512@2'
  await h.clock.advance(2000)
  expect(reads()).toBe(3)

  // Unchanged again, but never more than 16 s without a real read.
  await h.clock.advance(14000)
  expect(reads()).toBe(3)
  await h.clock.advance(2000)
  expect(reads()).toBe(4)

  // A refused stat says nothing, so every tick reads as before.
  h.files['C:/db/board.sqlite'] = 'refused'
  await h.clock.advance(4000)
  expect(reads()).toBe(6)
})

test('switching_boards_reads_at_once_even_with_the_database_unchanged', async ($, on) => {
  const h = host(on)
  await $.command.run(typed('thrust-board'))
  await $.command.run(typed('thrust-board'))
  await $.command.run(typed('thrust-board', 'boards'))
  const before = h.runs.filter(r => r[2] === 'snapshot').length
  const ui = await $.ui.mount(PANE)
  await ui.press({ key: 'board-b2' })
  expect(h.runs.filter(r => r[2] === 'snapshot').length).toBe(before + 1)
  expect(h.runs.at(-1)).toContain('b2')
  await ui.unmount()
})

test('map_branches_from_a_shared_root_and_opens_a_step', async ($, on) => {
  host(on)
  await $.command.run(typed('thrust-board', 'map'))
  const ui = await $.ui.mount(PANE)
  const shown = await texts(ui)
  expect(shown).toContain('Dependency map')
  expect(shown).toContain('─┬─▶')
  expect(shown).toContain('└─▶')
  expect(shown).toContain('▸ ✓ root')
  expect(shown).toContain('▸ ● w2 · left')

  expect(shown).toContain('Fix expiry handling')
  expect(shown).toContain('──▶')
  expect(shown).toContain('into target')
  expect(shown).toContain('Select a step to inspect its status')
  await ui.press({ key: 'node-left' })
  expect(await texts(ui)).toContain('Fix expiry handling')
  await ui.unmount()
})

/** A board where `left` failed its merge check and `fixer` (headless w5) is repairing it. */
function recovering() {
  const snap = structuredClone(SNAP) as typeof SNAP & Record<string, unknown>
  snap.layers[1]!.push({ id: 'fixer', key: 'fixer', title: 'Fix expiry handling', status: 'running' })
  snap.edges.push(['left', 'fixer'])
  const ui = snap.ui as Record<string, unknown>
  ui.fix_limit = 2
  ui.target = 'main'
  const rows = ui.rows as Record<string, unknown>[]
  Object.assign(rows[1]!, {
    fix: 'fixer',
    attempt: 1,
    gate: 'Expected 401, received 500',
    evidence: 'test result: FAILED. 23 passed; 1 failed',
  })
  rows.push(row('fixer', { owner: 'sess-f', label: 'w5', headless: true }))
  return snap
}

test('recovery_page_shows_attempts_steps_and_stops_after_a_confirm', async ($, on) => {
  const h = host(on, argv => (argv[2] === 'snapshot' ? { stdout: recovering() } : undefined))
  await $.command.run(typed('thrust-board'))
  const ui = await $.ui.mount(PANE)
  let shown = await texts(ui)
  expect(shown).toContain('↻ Recovering')
  expect(shown).toContain('Fix attempt 1/2 assigned to w5')
  expect(shown).toContain('w5 is fixing left. Other work continues.')

  await ui.press({ key: 'task-left' })
  shown = await texts(ui)
  expect(shown).toContain('Automatic recovery')
  expect(shown).toContain('Attempt 1/2')
  expect(shown).toContain('23/24 passed')
  expect(shown).toContain('Assigned fix to w5')
  expect(shown).toContain('Correcting fix expiry handling')

  await ui.press({ key: 'stop-recovery' })
  expect(h.runs.some(r => r[2] === 'stop')).toBe(false)
  await ui.press({ key: 'stop-recovery' })
  expect(h.runs.find(r => r[2] === 'stop')?.slice(0, 7)).toEqual([
    'thrust',
    'ui',
    'stop',
    '--key',
    'left',
    '--rev',
    'rev-left',
  ])
  await ui.unmount()
})

test('headless_worker_shows_recorded_steps_changes_and_spend', async ($, on) => {
  const run = {
    session: 'run-12345678',
    started: '2026-12-15T10:00:00.000Z',
    ended: null,
    tokens_in: 12000,
    tokens_out: 3000,
    cost: 0.12,
    text: 'Checking the cookie case next',
    step: { at: '2026-12-15T10:05:00.000Z', tool: 'Bash', summary: 'npm test', result: '23/24 passed' },
  }
  const snap = structuredClone(SNAP)
  Object.assign(snap.ui.rows[3]!, { run })
  const h = host(on, argv =>
    argv[2] === 'snapshot'
      ? { stdout: snap }
      : argv[2] === 'activity'
        ? {
            stdout: {
              v: 1,
              task: 'side',
              run,
              steps: [
                {
                  at: '2026-12-15T10:03:00.000Z',
                  tool: 'Read',
                  summary: 'src/auth/refresh.ts',
                  result: null,
                },
                { at: '2026-12-15T10:04:00.000Z', tool: 'Edit', summary: 'src/side.ts', result: null },
                run.step,
              ],
            },
          }
        : argv[2] === 'changes'
          ? {
              stdout: {
                v: 1,
                task: 'side',
                base: 'abc',
                files: [{ path: 'src/side.ts', added: 12, removed: 3 }],
                note: null,
              },
            }
          : undefined,
  )
  await $.command.run(typed('thrust-board'))
  const ui = await $.ui.mount(PANE)
  let shown = await texts(ui)
  // The row: last step as output, dollars from the run.
  expect(shown).toContain('Bash npm test · 23/24 passed')
  expect(shown).toContain('~$0.12')

  await ui.press({ key: 'task-side' })
  expect(h.runs.find(r => r[2] === 'activity')?.slice(0, 5)).toEqual([
    'thrust',
    'ui',
    'activity',
    '--task',
    'side',
  ])
  shown = await texts(ui)
  expect(shown).toContain('Headless run   run-1234')
  expect(shown).toContain('src/auth/refresh.ts')
  expect(shown).toContain('↳ 23/24 passed')
  expect(shown).toContain('Checking the cookie case next')

  await ui.press({ key: 'sub-Changes' })
  shown = await texts(ui)
  expect(shown).toContain('src/side.ts')
  expect(shown).toContain('+12')
  expect(shown).toContain('−3')

  await ui.press({ key: 'sub-Usage' })
  shown = await texts(ui)
  expect(shown).toContain('12,000')
  expect(shown).toContain('3,000')
  await ui.unmount()
})

test('new_window_on_a_headless_task_opens_its_claude_session', async ($, on) => {
  const snap = structuredClone(SNAP) as typeof SNAP & Record<string, unknown>
  snap.ui.windows = true as never
  Object.assign(snap.ui.rows[3]!, {
    run: {
      session: 'run-12345678',
      started: '2026-12-15T10:00:00.000Z',
      ended: null,
      tokens_in: 0,
      tokens_out: 0,
      cost: null,
      text: null,
      step: null,
    },
  })
  const h = host(on, argv => (argv[2] === 'snapshot' ? { stdout: snap } : undefined))
  await $.command.run(typed('thrust-board'))
  const ui = await $.ui.mount(PANE)
  await ui.press({ key: 'task-side' })
  await ui.press({ key: 'window' })

  // The task's own session, not the viewer: one `ui session` run and no console process.
  expect(h.runs.find(r => r[2] === 'session')?.slice(0, 5)).toEqual([
    'thrust',
    'ui',
    'session',
    '--task',
    'side',
  ])
  expect(await texts(ui)).toContain('a read-only fork, the task keeps running')
  await ui.unmount()
})

test('options_change_merge_approval_and_recovery_attempts', async ($, on) => {
  const h = host(on, argv => (argv[2] === 'snapshot' ? { stdout: recovering() } : undefined))
  await $.command.run(typed('thrust-board', 'options'))
  const ui = await $.ui.mount(PANE)
  const shown = await texts(ui)
  expect(shown).toContain('Manual approval')
  expect(shown).toContain('2 ↻')
  await ui.press({ key: 'approval' })
  expect(h.runs.find(r => r[2] === 'set')?.slice(0, 5)).toEqual(['thrust', 'ui', 'set', '--approval', 'auto'])
  await ui.press({ key: 'fix-limit' })
  expect(
    h.runs
      .filter(r => r[2] === 'set')
      .at(-1)
      ?.slice(0, 5),
  ).toEqual(['thrust', 'ui', 'set', '--fix-limit', '3'])
  await ui.unmount()
})

test('new_task_dependencies_are_checkboxes', async ($, on) => {
  const h = host(on, argv => (argv[2] === 'related' ? { stdout: [] } : undefined))
  await $.command.run(typed('thrust-board', 'new'))
  const ui = await $.ui.mount(PANE)
  await ui.input({ key: 'title', text: 'Validate missing cookies', kind: 'change' })
  await ui.input({ key: 'acceptance', text: 'No cookie returns 401', kind: 'change' })
  await ui.input({ key: 'scope', text: 'src/cookies.ts', kind: 'change' })
  await ui.press({ key: 'dep-left' })
  expect((await ui.find({ key: 'dep-left' }))?.text).toContain('[x]')
  await ui.press({ key: 'create' })
  const add = h.runs.find(r => r[2] === 'add')
  expect(add?.[add.indexOf('--after') + 1]).toBe('left')
  expect(await texts(ui)).toContain('No duplicate tasks found')
  await ui.unmount()
})

test('decision_shows_branch_target_and_checks', async ($, on) => {
  host(on, argv => {
    if (argv[2] !== 'snapshot') return undefined
    const snap = recovering()
    Object.assign((snap.ui.rows as Record<string, unknown>[])[2]!, { evidence: '24 passed; 0 failed' })
    return { stdout: snap }
  })
  await $.command.run(typed('thrust-board', 'inbox'))
  const ui = await $.ui.mount(PANE)
  await ui.press({ key: 'issue-right' })
  const shown = await texts(ui)
  expect(shown).toContain('Update login flow')
  expect(shown).toContain('thrust/right → main')
  expect(shown).toContain('✓ 24/24 passed')
  await ui.press({ key: 'discuss' })
  expect(await ui.find({ key: 'discussion-main' })).toBeDefined()
  await ui.unmount()
})

test('task_keeps_long_text_and_selection_when_changing_placement', async ($, on) => {
  const title = 'Handle token refresh '.repeat(12) + 'without signing out'
  const goal = 'Keep active sessions working '.repeat(9) + 'after rotation'
  const scope = Array.from({ length: 8 }, (_, i) => 'src/' + 'long/'.repeat(16) + i + '.ts')
  const snap = JSON.parse(JSON.stringify(SNAP))
  snap.ui.title = goal
  snap.layers[1][0].title = title
  snap.ui.rows[1].scope = scope
  snap.ui.rows[1].acceptance = 'Sessions survive rotation'
  const h = host(on, () => ({ stdout: snap }))
  await $.command.run(typed('thrust-board', 'sessions'))
  const ui = await $.ui.mount(PANE)
  await ui.press({ key: 'task-left' })
  await ui.press({ key: 'task-details' })
  await ui.press({ key: 'placement' })
  await ui.redraw({ ...PANE.props, placement: 'dock', bodyColumns: 32 })
  const shown = await texts(ui)
  expect(shown).toContain(goal)
  expect(shown).toContain(title)
  expect(shown.replaceAll('\n', '')).toContain(scope[7]!)
  expect(shown).toContain('Sessions survive rotation')
  await ui.press({ key: 'placement' })
  expect(h.placements).toEqual(['full', 'pane', 'full'])
  await ui.redraw(PANE.props)
  expect(await texts(ui)).toContain(scope[7]!)
  await ui.unmount()
})

test('options_control_forecast_rate_and_map_titles', async ($, on) => {
  const snap = JSON.parse(JSON.stringify(SNAP))
  snap.ui.rows[1].estimate = { low: 1, mode: 5, high: 10, tokens: 50000, source: 'plan' }
  host(on, () => ({ stdout: snap }))
  await $.command.run(typed('thrust-board', 'options'))
  const ui = await $.ui.mount(PANE)
  await ui.press({ key: 'map-detail' })
  await ui.input({ key: 'hourly', text: '12', kind: 'submit' })
  await ui.press({ key: 'tab-Map' })
  expect(await texts(ui)).not.toContain('Fix expiry handling')
  await ui.press({ key: 'tab-Sessions' })
  await ui.press({ key: 'task-left' })
  expect(await texts(ui)).toContain('Plan ~5m · ~$1.00')
  await ui.press({ key: 'tab-Options' })
  await ui.press({ key: 'forecasts' })
  await ui.press({ key: 'tab-Sessions' })
  await ui.press({ key: 'task-left' })
  expect(await texts(ui)).not.toContain('Plan ~5m')
  await ui.unmount()
})

test('short_inline_pane_keeps_work_visible_and_only_advertises_active_keys', async ($, on) => {
  host(on)
  await $.command.run(typed('thrust-board', 'pane'))
  const ui = await $.ui.mount(PANE)
  await ui.redraw({
    ...PANE.props,
    placement: 'inline',
    isFocused: false,
    bodyColumns: 76,
    scroll: { offset: 0, bodyRows: 6 },
  })
  const shown = await texts(ui)
  expect(shown).toContain('Fix expiry handling')
  expect(shown).not.toContain('Auth refresh')
  expect(shown).not.toContain('Shared branch')
  await ui.press({ key: 'tab-Map' })
  expect(await texts(ui)).toContain('Dependency map')
  await ui.unmount()
})

test('folds_survive_switching_between_cards_and_detailed_rows', async ($, on) => {
  const snap = structuredClone(SNAP)
  Object.assign(snap.ui.rows[1]!, { estimate: { low: 1, mode: 5, high: 10, tokens: 50000, source: 'plan' } })
  host(on, () => ({ stdout: snap }))
  await $.command.run(typed('thrust-board', 'map'))
  const ui = await $.ui.mount(PANE)
  await ui.press({ key: 'fold-root' })
  expect(await texts(ui)).toContain('[+] 3 hidden')
  await ui.press({ key: 'placement' })
  await ui.redraw({...PANE.props, placement:'dock', bodyColumns:62})
  expect(await texts(ui)).not.toContain('Fix expiry handling')
  await ui.press({key:'fold-root'})
  const shown = await texts(ui)
  expect(shown).toContain('Fix expiry handling')
  expect(shown).toContain('Plan ~5m')
  expect(shown).toContain('1 path')
  expect(shown).toContain('├─ ')
  await ui.press({key:'fold-all'})
  await ui.redraw(PANE.props)
  expect(await texts(ui)).not.toContain('Fix expiry handling')
  await ui.press({key:'fold-all'})
  expect(await texts(ui)).toContain('Fix expiry handling')
  await ui.unmount()
})
