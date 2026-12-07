import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  CACHE_STRATEGY_LABELS,
  FALLBACK_CACHE_STRATEGY_CATALOG as builtin,
  NO_CACHE_WRITE_STRATEGY_DESCRIPTIONS,
  defaultStrategyForPlatform,
  platformIgnoredParameters,
  platformSupportsStrategy,
  platformWithoutCacheWrite,
  routeBindingSummary,
  strategiesForPlatform,
  strategyBindingError,
  strategyPlatforms,
} from '../src/features/cache-policies/platform-strategies.ts'
import type { CacheStrategyCatalog } from '../src/types/routes.ts'

const ALL = ['no_cache', 'current_high_cache', 'prefix_tool', 'stable_segment_cache', 'prefix_tool_plus', 'bounded_high_cache'] as const

/** 受限目录：Gemini 只绑定 no_cache 与 prefix_tool，默认 prefix_tool；Claude 绑定全部。 */
const restricted: CacheStrategyCatalog = {
  platforms: [
    { ...builtin.platforms[0] },
    {
      ...builtin.platforms[1],
      strategies: ['no_cache', 'prefix_tool'],
      defaultStrategy: 'prefix_tool',
      ignoredParameters: ['features.historySanitize', 'injections', 'cachePolicy.creationControl'],
    },
  ],
  strategies: builtin.strategies.map((entry) => ({
    type: entry.type,
    platforms: entry.type === 'no_cache' || entry.type === 'prefix_tool' ? ['claude', 'gemini'] : ['claude'],
  })),
}

test('内置兜底目录：两个平台按展示顺序绑定六种策略，只有 Gemini 没有缓存写', () => {
  assert.deepEqual(builtin.platforms.map((entry) => entry.platform), ['claude', 'gemini'])
  for (const entry of builtin.platforms) {
    assert.deepEqual(entry.strategies, ALL)
    assert.equal(entry.defaultStrategy, 'current_high_cache')
  }
  assert.deepEqual(builtin.strategies.map((entry) => entry.type), ALL)
  assert.equal(builtin.platforms[0].capabilities.cacheWrite, true)
  assert.deepEqual(builtin.platforms[1].capabilities, { cacheWrite: false, cacheWriteTtlSplit: false, explicitCacheMarker: false })
  assert.equal(platformWithoutCacheWrite(builtin, 'claude'), false)
  assert.equal(platformWithoutCacheWrite(builtin, 'gemini'), true)
})

test('策略可以绑定多个平台：策略 → 平台按目录给出', () => {
  for (const type of ALL) assert.deepEqual(strategyPlatforms(builtin, type), ['claude', 'gemini'])
  assert.deepEqual(strategyPlatforms(restricted, 'prefix_tool'), ['claude', 'gemini'])
  assert.deepEqual(strategyPlatforms(restricted, 'bounded_high_cache'), ['claude'])
})

test('路由只有一个平台：可选策略就是这个平台绑定的那些，保持目录顺序', () => {
  assert.deepEqual(strategiesForPlatform(restricted, 'claude'), ALL)
  assert.deepEqual(strategiesForPlatform(restricted, 'gemini'), ['no_cache', 'prefix_tool'])
  for (const platform of ['claude', 'gemini'] as const) {
    assert.deepEqual(strategiesForPlatform(builtin, platform), ALL)
  }
  assert.equal(platformSupportsStrategy(restricted, 'gemini', 'prefix_tool'), true)
  assert.equal(platformSupportsStrategy(restricted, 'gemini', 'bounded_high_cache'), false)
  assert.equal(platformSupportsStrategy(restricted, 'claude', 'bounded_high_cache'), true)
  // 目录里没有的平台按不支持处理，不会默认放行。
  const claudeOnly: CacheStrategyCatalog = { ...builtin, platforms: [builtin.platforms[0]] }
  assert.deepEqual(strategiesForPlatform(claudeOnly, 'gemini'), [])
  assert.equal(platformSupportsStrategy(claudeOnly, 'gemini', 'no_cache'), false)
})

