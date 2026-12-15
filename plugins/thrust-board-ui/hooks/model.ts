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
    out.push({ id: q.id, revision: q.id, title: 'Question · ' + q.from, detail: q.body, actions: ['answer'] })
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
  for (const t of tasks(m)) {
    let actions: string[] = [],
      title = ''
    if (t.status === 'review' && ['awaiting_approval', 'held', 'stale'].includes(t.merge || '')) {
      if (m.ui.paused && t.gate.startsWith('base red')) {
        if (baseShown) continue
        baseShown = true
      }
      title = t.merge === 'awaiting_approval' ? 'Merge approval' : 'Merge held'
      actions = ['approve', 'reject']
    } else if ((t.status === 'failed' || t.status === 'blocked') && !t.fix && !t.until) {
      title = t.status === 'failed' ? 'Failure' : 'Blocked'
      actions = ['retry']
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
export function elapsed(start: number, end: number) {
  if (!Number.isFinite(start) || !Number.isFinite(end) || end < start) return '—'
  const s = Math.floor((end - start) / 1000)
  return Math.floor(s / 60) + ':' + String(s % 60).padStart(2, '0')
}
