import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register, Timer } from 'claude-code'

import type { MapJson, MapTaskRef, TaskStatus } from '../types'

import { Panel, PANE } from './panel'
import type { Page } from './panel'
import type { Board } from './model'

const redraw = atom({ plugin: 'thrust-board-ui', key: 'redraw' } as const, 0)
// Claude statically checks engine calls. Bind each operation at the hook site.
function hostFor($: EngineInterface) {
  return {
    refresh: async () => {
      if (inFlight) await inFlight
      return refresh($)
    },
    invalidate: () => update($, redraw, n => n + 1),
    observe: () => read($, redraw),
    agent: { list: () => $.agent.list() },
    clock: { now: () => $.clock.now(), every: (ms: number, fn: () => void) => $.clock.every(ms, fn) },
    session: {
      messages: (args: { agentId: string; last: number }) => $.session.messages(args),
      send: (args: import('claude-code').SessionSendArgs) => $.session.send(args),
    },
    prompt: {
      read: () => $.prompt.read(),
      fill: (args: { text: string; mode: 'insert' }) => $.prompt.fill(args),
    },
    model: { complete: (args: import('claude-code').ModelCompleteRequest) => $.model.complete(args) },
    ui: {
      open: (args: import('claude-code').PaneOpenArgs) => $.ui.open(args),
      close: (args: { id: string }) => $.ui.close(args),
      view: (args: { agentId?: string }) => $.ui.view(args),
      resolve: (e: import('claude-code').RenderInput<'Pane' | 'AbovePrompt'>) => $.ui.resolve(e),
    },
    process: {
      run: (args: string[], opts: { timeoutMs: number }) => $.process.run(args, opts),
      open: (args: { argv: string[] }) => $.process.open(args),
      read: (args: { token: import('claude-code').Child }) => $.process.read(args),
      send: (args: { token: import('claude-code').Child; text: string }) => $.process.send(args),
      close: (args: { token: import('claude-code').Child }) => $.process.close(args),
    },
  }
}
export type Host = ReturnType<typeof hostFor>

const NOT_INSTALLED = 'thrust: not installed (see /plugin)'
const TIMED_OUT = 'thrust timed out reading the board · retrying'
const INSTALL =
  'Install thrust: install.sh (macOS, Linux) or install.ps1 (Windows) from the thrust-board releases, or `cargo install thrust-board`. Then check `thrust --version`.'
const ALIAS = 'thrust-board'
/** `/thrust-board <arg>`: which pane page each argument opens. Anything else prints the map. */
const PAGES: Record<string, Page | undefined> = {
  pane: 'Sessions',
  full: 'Sessions',
  sessions: 'Sessions',
  map: 'Map',
  inbox: 'Inbox',
  boards: 'Boards',
  new: 'New',
  message: 'Message',
  options: 'Options',
}
const AFTER_TOOLS = /^(Edit|Write|Bash|Agent)$/

const mapAtom = atom({ plugin: 'thrust-board-ui', key: 'map' } as const, null)
const errorAtom = atom({ plugin: 'thrust-board-ui', key: 'error' } as const, null)
const atAtom = atom({ plugin: 'thrust-board-ui', key: 'at' } as const, 0)

const GLYPH: Record<TaskStatus, string> = {
  done: '✓',
  running: '●',
  review: '◐',
  ready: '○',
  queued: '○',
  pending: '·',
  failed: '✗',
  blocked: '⊘',
  cancelled: '⊘',
}

const COLOR: Record<TaskStatus, string> = {
  done: 'success',
  running: 'warning',
  review: 'merged',
  ready: 'suggestion',
  queued: 'suggestion',
  pending: 'inactive',
  failed: 'error',
  blocked: 'subtle',
  cancelled: 'subtle',
}

type Read = { map: MapJson | null; error: string | null }

/** Board text is untrusted: it is shown only inside the marker, with `<` escaped. */
const untrusted = (s: string) =>
  `<untrusted-board-content>${s.replace(/</g, '&lt;')}</untrusted-board-content>`

const cut = (s: string, n: number) => (s.length > n ? s.slice(0, n - 1) + '…' : s)

