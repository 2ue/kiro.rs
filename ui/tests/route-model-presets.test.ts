import assert from 'node:assert/strict'
import test from 'node:test'
import { coveringWildcard, hasRule, ruleMatches, seriesWildcards, toggleRule } from '../src/features/routes/route-model-presets.ts'

test('系列通配：按前两段分组，一个系列至少两个名字才给出', () => {
  const series = seriesWildcards([
    'claude-opus-4-5',
    'claude-opus-4-5-20251101',
    'claude-opus-4-6',
    'claude-sonnet-4-5',
    'claude-sonnet-4',
    'claude-haiku-4-5',
  ])
  assert.deepEqual(series, [
    { pattern: 'claude-opus-*', count: 3 },
    { pattern: 'claude-sonnet-*', count: 2 },
  ])
})

test('系列通配：前缀带末尾的横杠，gemini-3-* 不会把 gemini-3.8-flash 算进去', () => {
  const series = seriesWildcards(['gemini-3-pro-image', 'gemini-3.8-flash', 'gemini-3.8-pro', 'gemini-4-carbon', 'gemini-4-argon', 'Gemini-4-Carbon', ' '])
  assert.deepEqual(series, [
    { pattern: 'gemini-3.8-*', count: 2 },
    { pattern: 'gemini-4-*', count: 2 },
  ])
  assert.equal(ruleMatches('gemini-3-*', 'gemini-3.8-flash'), false)
  assert.equal(ruleMatches('gemini-3-*', 'gemini-3-pro-image'), true)
})

test('系列通配：只有两段的名字不成系列', () => {
  assert.deepEqual(seriesWildcards(['gpt-4', 'gpt-5', 'solo']), [])
})

test('规则命中：一模一样、尾部 * 按前缀、单独 * 全匹配，不分大小写', () => {
  assert.equal(ruleMatches('claude-opus-4-5', 'Claude-Opus-4-5'), true)
  assert.equal(ruleMatches('claude-opus-4-5', 'claude-opus-4-5-20251101'), false)
  assert.equal(ruleMatches('claude-opus-*', 'claude-opus-4-5-20251101'), true)
  assert.equal(ruleMatches('*', 'anything'), true)
  assert.equal(ruleMatches('', 'anything'), false)
  assert.equal(ruleMatches('claude-opus-*', ''), false)
})

test('已被通配覆盖：返回覆盖它的那条规则，精确规则不算', () => {
  assert.equal(coveringWildcard(['claude-opus-4-5', ' claude-opus-* '], 'claude-opus-4-6'), 'claude-opus-*')
  assert.equal(coveringWildcard(['claude-opus-4-5'], 'claude-opus-4-5'), null)
  assert.equal(coveringWildcard(['claude-sonnet-*'], 'claude-opus-4-5'), null)
})

test('点标签：没有就加在最后，有就去掉；空行和重复顺手去掉', () => {
  assert.deepEqual(toggleRule(['claude-opus-4-5', '', ' claude-opus-4-5 '], 'claude-sonnet-*'), ['claude-opus-4-5', 'claude-sonnet-*'])
  assert.deepEqual(toggleRule(['claude-opus-4-5', 'claude-sonnet-*'], 'Claude-Sonnet-*'), ['claude-opus-4-5'])
  assert.deepEqual(toggleRule([], 'gemini-4-*'), ['gemini-4-*'])
  assert.deepEqual(toggleRule(['a', ''], '  '), ['a'])
  assert.equal(hasRule([' Claude-Opus-* '], 'claude-opus-*'), true)
  assert.equal(hasRule(['claude-opus-*'], ''), false)
})
