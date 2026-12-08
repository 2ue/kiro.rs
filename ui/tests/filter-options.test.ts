// Run with: node --test ui/tests/*.test.ts   (Node 22.18+ strips the TypeScript types natively)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  accountOptions,
  endpointFilterNames,
  mergeNames,
  modelFilterNames,
  requestKeyOptions,
  shortKeyId,
} from '../src/features/shared/filter-options.ts'

test('合并名字：去空、去 unknown、不分大小写去重并保留先出现的写法、按名字排序', () => {
  assert.deepEqual(mergeNames(['b', ' a ', ''], ['A', 'unknown', 'c']), ['a', 'b', 'c'])
  assert.deepEqual(mergeNames(), [])
})

test('模型筛选的选项：清单和用量里出现过的合在一起', () => {
  assert.deepEqual(
    modelFilterNames(['claude-opus-5', 'gemini-4-carbon'], ['claude-opus-5', 'retired-model', 'unknown']),
    ['claude-opus-5', 'gemini-4-carbon', 'retired-model'],
  )
  assert.deepEqual(modelFilterNames([], []), [])
})

test('入口路径的选项来自用量里出现过的路径', () => {
  assert.deepEqual(endpointFilterNames(['/gemini/team/v1beta/models', '/claude/cc/v1/messages', 'unknown']), ['/claude/cc/v1/messages', '/gemini/team/v1beta/models'])
})

test('请求渠道的选项：配置里的带名称和短 ID，停用的标出来；只在用量里出现过的标成已删除，值是完整 ID', () => {
  const a = 'a'.repeat(64)
  const b = 'b'.repeat(64)
  const gone = 'c'.repeat(64)
  assert.equal(shortKeyId(a), 'aaaaaaaaaaaa')
  assert.deepEqual(
    requestKeyOptions([{ id: a, name: '主 Key', enabled: true }, { id: b, name: '', enabled: false }], [a, gone, 'unknown']),
    [
      { value: a, label: '主 Key · aaaaaaaaaaaa' },
      { value: b, label: '未命名 · bbbbbbbbbbbb（停用）' },
      { value: gone, label: 'cccccccccccc（已删除）' },
    ],
  )
})

test('账号的选项：按 ID 排序，写成“#ID 名称”，停用的标出来', () => {
  assert.deepEqual(
    accountOptions([{ id: 12, name: 'beta', enabled: false }, { id: 3, name: 'alpha', enabled: true }]),
    [{ value: '3', label: '#3 alpha' }, { value: '12', label: '#12 beta（停用）' }],
  )
})