/** Turns one `$.process.run` result into a map or the reason there is none. */
function parse(r: { exitCode: number; stdout: string; stderr: string }): Read {
  // 127 (sh) and 9009 (cmd) are "command not found" when a host runs argv through a shell.
  if (r.exitCode === 127 || r.exitCode === 9009) return { map: null, error: NOT_INSTALLED }
  if (r.exitCode !== 0) {
    const why = r.stderr.trim().split('\n')[0] || `exit ${r.exitCode}`
    return { map: null, error: `thrust board map failed: ${why}` }
  }
  let json: unknown
  try {
    json = JSON.parse(r.stdout)
  } catch {
    return { map: null, error: 'thrust board map printed no JSON. Upgrade thrust.' }
  }
  const v = (json as { v?: unknown } | null)?.v
  if (v !== 1) {
    return {
      map: null,
      error: `thrust board map --json is version ${String(v)}; this mod reads version 1. Upgrade thrust and the thrust-board-ui plugin to matching releases.`,
    }
  }
  return { map: json as MapJson, error: null }
}

const hasBoard = (m: MapJson | null): m is MapJson => m !== null && !!m.board

function countsLine(m: MapJson): string {
  const c = m.counts
  return [
    `✓ ${c.done} done`,
    `● ${c.running} running`,
    `◐ ${c.review} review`,
    `○ ${c.ready + c.queued} ready`,
    `· ${c.pending} pending`,
    `✗ ${c.failed} failed`,
    `⊘ ${c.blocked + c.cancelled} blocked`,
  ].join('  ')
}

/** The same picture `thrust board map` draws: a column per layer, `▸` on the critical path. */
export function renderText(m: MapJson, columns: number): string {
  const critical = new Set(m.critical)
  const cell = (t: MapTaskRef) => `${GLYPH[t.status]}${critical.has(t.key) ? '▸' : ' '}${t.key}`
  const lines: string[] = [`board ${untrusted(m.board ?? '')}`]
  const layers = m.layers
  if (layers.length > 8 || columns < 40) {
    const body = layers.map((l, i) => `L${i}: ${l.map(t => cut(cell(t), 24)).join(', ')}`).join('\n')
    lines.push(untrusted(body))
  } else if (layers.length > 0) {
    const room = Math.max(6, Math.floor((columns - 3 * (layers.length - 1)) / layers.length))
    const cols = layers.map((l, i) => [`L${i}`, ...l.map(t => cut(cell(t), room))])
    const widths = cols.map(c => Math.max(...c.map(s => s.length)))
    const rows = Math.max(...cols.map(c => c.length))
    const grid: string[] = []
    for (let r = 0; r < rows; r++) {
      grid.push(
        cols
          .map((c, i) => (c[r] ?? '').padEnd(widths[i] ?? 0))
          .join(' | ')
          .trimEnd(),
      )
    }
    lines.push(untrusted(grid.join('\n')))
  }
  lines.push(countsLine(m))
  if (m.critical.length > 0) {
    lines.push(`▸ critical path (${m.critical.length}): ${untrusted(m.critical.join(' → '))}`)
  }
  return lines.join('\n')
}

/** `board 4/9 · 2 running · 1 queued · 1 blocked · 2 proposals`, only the parts that are not zero. */
export function bandText(m: MapJson): string {
  const c = m.counts
  const parts = [`board ${c.done}/${c.total}`]
  for (const [n, label] of [
    [c.running, 'running'],
    [c.review, 'review'],
    [c.queued, 'queued'],
    [c.blocked, 'blocked'],
    [c.failed, 'failed'],
  ] as const) {
    if (n > 0) parts.push(`${n} ${label}`)
  }
  const open = m.proposals?.open ?? 0
  if (open > 0) parts.push(`${open} ${open === 1 ? 'proposal' : 'proposals'}`)
  return parts.join(' · ')
}

// Module state: set by `register` from the options, and reset by a reload like any variable.
let bin = 'thrust'
let panel: Panel
let legacy = false
let generation = 0
let ticks = 0
let delayed: Timer | null = null
let inFlight: Promise<Read> | null = null
/** The last good read, reused while the board database is unchanged: a read never writes it, so
 * the same files with the same command line give the same snapshot. */
