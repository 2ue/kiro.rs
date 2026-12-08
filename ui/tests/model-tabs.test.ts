// Run with: node --test ui/tests/*.test.ts   (Node 22.18+ strips the TypeScript types natively)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  capabilityStatusFor,
  modelTabCounts,
  modelTabFromParam,
  pricingStatusFor,
  tabModels,
  tabPlatforms,
  tabPrices,
} from '../src/features/models/model-tabs.ts'

const model = (platform: 'claude' | 'gemini', id: string, listed = true) => ({
  platform,
  listed,
  model: id,
  displayName: id,
  supportedInputTypes: ['TEXT'],
})
const price = (platform: 'claude' | 'gemini', id: string) => ({
  platform,
  model: id,
  pricing: {
    inputCostPerToken: 0.000003,
    outputCostPerToken: 0.000015,
    cacheCreationInputTokenCost: 0,
    cacheCreation1hInputTokenCost: 0,
    cacheReadInputTokenCost: 0,
  },
})

const claudeModels = [model('claude', 'claude-opus-5'), model('claude', 'claude-haiku-5-5', false)]
const geminiModels = [model('gemini', 'gemini-2.5-pro')]
// 接口不带平台参数时的形态：顶层是合并结果，byPlatform 里是各平台自己的状态。
const capabilities = {
  available: true,
  source: 'multiple',
  modelCount: 3,
  models: [...claudeModels, ...geminiModels],
  byPlatform: {
    claude: { available: true, source: 'anthropic-seed', modelCount: 2, models: claudeModels },
    gemini: { available: true, source: 'gemini-seed', modelCount: 1, models: geminiModels },
  },
}
const pricing = {
  available: true,
  source: 'multiple',
  sourceUrl: '',
  modelCount: 1,
  models: [price('claude', 'claude-opus-5')],
  byPlatform: {
    claude: { available: true, source: 'litellm', sourceUrl: 'https://example.invalid/prices', modelCount: 1, models: [price('claude', 'claude-opus-5')] },
    gemini: { available: false, source: 'built-in', sourceUrl: '', modelCount: 0, models: [] },
  },
}

test('the platform query parameter picks the tab, anything else is the all tab', () => {
  assert.equal(modelTabFromParam('claude'), 'claude')
  assert.equal(modelTabFromParam('gemini'), 'gemini')
  assert.equal(modelTabFromParam(null), 'all')
  assert.equal(modelTabFromParam(''), 'all')
  assert.equal(modelTabFromParam('all'), 'all')
  assert.equal(modelTabFromParam('openai'), 'all')
  assert.deepEqual(tabPlatforms('all'), ['claude', 'gemini'])
  assert.deepEqual(tabPlatforms('gemini'), ['gemini'])
})

test('the all tab lists every platform in order, a platform tab only its own models', () => {
  assert.deepEqual(tabModels(capabilities, 'all').map((item) => `${item.platform}:${item.model}`), [
    'claude:claude-opus-5',
    'claude:claude-haiku-5-5',
    'gemini:gemini-2.5-pro',
  ])
  assert.deepEqual(tabModels(capabilities, 'claude').map((item) => item.model), ['claude-opus-5', 'claude-haiku-5-5'])
  assert.deepEqual(tabModels(capabilities, 'gemini').map((item) => item.model), ['gemini-2.5-pro'])
  assert.deepEqual(tabModels(undefined, 'all'), [])
  assert.deepEqual(modelTabCounts(capabilities), { all: 3, claude: 2, gemini: 1 })
  assert.deepEqual(modelTabCounts(undefined), { all: 0, claude: 0, gemini: 0 })
})

test('prices follow the same tab rule and never cross platforms', () => {
  assert.deepEqual(tabPrices(pricing, 'all').map((item) => `${item.platform}:${item.model}`), ['claude:claude-opus-5'])
  assert.deepEqual(tabPrices(pricing, 'gemini'), [])
  assert.equal(pricingStatusFor(pricing, 'gemini')?.available, false)
  assert.equal(pricingStatusFor(pricing, 'claude')?.source, 'litellm')
  assert.equal(capabilityStatusFor(capabilities, 'gemini')?.source, 'gemini-seed')
})

test('a response without the per-platform layer is still split by each item platform', () => {
  const flat = { available: true, source: 'multiple', modelCount: 3, models: [...claudeModels, ...geminiModels] }
  assert.deepEqual(tabModels(flat, 'gemini').map((item) => item.model), ['gemini-2.5-pro'])
  assert.deepEqual(tabModels(flat, 'all').length, 3)
  assert.deepEqual(modelTabCounts(flat), { all: 3, claude: 2, gemini: 1 })
  assert.equal(capabilityStatusFor(flat, 'claude')?.source, 'multiple')
})
