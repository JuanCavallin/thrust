import type { Host } from './register'
import type { AgentInfo, EngineInterface } from 'claude-code'
import type { MapJson, MapTaskRef, Row, Snapshot } from '../types'

export const clean = (s: string, n = 220) =>
  Array.from(s.replace(/[\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/g, ' ').replace(/</g, '‹'))
    .slice(0, n)
    .join('')
export type Board = MapJson & { board: string; ui: Snapshot }
export type Task = MapTaskRef & Row
/** Derived views of one snapshot, computed once: an unchanged board keeps its snapshot object. */
const memo = <T>(fn: (m: Board) => T) => {
  const seen = new WeakMap<Board, T>()
  return (m: Board): T => {
    let v = seen.get(m)
    if (v === undefined) seen.set(m, (v = fn(m)))
    return v
  }
}
export const tasks = memo((m: Board): Task[] => {
  const rows = new Map(m.ui.rows.map(r => [r.id, r]))
  return m.layers.flat().map(t => ({ ...t, ...rows.get(t.id)! }))
})
export type Issue = {
  id: string
  revision: string
  title: string
  detail: string
  actions: string[]
  task?: Task
}
export const issues = memo(function issues(m: Board): Issue[] {
  const out: Issue[] = []
  for (const q of m.ui.questions)
    out.push({
      id: q.id,
      revision: q.id,
      title: 'Question · ' + q.from,
      detail: q.body,
      actions: ['answer', 'resolve'],
    })
  for (const p of m.ui.proposals)
    out.push({
      id: p.id,
      revision: p.id,
      title: 'Proposal · ' + (p.title || p.taskId),
      detail: [
        p.reason,
        p.acceptance,
        p.writeScope?.join(', '),
        p.dependsOnKeys.length ? 'After ' + p.dependsOnKeys.join(', ') : '',
        p.possibleDuplicateOf ? 'Possible duplicate of ' + p.possibleDuplicateOf : '',
      ]
        .filter(Boolean)
        .join(' · '),
      actions: ['accept', 'dismiss'],
    })
  let baseShown = false
  // Problems the person marked resolved at the revision they still have.
  const resolved = new Set(m.ui.resolved ?? [])
  for (const t of tasks(m)) {
    if (resolved.has(t.id)) continue
    let actions: string[] = [],
      title = ''
    if (t.status === 'review' && ['awaiting_approval', 'held', 'stale'].includes(t.merge || '')) {
      if (m.ui.paused && t.gate.startsWith('base red')) {
        if (baseShown) continue
        baseShown = true
      }
      title = t.merge === 'awaiting_approval' ? 'Merge approval' : 'Merge held'
      actions = ['approve', 'reject', 'resolve']
    } else if ((t.status === 'failed' || t.status === 'blocked') && !t.fix && !t.until) {
      title = t.status === 'failed' ? 'Failure' : 'Blocked'
      actions = ['retry', 'resolve']
    } else continue
    out.push({
      id: t.id,
      revision: t.rev,
      title: title + ' · ' + t.key,
      detail: [t.title, t.gate || t.reason, t.evidence, t.branch].filter(Boolean).join(' · '),
      task: t,
      actions,
    })
  }
  return out
})
export const active = (a: AgentInfo) => !['completed', 'failed', 'killed'].includes(a.status)
export const label = (a: AgentInfo) => clean(a.name || a.type, 25) + '·' + a.id.slice(0, 7)
export type Target = {
  key: string
  title: string
  agent?: string
  session?: string
  worker: boolean
  task?: string
  headless?: boolean
}
export function recipients(m: Board, sid: string, agents: AgentInfo[]): Target[] {
  const result: Target[] = []
  const rows = tasks(m)
  for (const a of agents.filter(active)) {
    const row = rows.find(r => r.owner === sid && r.agent === a.id)
    result.push({
      key: 'a' + a.id,
      agent: a.id,
      title: row?.label || a.name || a.id,
      worker: !!row,
      task: row?.id,
    })
  }
  for (const t of rows) {
    if (!t.owner || t.owner === sid || t.status !== 'running' || result.some(x => x.session === t.owner))
      continue
    result.push({
      key: 's' + t.owner,
      session: t.owner,
      task: t.id,
      title: t.label || t.key,
      worker: true,
      headless: t.headless,
    })
  }
  return result
}
// Only the explicit Thrust composer interprets leading addresses.
export function route(raw: string, targets: Target[], selected: string[]) {
  const ids = new Set(selected)
  let body = raw.trim()
  while (body.startsWith('@')) {
    const token = body.split(/\s+/)[0]!.slice(1)
    const group = token === 'all' || token === 'workers'
    const matches = group
      ? targets.filter(t => token === 'all' || t.worker)
      : targets.filter(t => t.title === token || t.agent === token || t.session === token)
    if (token === 'main') ids.add('main')
    else if (!matches.length || (!group && matches.length !== 1))
      throw Error('Unknown or ambiguous @' + token + '. Select a recipient.')
    else matches.forEach(t => ids.add(t.key))
    body = body.slice(token.length + 1).trim()
  }
  if (!ids.size) ids.add('main')
  if (ids.has('main') && ids.size > 1) throw Error('Send to main separately.')
  if (!body) throw Error('Enter a message.')
  return { ids: [...ids], body }
}
export async function transcript(host: Host, id: string, last = 10) {
  const rows = await host.session.messages({ agentId: id, last })
  if (!Array.isArray(rows)) throw Error(rows.deny)
  return rows
    .flatMap(r => [
      r.text ? clean(r.role + ' › ' + r.text, 350) : '',
      ...r.toolUses.map(t => clean('↳ ' + t.tool, 90)),
    ])
    .filter(Boolean)
    .slice(-14)
}
/** Wall time as the mockups draw it: `04:12`, or `1:04:12` past an hour; `—` when unknown. */
export function elapsed(start: number, end: number) {
  if (!Number.isFinite(start) || !Number.isFinite(end) || end < start) return '—'
  const s = Math.floor((end - start) / 1000),
    two = (n: number) => String(n).padStart(2, '0')
  const h = Math.floor(s / 3600),
    m = Math.floor(s / 60) % 60
  return (h ? h + ':' + two(m) : two(m)) + ':' + two(s % 60)
}
/** `2m`, `3h`, `4d` since a time; '' when unknown. */
export function ago(at: string | null | undefined, now: number) {
  const t = at ? Date.parse(at) : NaN
  if (!Number.isFinite(t) || now < t) return ''
  const m = Math.floor((now - t) / 60000)
  return m < 60 ? Math.max(1, m) + 'm' : m < 1440 ? Math.floor(m / 60) + 'h' : Math.floor(m / 1440) + 'd'
}
/** What a task or agent has spent: dollars when known, else tokens, else `—`. */
export function spend(t?: Task, a?: AgentInfo): string {
  if (a?.cost) return '~$' + a.cost.usd.toFixed(2)
  const r = t?.run
  if (r?.cost != null) return '~$' + r.cost.toFixed(2)
  const tokens = (r?.tokens_in ?? 0) + (r?.tokens_out ?? 0)
  return tokens ? '~' + (tokens >= 1000 ? Math.round(tokens / 1000) + 'k' : tokens) + ' tok' : '—'
}
/** Dollars spent across the board's runs and this session's agents. */
export function totalSpend(rows: Task[], agents: AgentInfo[]) {
  return rows.reduce((n, t) => n + (t.run?.cost ?? 0), 0) + agents.reduce((n, a) => n + (a.cost?.usd ?? 0), 0)
}
/** `23/24 passed` from a test runner's output (cargo, jest, vitest, pytest), else ''. */
export function passCount(text: string | null | undefined): string {
  if (!text) return ''
  const slash = text.match(/(\d+)\s*\/\s*(\d+)\s+(?:tests?\s+)?passed/i)
  if (slash) return slash[1] + '/' + slash[2] + ' passed'
  const sum = (re: RegExp) => [...text.matchAll(re)].reduce((n, m) => n + Number(m[1]), 0)
  const passed = sum(/(\d+)\s+passed/gi),
    failed = sum(/(\d+)\s+failed/gi),
    total = text.match(/(\d+)\s+total/i)
  if (!passed && !failed) return ''
  return passed + '/' + (total ? Number(total[1]) : passed + failed) + ' passed'
}
/** One line saying what a tool did: the file, command, pattern or description it was given. */
export function stepSummary(tool: string, input: Record<string, unknown> | undefined): string {
  const str = (k: string) => (typeof input?.[k] === 'string' ? (input[k] as string) : '')
  const first = (s: string) => s.split(/\r?\n/)[0] ?? ''
  if (/^(Read|Edit|Write|MultiEdit|NotebookEdit)$/.test(tool)) return str('file_path') || str('notebook_path')
  if (/^(Bash|PowerShell)$/.test(tool)) return first(str('command'))
  if (/^(Grep|Glob)$/.test(tool)) return str('pattern')
  if (/^(Task|Agent)$/.test(tool)) return str('description')
  for (const v of Object.values(input ?? {})) if (typeof v === 'string') return first(v)
  return ''
}
/** One tool step of the Agent page, from either source (a session transcript or a headless run). */
export type Step = { at: string; tool: string; summary: string; result: string; error: boolean }
export type Activity = {
  steps: Step[]
  text: string
  files: { path: string; added: number | null; removed: number | null }[]
  note: string
}
/** A session agent's activity from its transcript: steps, files it edited and its last words. */
export async function sessionActivity(host: Host, id: string): Promise<Activity> {
  const rows = await host.session.messages({ agentId: id, last: 30 })
  if (!Array.isArray(rows)) throw Error(rows.deny)
  const steps: Step[] = [],
    files = new Map<string, null>()
  let text = ''
  for (const r of rows) {
    if (r.role === 'assistant' && r.text) text = r.text
    for (const t of r.toolUses ?? []) {
      const summary = stepSummary(t.tool, t.input)
      if (/^(Edit|Write|MultiEdit|NotebookEdit)$/.test(t.tool) && summary) files.set(summary, null)
      const out = (t.text ?? '').trim().split(/\r?\n/).filter(Boolean).at(-1) ?? ''
      steps.push({
        at: '',
        tool: t.tool,
        summary,
        result: out,
        error: !!(t as { isError?: boolean }).isError,
      })
    }
  }
  return {
    steps: steps.slice(-20),
    text: clean(text, 400),
    files: [...files.keys()].map(path => ({ path, added: null, removed: null })),
    note: '',
  }
}
/** A path through the dependency graph: `from` names what feeds its first task, `joins` the tasks its
 * last one feeds elsewhere, `also` the extra inputs of a task joined mid-chain. */
export type Chain = { nodes: Task[]; from: string[]; also: Map<string, string[]>; joins: string[] }
/** The board as chains, in dependency order: each task continues the chain of its most critical
 * input when that input ends a chain, otherwise starts a new one. Bounded to `max` chains. */
export const chains = memo((m: Board): Chain[] => {
  const rows = tasks(m)
  const deps = (k: string) => m.edges.filter(e => e[1] === k).map(e => e[0])
  const crit = new Set(m.critical)
  const out: Chain[] = [],
    of = new Map<string, Chain>()
  for (const t of rows) {
    const ds = deps(t.key).sort((a, b) => Number(crit.has(b)) - Number(crit.has(a)))
    const parent = ds.find(d => of.get(d)?.nodes.at(-1)?.key === d)
    let c: Chain
    if (parent) {
      c = of.get(parent)!
      c.nodes.push(t)
      const rest = ds.filter(d => d !== parent)
      if (rest.length) c.also.set(t.key, rest)
    } else {
      c = { nodes: [t], from: ds, also: new Map(), joins: [] }
      out.push(c)
    }
    of.set(t.key, c)
  }
  for (const c of out) {
    const last = c.nodes.at(-1)!.key
    c.joins = m.edges.filter(e => e[0] === last).map(e => e[1])
  }
  return out
})
/** The five steps of an automatic recovery, from the failed task and its fix. */
export function recoverySteps(root: Task, fix: Task | undefined) {
  const fixed = !!fix && ['review', 'done'].includes(fix.status)
  const merging = ['queued', 'running'].includes(root.merge ?? '')
  const done = [
    true,
    !!fix && (!!fix.owner || fix.status !== 'pending'),
    fixed,
    root.status === 'done' || root.merge === 'landed' || (fixed && fix!.status === 'done' && !merging),
    root.status === 'done',
  ]
  const names = [
    'Identified failing test',
    'Assigned fix to ' + (fix?.label || fix?.key || 'a worker'),
    'Correcting ' + (fix ? fix.title.charAt(0).toLowerCase() + fix.title.slice(1) : 'the failure'),
    'Reverify',
    'Resume merge',
  ]
  const current = done.indexOf(false)
  return names.map((name, i) => ({
    name,
    state: done[i] ? 'done' : i === current ? 'current' : ('todo' as 'done' | 'current' | 'todo'),
  }))
}
