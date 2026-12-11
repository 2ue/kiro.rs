// Run with: node --test ui/tests/*.test.ts   (Node 22.18+ strips the TypeScript types natively)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { SEARCH_THRESHOLD, customCandidate, matchesQuery, moveActive, nodeText, showsSearch } from '../src/lib/select-search.ts'

test('搜索框：自动模式下选项达到 8 个才显示，也可以强制开关', () => {
  assert.equal(SEARCH_THRESHOLD, 8)
  assert.equal(showsSearch('auto', 7), false)
  assert.equal(showsSearch('auto', 8), true)
  assert.equal(showsSearch(true, 2), true)
  assert.equal(showsSearch(false, 200), false)
})

test('匹配：不分大小写，空白隔开的每一段都要出现；空关键字匹配全部', () => {
  assert.equal(matchesQuery('claude-opus-4-5', ''), true)
  assert.equal(matchesQuery('claude-opus-4-5', '   '), true)
  assert.equal(matchesQuery('claude-opus-4-5', 'OPUS'), true)
  assert.equal(matchesQuery('claude-opus-4-5', 'claude 4-5'), true)
  assert.equal(matchesQuery('claude-opus-4-5', 'claude sonnet'), false)
  assert.equal(matchesQuery('质量错误率', '错误'), true)
  assert.equal(matchesQuery('Gemini · /gemini/team', 'team gem'), true)
})

test('取文字：字符串、数字、数组、带 children 的元素都算，布尔和空值不算', () => {
  assert.equal(nodeText('全部'), '全部')
  assert.equal(nodeText(['全部', ' ', 12]), '全部 12')
  assert.equal(nodeText(null), '')
  assert.equal(nodeText(false), '')
  const element = { type: 'span', props: { children: ['路由 ', { type: 'b', props: { children: '/claude/cc' } }, false, '（停用）'] }, key: null }
  assert.equal(nodeText(element as never), '路由 /claude/cc（停用）')
  // 图标这类没有文字的元素不贡献内容
  assert.equal(nodeText([{ type: 'svg', props: {}, key: null } as never, 'Claude']), 'Claude')
})

test('上下键：到头绕回；没有高亮时向下取第一项、向上取最后一项；空列表没有高亮', () => {
  const values = ['a', 'b', 'c']
  assert.equal(moveActive(values, 'a', 1), 'b')
  assert.equal(moveActive(values, 'c', 1), 'a')
  assert.equal(moveActive(values, 'a', -1), 'c')
  assert.equal(moveActive(values, null, 1), 'a')
  assert.equal(moveActive(values, null, -1), 'c')
  assert.equal(moveActive(values, 'gone', 1), 'a')
  assert.equal(moveActive(values, 'b', 'first'), 'a')
  assert.equal(moveActive(values, 'b', 'last'), 'c')
  assert.equal(moveActive([], 'a', 1), null)
})

test('自填：输入的内容非空且不和已有选项重名时才能当新值', () => {
  assert.equal(customCandidate('  my-model  ', ['claude-opus-5']), 'my-model')
  assert.equal(customCandidate('', ['claude-opus-5']), null)
  assert.equal(customCandidate('   ', []), null)
  assert.equal(customCandidate('Claude-Opus-5', ['claude-opus-5']), null)
  assert.equal(customCandidate('opus', ['claude-opus-5']), 'opus')
})