let last: { argv: string; sig: string; got: Read; at: number } | null = null
/** A real read at least this often regardless, in case a file system under-reports a change. */
const REREAD_MS = 16000
// The pane's refresh timer: one per module, cancelled before a new session.start sets another
// (a resume or /clear raises session.start again) and at session.end.
let timer: Timer | null = null

function stopTimer(): void {
  last = null
  delayed?.cancel()
  delayed = null
  generation++
  inFlight = null
  timer?.cancel()
  timer = null
}

/** Reads the map once (concurrent callers share the run) and stores it. Never throws. */
function refresh($: EngineInterface): Promise<Read> {
  const epoch = generation
  inFlight ??= (async () => {
    let got: Read
    try {
      if (!panel.sid) panel.sid = await $.session.id().catch(() => '')
      const argv =
        legacy || !panel.sid
          ? [bin, 'board', 'map', '--json']
          : [
              bin,
              'ui',
              'snapshot',
              '--json',
              '--session',
              panel.sid,
              ...(panel.board ? ['--board', panel.board] : []),
            ]
      const key = argv.join('\0')
      const now = await $.clock.now()
      // Taken before the read, so a write that lands during it is seen at the next tick.
      const sig = await dbSignature($, last?.got.map?.ui?.db)
      if (last && sig && sig === last.sig && key === last.argv && now - last.at < REREAD_MS) {
        got = last.got
      } else {
        let r = await $.process.run(argv, { timeoutMs: 5000 })
        if (r.exitCode === 2 && argv[1] === 'ui' && /unknown command/i.test(r.stderr)) {
          legacy = true
          r = await $.process.run([bin, 'board', 'map', '--json'], { timeoutMs: 5000 })
        }
        got = parse(r)
        last = got.error === null ? { argv: key, sig, got, at: now } : null
      }
    } catch (err) {
      // `process.run` rejects when the command cannot start (missing binary) or is still running
      // at the timeout. Only the second is worth retrying as is.
      got = {
        map: null,
        error: /time[d ]?out|still running/i.test(String(err)) ? TIMED_OUT : NOT_INSTALLED,
      }
    }
    if (epoch !== generation) return got
    try {
      await panel.sync(hostFor($), got.map)
      if (epoch !== generation) return got
      await update($, mapAtom, () => got.map)
      await update($, errorAtom, () => got.error)
      const now = await $.clock.now()
      await update($, atAtom, () => now)
    } catch {
      // The caller still gets what was read; the drawings keep the last stored map.
    }
    return got
  })().finally(() => {
    if (epoch === generation) inFlight = null
  })
  return inFlight
}

/** Size and mtime of the board database and its WAL, or '' when unknown (an older binary, a
 * stat refused): '' never matches, so the board is read as before. */
async function dbSignature($: EngineInterface, db: string | undefined): Promise<string> {
  if (!db) return ''
  const part = (path: string) =>
    $.fs.stat(path).then(
      s => s.size + '@' + s.mtimeMs,
      (e: unknown) => {
        if (/ENOENT/.test(String(e))) return '-'
        throw e
      },
    )
  try {
    return (await part(db)) + '|' + (await part(db + '-wal'))
  } catch {
    return ''
  }
}

/** True while a surface draws the board pane: the timer refreshes only then. */
async function isPlaced($: EngineInterface): Promise<boolean> {
  return (await $.ui.panes()).some(p => p.id === PANE && p.isPlaced && p.isShown)
}

async function tick($: EngineInterface): Promise<void> {
  try {
    if (panel.viewers.size || (await isPlaced($)) || (!panel.hidden && panel.current && ++ticks % 8 === 0))
      await refresh($)
  } catch {
    // A failed tick waits for the next one.
  }
}

/** What `/board` (no arguments) and `/thrust-board` print: for the person, sent nowhere. */
async function display($: EngineInterface, columns: number) {
  const got = await refresh($)
  let text: string
  if (got.error === NOT_INSTALLED) text = `thrust is not installed. ${INSTALL}`
  else if (got.error !== null) text = got.error
  else if (!hasBoard(got.map))
    text = 'No open board in this repository. Make one with /thrust-board:board new.'
  else text = renderText(got.map, columns)
  return { text, isTextDisplayOnly: true as const }
}

