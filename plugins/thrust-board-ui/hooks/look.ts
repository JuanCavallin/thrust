// The board's look, shared by the pane, the band and `/thrust-board`'s text: one status vocabulary,
// widths measured in terminal cells, and the box-drawn table `/thrust-board text` prints.
import type { TaskStatus } from '../types'

/** How a task reads at a glance: a glyph, a word and a theme color (adapts to light and dark). */
export type Look = { glyph: string; word: string; color: string }

const LOOKS: Record<TaskStatus, Look> = {
  running: { glyph: '●', word: 'Running', color: 'success' },
  review: { glyph: '◐', word: 'Review', color: 'merged' },
  ready: { glyph: '○', word: 'Ready', color: 'suggestion' },
  queued: { glyph: '○', word: 'Queued', color: 'suggestion' },
  pending: { glyph: '·', word: 'Pending', color: 'inactive' },
  done: { glyph: '✓', word: 'Done', color: 'success' },
  failed: { glyph: '✗', word: 'Failed', color: 'error' },
  blocked: { glyph: '⊘', word: 'Blocked', color: 'error' },
  cancelled: { glyph: '⊘', word: 'Cancelled', color: 'inactive' },
}

const MERGE: Record<string, string> = {
  queued: 'Merge queued',
  running: 'Merging',
  awaiting_approval: 'Needs approval',
  held: 'Merge held',
  stale: 'Merge stale',
  conflict: 'Conflict',
  red: 'Checks failed',
  landed: 'Landed',
}

/** A task's look, with recovery (a linked fix or a self-clearing block) and merge state first. */
export function look(
  status: TaskStatus,
  o: { fixing?: boolean; until?: boolean; merge?: string | null } = {},
): Look {
  if (o.fixing) return { glyph: '↻', word: 'Recovering', color: 'warning' }
  if (o.until) return { glyph: '◇', word: 'Waiting', color: 'warning' }
  const base = LOOKS[status] ?? { glyph: '?', word: status, color: 'inactive' }
  if (status === 'review' && o.merge && MERGE[o.merge]) {
    const attention = o.merge === 'awaiting_approval' || o.merge === 'held'
    return {
      glyph: attention ? '!' : base.glyph,
      word: MERGE[o.merge]!,
      color: attention ? 'warning' : base.color,
    }
  }
  return base
}

/** Terminal cells a code point takes: 0 for combining marks and joiners, 2 for wide CJK and emoji. */
function cellWidth(cp: number): number {
  if ((cp >= 0x300 && cp <= 0x36f) || (cp >= 0x200b && cp <= 0x200f) || cp === 0xfe0f || cp === 0x20e3)
    return 0
  if (
    (cp >= 0x1100 && cp <= 0x115f) ||
    (cp >= 0x2e80 && cp <= 0xa4cf) ||
    (cp >= 0xac00 && cp <= 0xd7a3) ||
    (cp >= 0xf900 && cp <= 0xfaff) ||
    (cp >= 0xfe30 && cp <= 0xfe4f) ||
    (cp >= 0xff00 && cp <= 0xff60) ||
    (cp >= 0xffe0 && cp <= 0xffe6) ||
    (cp >= 0x1f300 && cp <= 0x1faff) ||
    (cp >= 0x20000 && cp <= 0x3fffd)
  )
    return 2
  return 1
}

export const cells = (s: string) => Array.from(s).reduce((n, ch) => n + cellWidth(ch.codePointAt(0)!), 0)

/** `s` cut to at most `n` cells, `…` marking a cut; never splits a wide character. */
export function fit(s: string, n: number): string {
  if (cells(s) <= n) return s
  let out = '',
    used = 0
  for (const ch of s) {
    const w = cellWidth(ch.codePointAt(0)!)
    if (used + w > n - 1) break
    out += ch
    used += w
  }
  return out + '…'
}

const pad = (s: string, n: number) => s + ' '.repeat(Math.max(0, n - cells(s)))
const center = (s: string, n: number) => {
  const room = Math.max(0, n - cells(s))
  return ' '.repeat(Math.floor(room / 2)) + s + ' '.repeat(Math.ceil(room / 2))
}

/**
 * A box-drawn table no wider than `max` cells, a rule between rows, as Claude Code draws a
 * Markdown table. The widest column gives way first; none goes below its header or 6 cells.
 */
export function boxTable(head: string[], rows: string[][], max: number): string {
  const n = head.length
  const width = head.map((h, i) => Math.max(cells(h), ...rows.map(r => cells(r[i] ?? ''))))
  const floor = head.map(h => Math.max(6, cells(h)))
  const total = () => width.reduce((a, b) => a + b, 0) + 3 * n + 1
  while (total() > max) {
    let widest = -1
    for (let i = 0; i < n; i++)
      if (width[i]! > floor[i]! && (widest < 0 || width[i]! > width[widest]!)) widest = i
    if (widest < 0) break
    width[widest]!--
  }
  const rule = (l: string, m: string, r: string) => l + width.map(w => '─'.repeat(w + 2)).join(m) + r
  const line = (cols: string[], align: (s: string, w: number) => string) =>
    '│' + cols.map((c, i) => ' ' + align(fit(c, width[i]!), width[i]!) + ' ').join('│') + '│'
  const out = [rule('┌', '┬', '┐'), line(head, center)]
  for (const r of rows) out.push(rule('├', '┼', '┤'), line(r, pad))
  out.push(rule('└', '┴', '┘'))
  return out.join('\n')
}

/** What each task still waits on: its dependencies that are not done. */
export function waitsOn(edges: [string, string][], status: Map<string, TaskStatus>, key: string): string[] {
  return edges.filter(([from, to]) => to === key && status.get(from) !== 'done').map(([from]) => from)
}

/** Keep path components together where possible. The terminal wraps oversized filenames. */
export function wrapPath(path: string, width: number) {
  const lines: string[] = []
  let line = ''
  for (const part of path.split(/(?<=[/\\])/)) {
    if (line && cells(line + part) > width) {
      lines.push(line)
      line = ''
    }
    line += part
  }
  return [...lines, line].join('\n')
}

/** Explicit terminal rows keep branch connectors aligned beside wrapped labels. */
export function mapLines(text: string, width: number): string[] {
  const lines: string[] = []
  let line = ''
  for (const word of text.split(/ +/)) {
    if (line && cells(line) + 1 + cells(word) > width) {
      lines.push(line)
      line = ''
    }
    if (line) line += ' '
    for (const ch of word) {
      if (line && cells(line) + cells(ch) > width) {
        lines.push(line)
        line = ''
      }
      line += ch
    }
  }
  if (line) lines.push(line)
  return lines
}