test('策略没有绑定路由的平台时给出平台与可选策略，合法时不报错', () => {
  assert.equal(strategyBindingError(restricted, 'gemini', 'prefix_tool'), null)
  assert.equal(strategyBindingError(restricted, 'claude', 'bounded_high_cache'), null)
  const message = strategyBindingError(restricted, 'gemini', 'bounded_high_cache')
  assert.ok(message)
  assert.match(message, /上下限优先缓存/)
  assert.match(message, /没有绑定平台 Gemini/)
  assert.match(message, /可选：无缓存、前缀追踪/)
  assert.doesNotMatch(message, /平台 Claude/)
  for (const type of ALL) {
    for (const platform of ['claude', 'gemini'] as const) {
      assert.equal(strategyBindingError(builtin, platform, type), null, `${type} ${platform}`)
    }
  }
  const empty: CacheStrategyCatalog = {
    ...builtin,
    platforms: [builtin.platforms[0], { ...builtin.platforms[1], strategies: [], defaultStrategy: null }],
  }
  assert.match(strategyBindingError(empty, 'gemini', 'no_cache') ?? '', /Gemini 没有可选的策略/)
})

test('平台定下来后的默认策略落在该平台可选的策略里', () => {
  assert.equal(defaultStrategyForPlatform(builtin, 'claude'), 'current_high_cache')
  assert.equal(defaultStrategyForPlatform(builtin, 'gemini'), 'current_high_cache')
  assert.equal(defaultStrategyForPlatform(restricted, 'gemini'), 'prefix_tool')
  assert.equal(defaultStrategyForPlatform(restricted, 'claude'), 'current_high_cache')
  // 平台声明的默认策略不在它绑定的策略里时，落到第一个可选的。
  const mismatched: CacheStrategyCatalog = {
    ...restricted,
    platforms: [restricted.platforms[0], { ...restricted.platforms[1], defaultStrategy: 'bounded_high_cache' }],
  }
  assert.equal(defaultStrategyForPlatform(mismatched, 'gemini'), 'no_cache')
  const empty: CacheStrategyCatalog = {
    ...builtin,
    platforms: [builtin.platforms[0], { ...builtin.platforms[1], strategies: [], defaultStrategy: null }],
  }
  assert.equal(defaultStrategyForPlatform(empty, 'gemini'), null)
})

test('摘要按 平台 → 策略 给出，没有缓存写的平台带标注', () => {
  assert.equal(routeBindingSummary(builtin, 'gemini', 'prefix_tool'), 'Gemini → 前缀追踪（无缓存写）')
  assert.equal(routeBindingSummary(builtin, 'gemini', 'no_cache'), 'Gemini → 无缓存')
  assert.equal(routeBindingSummary(builtin, 'claude', 'prefix_tool'), 'Claude → 前缀追踪')
  assert.equal(routeBindingSummary(builtin, 'claude', 'current_high_cache'), 'Claude → 本地模拟缓存')
})

test('对平台不生效的路由参数取自后端目录，目录里没有的平台返回空', () => {
  assert.deepEqual(platformIgnoredParameters(restricted, 'gemini'), ['features.historySanitize', 'injections', 'cachePolicy.creationControl'])
  assert.deepEqual(platformIgnoredParameters(restricted, 'claude'), [])
  assert.deepEqual(platformIgnoredParameters({ ...builtin, platforms: [builtin.platforms[0]] }, 'gemini'), [])
})

test('每种策略都有名称和无缓存写语义的说明，说明里不再承诺写入', () => {
  for (const type of ALL) {
    assert.ok(CACHE_STRATEGY_LABELS[type])
    const description = NO_CACHE_WRITE_STRATEGY_DESCRIPTIONS[type]
    assert.ok(description)
    assert.doesNotMatch(description, /创建|写入频次|四类/)
    if (type !== 'no_cache' && type !== 'bounded_high_cache') assert.match(description, /没有缓存写入/)
  }
})
