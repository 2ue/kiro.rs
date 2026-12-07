import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  CACHE_STRATEGY_LABELS,
  FALLBACK_CACHE_STRATEGY_CATALOG as builtin,
  NO_CACHE_WRITE_STRATEGY_DESCRIPTIONS,
  bindRouteToPlatform,
  boundWithoutCacheWrite,
  defaultStrategyForPlatforms,
  platformsWithoutCacheWrite,
  routeBindingSummary,
  routeBoundPlatforms,
  strategiesForPlatforms,
  strategyBindingError,
  strategyPlatforms,
  unsupportedPlatforms,
} from '../src/features/cache-policies/platform-strategies.ts'
import type { CacheStrategyCatalog, RouteConfig } from '../src/types/routes.ts'

const ALL = ['no_cache', 'current_high_cache', 'prefix_tool', 'stable_segment_cache', 'prefix_tool_plus', 'bounded_high_cache'] as const

/** 受限目录：Gemini 只绑定 no_cache 与 prefix_tool，默认 prefix_tool；Claude 绑定全部。 */
const restricted: CacheStrategyCatalog = {
  platforms: [
    { ...builtin.platforms[0] },
    { ...builtin.platforms[1], strategies: ['no_cache', 'prefix_tool'], defaultStrategy: 'prefix_tool' },
  ],
  strategies: builtin.strategies.map((entry) => ({
    type: entry.type,
    platforms: entry.type === 'no_cache' || entry.type === 'prefix_tool' ? ['claude', 'gemini'] : ['claude'],
  })),
}

const route = (platforms?: RouteConfig['platforms']): RouteConfig => ({
  id: 1, prefix: '/dfcache/x', name: 'x', enabled: true,
  cachePolicy: {}, features: {}, promptInjection: {},
  accountRule: { mode: 'allow_all', rules: [] },
  modelRule: { mode: 'allow_all', rules: [] },
  ...(platforms === undefined ? {} : { platforms }),
})

test('内置兜底目录：两个平台按展示顺序绑定六种策略，只有 Gemini 没有缓存写', () => {
  assert.deepEqual(builtin.platforms.map((entry) => entry.platform), ['claude', 'gemini'])
  for (const entry of builtin.platforms) {
    assert.deepEqual(entry.strategies, ALL)
    assert.equal(entry.defaultStrategy, 'current_high_cache')
  }
  assert.deepEqual(builtin.strategies.map((entry) => entry.type), ALL)
  for (const type of ALL) assert.deepEqual(strategyPlatforms(builtin, type), ['claude', 'gemini'])
  assert.equal(builtin.platforms[0].capabilities.cacheWrite, true)
  assert.deepEqual(builtin.platforms[1].capabilities, { cacheWrite: false, cacheWriteTtlSplit: false, explicitCacheMarker: false })
  assert.deepEqual(platformsWithoutCacheWrite(builtin, ['claude', 'gemini']), ['gemini'])
})

test('路由绑定的平台只看平台入口开关，缺省 Claude 开 Gemini 关，不看路由总开关', () => {
  assert.deepEqual(routeBoundPlatforms(route()), ['claude'])
  assert.deepEqual(routeBoundPlatforms(route({ gemini: { enabled: true } })), ['claude', 'gemini'])
  assert.deepEqual(routeBoundPlatforms(route({ claude: { enabled: false }, gemini: { enabled: true } })), ['gemini'])
  assert.deepEqual(routeBoundPlatforms(route({ claude: { enabled: false } })), [])
  assert.deepEqual(routeBoundPlatforms({ ...route({ claude: { enabled: false }, gemini: { enabled: true } }), enabled: false }), ['gemini'])
})

test('策略按平台筛选：取绑定平台的交集并保持目录顺序，没绑平台时不设限', () => {
  assert.deepEqual(strategiesForPlatforms(restricted, ['claude']), ALL)
  assert.deepEqual(strategiesForPlatforms(restricted, ['gemini']), ['no_cache', 'prefix_tool'])
  assert.deepEqual(strategiesForPlatforms(restricted, ['claude', 'gemini']), ['no_cache', 'prefix_tool'])
  assert.deepEqual(strategiesForPlatforms(restricted, []), ALL)
  for (const platforms of [['claude'], ['gemini'], ['claude', 'gemini']] as const) {
    assert.deepEqual(strategiesForPlatforms(builtin, [...platforms]), ALL)
  }
  // 目录里没有的平台按不支持处理，不会默认放行。
  const claudeOnly: CacheStrategyCatalog = { ...builtin, platforms: [builtin.platforms[0]] }
  assert.deepEqual(strategiesForPlatforms(claudeOnly, ['gemini']), [])
})

