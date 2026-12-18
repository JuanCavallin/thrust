import { expect, test } from 'claude-code/testing'
import { mapRows, forecast, rate, elapsed, passCount, recoverySteps, stepSummary } from './model'
import type { Board, Task } from './model'

test('pass_count_reads_common_test_runners', () => {
  expect(passCount('test result: FAILED. 23 passed; 1 failed')).toBe('23/24 passed')
  expect(passCount('test result: ok. 10 passed; 0 failed\ntest result: ok. 4 passed; 0 failed')).toBe(
    '14/14 passed',
  )
  expect(passCount('Tests: 1 failed, 23 passed, 24 total')).toBe('23/24 passed')
  expect(passCount('24/24 tests passed')).toBe('24/24 passed')
  expect(passCount('compiling…')).toBe('')
  expect(passCount(null)).toBe('')
})

test('wall_time_reads_like_the_mockups', () => {
  expect(elapsed(0, 252_000)).toBe('04:12')
  expect(elapsed(0, 3_852_000)).toBe('1:04:12')
  expect(elapsed(NaN, 1)).toBe('—')
})

test('step_summary_names_what_each_tool_touched', () => {
  expect(stepSummary('Read', { file_path: 'src/auth/refresh.ts' })).toBe('src/auth/refresh.ts')
  expect(stepSummary('Bash', { command: 'npm test -- refresh.test\necho done' })).toBe(
    'npm test -- refresh.test',
  )
  expect(stepSummary('Grep', { pattern: 'expiry' })).toBe('expiry')
  expect(stepSummary('Agent', { description: 'Review the fix' })).toBe('Review the fix')
})

const t = (key: string, status: Task['status'] = 'done', extra: Partial<Task> = {}) =>
  ({ id: key, key, title: key, status, ...extra }) as Task

function board(edges: [string, string][], keys: string[], critical: string[]): Board {
  return {
    board: 'b',
    layers: [keys.map(k => t(k))],
    edges,
    critical,
    ui: { rows: keys.map(k => ({ id: k })) },
  } as unknown as Board
}

test('tree_follows_the_critical_input_and_mark_joins', () => {
  // a → c, b → c, c → d: one chain a → c → d (b joins c), one chain b that joins c.
  const m = board(
    [
      ['a', 'c'],
      ['b', 'c'],
      ['c', 'd'],
    ],
    ['a', 'b', 'c', 'd'],
    ['a', 'c', 'd'],
  )
  const branches = mapRows(m, new Set())
  expect(branches.map(x => x.node.task.key)).toEqual(['a', 'c', 'd', 'b'])
  expect(branches[1]!.node.also).toEqual(['b'])
  expect(branches[3]!.node.joins).toEqual(['c'])
})

test('forecast_uses_measured_rates_or_tokens_and_honors_cost_visibility', () => {
  const m = board([], ['a'], [])
  Object.assign(m.ui.rows[0]!, {
    run: { started: '2026-01-01T00:00Z', ended: '2026-01-01T00:02Z', cost: 0.5 },
  })
  const job = t('b', 'ready', { estimate: { low: 2, mode: 4, high: 6, tokens: 44000, source: 'plan' } })
  expect(forecast(job, true, rate(m))).toBe('Plan ~4m · ~$1.00')
  expect(forecast(job, true)).toBe('Plan ~4m · ~44k tokens')
  expect(forecast(job, false)).toBe('Plan ~4m')
})

test('recovery_steps_advance_with_the_fix', () => {
  const root = t('v3', 'review', { fix: 'fix1', merge: 'held' })
  const states = (fix?: Task) => recoverySteps(root, fix).map(s => s.state)
  expect(states(t('fix1', 'pending'))).toEqual(['done', 'current', 'todo', 'todo', 'todo'])
  expect(states(t('fix1', 'running', { owner: 's' }))).toEqual(['done', 'done', 'current', 'todo', 'todo'])
  expect(states(t('fix1', 'review', { owner: 's' }))).toEqual(['done', 'done', 'done', 'current', 'todo'])
})

test('deep_paths_resume_once_and_folds_leave_shared_inputs_visible', () => {
  const m = board([['a','b'],['a','c'],['b','d'],['c','d'],['d','e']],['a','b','c','d','e'],['a','b','d','e'])
  const visible = mapRows(m, new Set(), 2)
  expect(visible.map(x => x.node.task.key)).toEqual(['a','b','c','d','e'])
  expect(visible[3]!.from).toBe('b')
  expect(visible[0]!.node.descendants).toBe(4)
  expect(visible[1]!.node.descendants).toBe(2)
  expect(mapRows(m,new Set(['b'])).map(x=>x.node.task.key)).toEqual(['a','b','c'])
})
