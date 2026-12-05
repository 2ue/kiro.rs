import { officialCreditRateLabel } from '../src/lib/official-model-rates.ts'
import { parseSubscriptionModelImport } from '../src/lib/subscription-model-import.ts'
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { canonicalModelId, parseModelIds, modelQuerySpellings } from '../src/lib/model-identity.ts'
import { supportsModel } from '../src/features/external-pools/external-pool-list.ts'
import type { ExternalPool } from '../src/types/api.ts'
import { buildTestModelOptions } from '../src/lib/test-models.ts'

test('型号统一保留非 Claude 版本、供应商前缀、日期和两种后缀顺序', () => {
  for (const [input, expected] of [
    [' CLAUDE-OPUS-4.5 ', 'claude-opus-4-5'],
    ['claude-3.5-sonnet-20241022', 'claude-3-5-sonnet-20241022'],
    ['claude-opus-4.5-thinking[1m]', 'claude-opus-4-5-thinking[1m]'],
    ['claude-opus-4.5[1m]-thinking', 'claude-opus-4-5[1m]-thinking'],
    ['deepseek-3.2', 'deepseek-3.2'],
    ['minimax-m2.5', 'minimax-m2.5'],
    ['vendor/claude-opus-4.5', 'vendor/claude-opus-4.5'],
  ]) {
    assert.equal(canonicalModelId(input), expected)
    assert.equal(canonicalModelId(expected), expected)
  }
  assert.deepEqual(parseModelIds('claude-opus-4.5，CLAUDE-OPUS-4-5\nminimax-m2.5;deepseek-3.2'), [
    'claude-opus-4-5', 'minimax-m2.5', 'deepseek-3.2',
  ])
})

test('本地账号测试提交标准 ID 并合并语法重复项', () => {
  const options = buildTestModelOptions([{ model: 'claude-opus-4.5', displayName: 'Claude Opus 4.5' }], ['CLAUDE-OPUS-4-5', 'minimax-m2.5'])
  assert.equal(options.filter((option) => option.id === 'claude-opus-4-5').length, 1)
  assert.equal(options.find((option) => option.id === 'claude-opus-4-5')?.label, 'claude-opus-4-5')
  assert.ok(options.some((option) => option.id === 'minimax-m2.5'))
  assert.ok(options.every((option) => !option.id.startsWith('claude-') || !/\d\.\d/.test(option.id)))
})

test('外部池模型筛选兼容历史点号并保留白名单和黑名单语义', () => {
  const pool = { supportedModels: ['claude-opus-4.5', 'minimax-m2.5'], modelFilterMode: 'allowlist' } as ExternalPool
  assert.equal(supportsModel(pool, 'claude-opus-4-5'), true)
  assert.equal(supportsModel(pool, 'claude-opus-4-6'), false)
  assert.equal(supportsModel(pool, 'minimax-m2-5'), false)
  assert.equal(supportsModel({ ...pool, modelFilterMode: 'denylist' }, 'claude-opus-4-5'), false)
  assert.equal(supportsModel({ ...pool, modelFilterMode: 'denylist' }, 'claude-opus-4-6'), true)
})

test('价格与历史精确别名保留日期和供应商，不扩大成同族型号', () => {
  assert.deepEqual(modelQuerySpellings('claude-opus-4-5'), ['claude-opus-4-5', 'claude-opus-4.5'])
  assert.deepEqual(modelQuerySpellings('claude-sonnet-4-20250514'), ['claude-sonnet-4-20250514'])
  assert.deepEqual(modelQuerySpellings('vendor/claude-opus-4.5'), ['vendor/claude-opus-4.5'])
  assert.deepEqual(modelQuerySpellings('minimax-m2.5'), ['minimax-m2.5'])
})

test('订阅批量粘贴解析 TSV 和 JSON，倍率及窗口不混入型号', () => {
  const tsv = parseSubscriptionModelImport('claude-opus-4.5\t2.2x\t1M\nminimax-m2.5\t0.25\t200K')
  assert.deepEqual(tsv.models, ['claude-opus-4-5', 'minimax-m2.5'])
  assert.deepEqual(tsv.metadata['claude-opus-4-5'], { rateMultiplier: '2.2', maxInputTokens: 1000000 })
  assert.equal(tsv.errors.length, 0)
  const json = parseSubscriptionModelImport('[{"model":"claude-opus-4.5","rateMultiplier":2.2,"maxInputTokens":1000000},"deepseek-3.2"]')
  assert.deepEqual(json.models, ['claude-opus-4-5', 'deepseek-3.2'])
  assert.equal(parseSubscriptionModelImport('minimax-m2.5\tbroken\t0').errors.length, 2)
  assert.equal(parseSubscriptionModelImport('[invalid]').errors.length, 1)
})

test('官方分段倍率保留边界和最大窗口，与美元 Token 价格分离', () => {
  assert.equal(officialCreditRateLabel('0.06x*', [{ throughInputTokens: 100000, multiplier: '0.06' }, { throughInputTokens: null, multiplier: '0.3' }]), '≤100K: 0.06x / >100K: 0.3x')
  assert.equal(officialCreditRateLabel('2.7x*', [{ throughInputTokens: 200000, multiplier: '2.7' }, { throughInputTokens: 500000, multiplier: '5.4' }]), '≤200K: 2.7x / >200K–500K: 5.4x')
  assert.equal(officialCreditRateLabel('0.25x'), '0.25x')
})
