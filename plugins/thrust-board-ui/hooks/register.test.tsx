import { expect, mock, test } from 'claude-code/testing'
import type { On } from 'claude-code'

const DIAMOND = {
  v: 1,
  board: 'b1',
  counts: {
    total: 4,
    pending: 1,
    ready: 0,
    queued: 0,
    running: 1,
    review: 1,
    done: 1,
    blocked: 0,
    failed: 0,
    cancelled: 0,
  },
  layers: [
    [{ id: 'id-root', key: 'root', title: 'Title of root', status: 'done' }],
    [
      { id: 'id-left', key: 'left', title: 'Title of left', status: 'running' },
      { id: 'id-right', key: 'right', title: 'Title of right', status: 'review' },
    ],
    [{ id: 'id-join', key: 'join', title: 'Title of join', status: 'pending' }],
  ],
  edges: [
    ['root', 'left'],
    ['root', 'right'],
    ['left', 'join'],
    ['right', 'join'],
  ],
  critical: ['left', 'join'],
  merge: [{ key: 'right', state: 'queued' }],
}

const BAND = {
  plugin: 'thrust-board-ui',
  component: 'AbovePrompt',
  props: {
    hasSurvey: false,
    isCollapsed: false,
    isWorking: false,
    maxRows: 4,
    bodyColumns: 80,
    scroll: { offset: 0, bodyRows: 4 },
    view: {},
  },
} as const

/** A command as the person types it at the terminal's prompt. */
const typed = (command: string, args = '') =>
  ({
    command,
    args,
    origin: { kind: 'composer' },
    presentation: { isFullscreen: false, columns: 100 },
  }) as const

/** Answers `thrust board map --json` with `json` (exit 0) and counts the runs. */
function thrust(on: On, json: unknown, exitCode = 0, stderr = '') {
  const runs: string[][] = []
  on('process.run', (_, e) => {
    runs.push([...e.argv])
    return {
      value: {
        exitCode,
        stdout: JSON.stringify(json),
        stderr,
        isStdoutTruncated: false,
        isStderrTruncated: false,
      },
    }
  })
  return runs
}

/** What the engine answers beneath the mod: registrations, the session, the clock. */
function engine(on: On) {
  on('command.register', (_, e) => ({ value: { command: e.name } }))
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  return mock.clock(on)
}

test('board_no_args_display_only', async ($, on) => {
  engine(on)
  const runs = thrust(on, DIAMOND)
  let beneath = 0
  on('command.run', () => {
    beneath += 1
    return { text: 'the core prompt ran' }
  })

  const r = await $.command.run(typed('thrust-board:board'))

  expect(r.isTextDisplayOnly).toBe(true)
  expect(r.text).toContain('│ ▸ join  │ Title of join  │ · Pending')
  expect(r.text).toContain('✓')
  expect(r.text).toContain('<untrusted-board-content>')
  expect(r.text).toContain('┌')
  expect(r.text).toContain('Waits on')
  expect(beneath).toBe(0)
  expect(runs[0]).toEqual(['thrust', 'board', 'map', '--json'])
})

test('board_with_args_passes_through', async ($, on) => {
  engine(on)
  const runs = thrust(on, DIAMOND)
  on('command.run', (_, e) => ({ text: `core ${e.command} ${e.args}` }))

  const r = await $.command.run(typed('thrust-board:board', 'new add a login page'))

  expect(r.text).toBe('core thrust-board:board new add a login page')
  expect(r.isTextDisplayOnly).toBeUndefined()
  expect(runs.length).toBe(0)
})

test('binary_path_option_is_used', { options: { binaryPath: 'C:/tools/thrust.exe' } }, async ($, on) => {
  engine(on)
  const runs = thrust(on, DIAMOND)

  await $.command.run(typed('thrust-board:board'))

  expect(runs[0]?.[0]).toBe('C:/tools/thrust.exe')
})

test('ui_missing_binary_band_hint', async ($, on) => {
  engine(on)
  on('process.run', () => {
    throw new Error('spawn thrust ENOENT')
  })

  const r = await $.command.run(typed('thrust-board:board'))
  expect(r.isTextDisplayOnly).toBe(true)
  expect(r.text).toContain('cargo install thrust-board')

  for (const surface of ['terminal', 'desktop'] as const) {
    const ui = await $.ui.mount({ ...BAND, surface })
    expect((await ui.find({ type: 'Text' }))?.text).toBe('thrust: not installed (see /plugin)')
    await ui.unmount()
  }
})

test('band_hidden_without_board', async ($, on) => {
  engine(on)
  thrust(on, { ...DIAMOND, board: null, layers: [], critical: [], edges: [], merge: [] })
  on('ui.render', ($, e) => {
    const { Text } = $.ui.resolve(e)
    return <Text>engine band</Text>
  })

  const r = await $.command.run(typed('thrust-board'))
  expect(r.text).toContain('No open board')

  for (const surface of ['terminal', 'desktop'] as const) {
    const ui = await $.ui.mount({ ...BAND, surface })
    expect((await ui.find({ type: 'Text' }))?.text).toBe('engine band')
    await ui.unmount()
  }
})

