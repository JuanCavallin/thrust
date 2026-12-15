import { expect, test } from 'claude-code/testing'
import { chains, elapsed, passCount, recoverySteps, stepSummary } from './model'
import type { Board, Task } from './model'

test('pass_count_reads_common_test_runners', () => {
  expect(passCount('test result: FAILED. 23 passed; 1 failed')).toBe('23/24 passed')
  expect(passCount('test result: ok. 10 passed; 0 failed\ntest result: ok. 4 passed; 0 failed')).toBe('14/14 passed')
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
  expect(stepSummary('Bash', { command: 'npm test -- refresh.test\necho done' })).toBe('npm test -- refresh.test')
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

test('chains_follow_the_critical_input_and_mark_joins', () => {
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
  const cs = chains(m)
  expect(cs.map(c => c.nodes.map(n => n.key))).toEqual([['a', 'c', 'd'], ['b']])
  expect(cs[0]!.also.get('c')).toEqual(['b'])
  expect(cs[1]!.joins).toEqual(['c'])
})

test('recovery_steps_advance_with_the_fix', () => {
  const root = t('v3', 'review', { fix: 'fix1', merge: 'held' })
  const states = (fix?: Task) => recoverySteps(root, fix).map(s => s.state)
  expect(states(t('fix1', 'pending'))).toEqual(['done', 'current', 'todo', 'todo', 'todo'])
  expect(states(t('fix1', 'running', { owner: 's' }))).toEqual(['done', 'done', 'current', 'todo', 'todo'])
  expect(states(t('fix1', 'review', { owner: 's' }))).toEqual(['done', 'done', 'done', 'current', 'todo'])
})
