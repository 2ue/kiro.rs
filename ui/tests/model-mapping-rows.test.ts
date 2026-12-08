// Run with: node --test ui/tests/*.test.ts   (Node 22.18+ strips the TypeScript types natively)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { appendRows, completeRowCount, duplicateSources, rowsFromText, textFromRows } from '../src/features/accounts/model-mapping-rows.ts'

test('规则文本拆成行：认 ->、=>、→、=，注释和写不全的行不要', () => {
  assert.deepEqual(
    rowsFromText('a -> b\n# 注释\nc=>d\ne → f\n g = h \n只有来源 ->\n\n// 另一种注释'),
    [{ source: 'a', target: 'b' }, { source: 'c', target: 'd' }, { source: 'e', target: 'f' }, { source: 'g', target: 'h' }],
  )
  assert.deepEqual(rowsFromText(''), [])
})

test('行写回文本：只带来源和目标都填了的行，统一写成 来源 -> 目标', () => {
  const rows = [{ source: ' a ', target: 'b' }, { source: 'c', target: '' }, { source: '', target: '' }, { source: 'e', target: ' f ' }]
  assert.equal(textFromRows(rows), 'a -> b\ne -> f')
  assert.equal(completeRowCount(rows), 2)
  assert.equal(textFromRows([]), '')
  // 文本 → 行 → 文本，规则不变
  assert.equal(textFromRows(rowsFromText('x=y\nz => w')), 'x -> y\nz -> w')
})

test('追加规则：来源已有完整规则的跳过（不分大小写），没填全的不要，占位行去掉，没填完的同名行被顶替', () => {
  const current = [{ source: 'claude-opus-5', target: 'opus' }, { source: '', target: '' }, { source: 'half', target: '' }, { source: 'other-half', target: '' }]
  const result = appendRows(current, [
    { source: 'Claude-Opus-5', target: 'other' },
    { source: 'claude-sonnet-5', target: 'sonnet' },
    { source: 'claude-sonnet-5', target: 'again' },
    { source: 'no-target', target: ' ' },
    { source: 'half', target: 'now-done' },
  ])
  assert.deepEqual(result.rows, [
    { source: 'claude-opus-5', target: 'opus' },
    { source: 'other-half', target: '' },
    { source: 'claude-sonnet-5', target: 'sonnet' },
    { source: 'half', target: 'now-done' },
  ])
  assert.equal(result.added, 2)
  assert.equal(result.skipped, 2)
  assert.deepEqual(appendRows([], []), { rows: [], added: 0, skipped: 0 })
})

test('来源重复的名字每个只报一次', () => {
  assert.deepEqual(duplicateSources([{ source: 'a', target: '1' }, { source: 'A', target: '2' }, { source: 'b', target: '3' }, { source: 'a', target: '4' }, { source: '', target: '' }]), ['a'])
  assert.deepEqual(duplicateSources([{ source: 'a', target: '1' }, { source: 'b', target: '2' }]), [])
})