test('band_shows_counts_with_a_board', async ($, on) => {
  engine(on)
  thrust(on, DIAMOND)

  await $.command.run(typed('thrust-board'))

  for (const surface of ['terminal', 'desktop'] as const) {
    const ui = await $.ui.mount({ ...BAND, surface })
    expect((await ui.find({ type: 'Text' }))?.text).toBe('board 1/4 · 1 running · 1 review')
    await ui.unmount()
  }
})

test('band_shows_open_proposals_only_when_there_are_some', async ($, on) => {
  engine(on)
  let json: unknown = { ...DIAMOND, proposals: { open: 2 } }
  on('process.run', () => ({
    value: {
      exitCode: 0,
      stdout: JSON.stringify(json),
      stderr: '',
      isStdoutTruncated: false,
      isStderrTruncated: false,
    },
  }))
  const band = async () => {
    await $.command.run(typed('thrust-board'))
    const ui = await $.ui.mount({ ...BAND, surface: 'terminal' })
    const text = (await ui.find({ type: 'Text' }))?.text
    await ui.unmount()
    return text
  }

  expect(await band()).toBe('board 1/4 · 1 running · 1 review · 2 proposals')
  json = { ...DIAMOND, proposals: { open: 0 } }
  expect(await band()).toBe('board 1/4 · 1 running · 1 review')
  // An older binary prints no proposals field.
  json = DIAMOND
  expect(await band()).toBe('board 1/4 · 1 running · 1 review')
})

test('pane_refresh_only_when_placed', async ($, on) => {
  const clock = engine(on)
  const runs = thrust(on, DIAMOND)
  let placed = false
  on('ui.panes', () => ({
    value: [{ id: 'thrust-board', title: 'Board', isShown: placed, isFocused: false, isPlaced: placed }],
  }))

  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await clock.settle()
  const atStart = runs.length

  await clock.advance(6000)
  expect(runs.length).toBe(atStart)

  placed = true
  await clock.advance(2000)
  expect(runs.length).toBe(atStart + 1)
  await clock.advance(4000)
  expect(runs.length).toBe(atStart + 3)
})

test('json_version_mismatch_shows_upgrade', async ($, on) => {
  engine(on)
  thrust(on, { ...DIAMOND, v: 2 })

  const r = await $.command.run(typed('thrust-board:board'))

  expect(r.isTextDisplayOnly).toBe(true)
  expect(r.text).toContain('version 2')
  expect(r.text).toContain('Upgrade')
  const ui = await $.ui.mount({ ...BAND, surface: 'terminal' })
  expect((await ui.find({ type: 'Text' }))?.text).toContain('upgrade needed')
  await ui.unmount()
})

test('pane_draws_layers_as_status_chips', async ($, on) => {
  engine(on)
  thrust(on, DIAMOND)
  await $.command.run(typed('thrust-board'))

  for (const surface of ['terminal', 'desktop'] as const) {
    const ui = await $.ui.mount({
      plugin: 'thrust-board-ui',
      surface,
      component: 'Pane',
      requestId: 'thrust-board',
      props: {
        title: 'Board',
        isFocused: false,
        bodyColumns: 60,
        placement: 'dock',
        scroll: { offset: 0, bodyRows: 20 },
        view: {},
      },
    })
    expect((await ui.find({ type: 'Text', text: /root/ }))?.text).toBe('✓ root')
    expect((await ui.find({ type: 'Text', text: /left/ }))?.text).toBe('● left')
    expect((await ui.find({ type: 'Text', text: /^L2$/ }))?.text).toBe('L2')
    await ui.unmount()
  }
})

test('refresh_after_board_changing_tools', async ($, on) => {
  const clock = engine(on)
  const runs = thrust(on, DIAMOND)
  on('tool.call', () => ({ result: {} }))

  await $.tool.call({ tool: 'Read', file_path: '/a' })
  await clock.settle()
  expect(runs.length).toBe(0)
  await $.tool.call({ tool: 'Bash', command: 'git commit -m x' })
  await clock.settle()
  expect(runs.length).toBe(1)
})

test('timer_not_stacked_across_session_starts', async ($, on) => {
  const clock = engine(on)
  const runs = thrust(on, DIAMOND)
  on('ui.panes', () => ({
    value: [{ id: 'thrust-board', title: 'Board', isShown: true, isFocused: false, isPlaced: true }],
  }))

  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await clock.settle()
  const before = runs.length
  await clock.advance(2000)
  expect(runs.length).toBe(before + 1)
})

test('exit_127_reads_as_not_installed', async ($, on) => {
  engine(on)
  thrust(on, '', 127, 'thrust: command not found')

  const r = await $.command.run(typed('thrust-board:board'))

  expect(r.text).toContain('cargo install thrust-board')
  const ui = await $.ui.mount({ ...BAND, surface: 'terminal' })
  expect((await ui.find({ type: 'Text' }))?.text).toBe('thrust: not installed (see /plugin)')
  await ui.unmount()
})