export const register: Register = (on, options) => {
  bin =
    typeof options.binaryPath === 'string' && options.binaryPath.trim() !== ''
      ? options.binaryPath.trim()
      : 'thrust'
  panel = new Panel(bin)

  on('session.start', async ($, e, next) => {
    await $.command.register({
      name: ALIAS,
      description:
        'Board map (no tokens). Args: pane | full | map | inbox | boards | new | message | options',
    })
    stopTimer()
    panel.reset()
    panel.board = undefined
    panel.sid = ''
    legacy = false
    if (!e.isInteractive) return next(e)
    timer = $.clock.every(2000, () => void tick($))
    void refresh($)
    return next(e)
  })

  on('session.end', ($, e, next) => {
    stopTimer()
    panel.reset()
    return next(e)
  })

  // With arguments the core plugin's prompt runs; bare, the map is drawn and sent nowhere. The
  // core command is namespaced (`thrust-board:board`); `board` covers a host that hands the short
  // spelling through. Matchers are spelled literally so `claude plugin validate` reads them.
  on('command.run', { command: ['board', 'thrust-board:board'] }, async ($, e, next) => {
    if ((e.args ?? '').trim() !== '') return next(e)
    return display($, e.presentation?.columns ?? 80)
  }).catch(($, e, next) => next(e))

  on('command.run', { command: 'thrust-board' }, async ($, e) => {
    const arg = (e.args ?? '').trim()
    const page = Object.hasOwn(PAGES, arg) ? PAGES[arg] : undefined
    if (page) {
      const opened = await panel.open(hostFor($), page, arg === 'full')
      return {
        text: opened ? 'Board pane opened.' : 'Pane unavailable on this surface. Try /thrust-board.',
        isTextDisplayOnly: true as const,
      }
    }
    return display($, e.presentation?.columns ?? 80)
  })

  // Refresh after a tool that may change the board; the call itself is never held or refused,
  // and `next` runs exactly once: a failure beneath is passed up unchanged.
  on('tool.call', async ($, e, next) => {
    try {
      return await next(e)
    } finally {
      if (AFTER_TOOLS.test(String(e.tool)) && !panel.hidden) {
        if (!panel.current) void refresh($)
        else
          delayed ??= $.clock.after(200, () => {
            delayed = null
            void refresh($)
          })
      }
    }
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Text } = $.ui.resolve(e)
    const map = await read($, mapAtom)
    const error = await read($, errorAtom)
    if (error !== null) {
      return (
        <Box flexDirection="column">
          <Text color="warning">{error === NOT_INSTALLED ? NOT_INSTALLED : error}</Text>
          {error === NOT_INSTALLED && <Text dimColor>{INSTALL}</Text>}
        </Box>
      )
    }
    if (!hasBoard(map)) return <Text dimColor>No open board in this repository.</Text>
    if (map.ui?.version === 1) return panel.render(hostFor($), e, map as Board)
    const critical = new Set(map.critical)
    return (
      <Box flexDirection="column">
        <Text bold>{bandText(map)}</Text>
        {map.layers.map((layer, i) => (
          <Box key={`layer-${i}`} flexDirection="row" flexWrap="wrap" gap={1}>
            <Text dimColor>L{i}</Text>
            {layer.map(t => (
              <Text key={t.id} color={COLOR[t.status]} bold={critical.has(t.key)}>
                {GLYPH[t.status]} {t.key}
              </Text>
            ))}
          </Box>
        ))}
      </Box>
    )
  })

  on('ui.render', { component: 'AbovePrompt' }, async ($, e, next) => {
    if (e.props.hasSurvey || panel.hidden) return next(e)
    const map = await read($, mapAtom)
    const error = await read($, errorAtom)
    const { Text } = $.ui.resolve(e)
    if (error === NOT_INSTALLED) return <Text color="warning">{NOT_INSTALLED}</Text>
    if (error !== null && error.includes('Upgrade')) {
      return <Text color="warning">thrust: upgrade needed (run /thrust-board)</Text>
    }
    if (!hasBoard(map)) return next(e)
    if (map.ui?.version === 1) return panel.band(hostFor($), e, map as Board)
    return <Text dimColor>{bandText(map)}</Text>
  })
}
