import { expect, test } from 'claude-code/testing'
import { boxTable, cells, fit, look, waitsOn, wrapPath } from './look'

test('box_table_draws_aligned_rows_within_the_width', () => {
  const t = boxTable(
    ['Task', 'State'],
    [
      ['schema', '✓ Done'],
      ['a-much-longer-task-key-here', '● Running'],
    ],
    30,
  )
  const lines = t.split('\n')
  expect(lines[0]!.startsWith('┌')).toBe(true)
  expect(lines.at(-1)!.startsWith('└')).toBe(true)
  for (const l of lines) expect(cells(l)).toBe(cells(lines[0]!))
  expect(cells(lines[0]!)).toBeLessThanOrEqual(30)
  expect(t).toContain('…')
})

test('wide_characters_count_two_cells_and_are_never_split', () => {
  expect(cells('日本')).toBe(4)
  expect(cells(fit('日本語テキスト', 6))).toBeLessThanOrEqual(6)
  const t = boxTable(['Title'], [['日本語'], ['abc']], 40).split('\n')
  for (const l of t) expect(cells(l)).toBe(cells(t[0]!))
})

test('look_puts_recovery_and_merge_attention_first', () => {
  expect(look('running', { fixing: true }).word).toBe('Recovering')
  expect(look('blocked', { until: true }).word).toBe('Waiting')
  expect(look('review', { merge: 'awaiting_approval' })).toMatchObject({ glyph: '!', word: 'Needs approval' })
  expect(look('done').glyph).toBe('✓')
})

test('waits_on_lists_only_unfinished_dependencies', () => {
  const s = new Map([
    ['a', 'done'],
    ['b', 'running'],
  ] as const)
  expect(
    waitsOn(
      [
        ['a', 'c'],
        ['b', 'c'],
      ],
      new Map(s),
      'c',
    ),
  ).toEqual(['b'])
})

test('scope_wraps_at_directory_boundaries_preserving_the_path', () => {
  expect(wrapPath('src/import/validation/Column.tsx', 18)).toBe('src/import/\nvalidation/\nColumn.tsx')
  expect(wrapPath('src/界/abc', 7)).toBe('src/界/\nabc')
})