test('策略没有绑定路由的某个平台时给出平台与可选策略，合法时不报错', () => {
  assert.deepEqual(unsupportedPlatforms(restricted, ['claude', 'gemini'], 'bounded_high_cache'), ['gemini'])
  assert.deepEqual(unsupportedPlatforms(restricted, ['claude', 'gemini'], 'prefix_tool'), [])
  assert.equal(strategyBindingError(restricted, ['gemini'], 'prefix_tool'), null)
  assert.equal(strategyBindingError(restricted, ['claude'], 'bounded_high_cache'), null)
  assert.equal(strategyBindingError(restricted, [], 'bounded_high_cache'), null)
  const message = strategyBindingError(restricted, ['claude', 'gemini'], 'bounded_high_cache')
  assert.ok(message)
  assert.match(message, /上下限优先缓存/)
  assert.match(message, /没有绑定平台 Gemini/)
  assert.match(message, /可选：无缓存、前缀追踪/)
  assert.doesNotMatch(message, /平台 Claude/)
  for (const type of ALL) {
    for (const platforms of [['claude'], ['gemini'], ['claude', 'gemini'], []] as const) {
      assert.equal(strategyBindingError(builtin, [...platforms], type), null, `${type} ${platforms}`)
    }
  }
})

test('平台定下来后的默认策略落在该平台可选的策略里', () => {
  assert.equal(defaultStrategyForPlatforms(builtin, ['claude']), 'current_high_cache')
  assert.equal(defaultStrategyForPlatforms(builtin, ['gemini']), 'current_high_cache')
  assert.equal(defaultStrategyForPlatforms(restricted, ['gemini']), 'prefix_tool')
  // Claude 的默认策略 Gemini 没有绑定，落到两边都能选的那个。
  assert.equal(defaultStrategyForPlatforms(restricted, ['claude', 'gemini']), 'prefix_tool')
  assert.equal(defaultStrategyForPlatforms(restricted, []), 'current_high_cache')
  const empty: CacheStrategyCatalog = {
    ...builtin,
    platforms: [builtin.platforms[0], { ...builtin.platforms[1], strategies: [], defaultStrategy: null }],
  }
  assert.equal(defaultStrategyForPlatforms(empty, ['gemini']), null)
})

test('绑定到单个平台：只开该平台入口，保留平台模型规则，不改动输入', () => {
  const source = route({ claude: { enabled: true }, gemini: { enabled: false, modelRule: { mode: 'allow_list', rules: ['gemini-2.5-pro'] } } })
  const snapshot = structuredClone(source)
  const gemini = bindRouteToPlatform(source, 'gemini')
  assert.deepEqual(routeBoundPlatforms(gemini), ['gemini'])
  assert.deepEqual(gemini.platforms, {
    claude: { enabled: false },
    gemini: { enabled: true, modelRule: { mode: 'allow_list', rules: ['gemini-2.5-pro'] } },
  })
  assert.deepEqual(source, snapshot)
  assert.deepEqual(routeBoundPlatforms(bindRouteToPlatform(route(), 'gemini')), ['gemini'])
  assert.deepEqual(routeBoundPlatforms(bindRouteToPlatform(gemini, 'claude')), ['claude'])
})

test('无缓存写只在绑定的平台全都没有缓存写时成立，摘要按 平台 → 策略 给出', () => {
  assert.equal(boundWithoutCacheWrite(builtin, ['gemini']), true)
  assert.equal(boundWithoutCacheWrite(builtin, ['claude']), false)
  assert.equal(boundWithoutCacheWrite(builtin, ['claude', 'gemini']), false)
  assert.equal(boundWithoutCacheWrite(builtin, []), false)
  assert.equal(routeBindingSummary(builtin, ['gemini'], 'prefix_tool'), 'Gemini → 前缀追踪（无缓存写）')
  assert.equal(routeBindingSummary(builtin, ['gemini'], 'no_cache'), 'Gemini → 无缓存')
  assert.equal(routeBindingSummary(builtin, ['claude'], 'prefix_tool'), 'Claude → 前缀追踪')
  assert.equal(routeBindingSummary(builtin, ['claude', 'gemini'], 'current_high_cache'), 'Claude、Gemini → 本地模拟缓存')
  assert.equal(routeBindingSummary(builtin, [], 'current_high_cache'), '没有打开平台入口')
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
