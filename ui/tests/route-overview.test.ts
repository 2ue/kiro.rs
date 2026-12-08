// Run with: node --test ui/tests/*.test.ts   (Node 22.18+ strips the TypeScript types natively)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  buildRouteOverviewRows,
  routeInsights,
  routeLabelResolver,
  routeUsageKey,
} from '../src/features/overview/route-overview.ts'

const route = (id: number, prefix: string, name: string, enabled = true) => ({
  id,
  prefix,
  name,
  enabled,
  cachePolicy: {},
  features: {},
  promptInjection: {},
  accountRule: { mode: 'allow_all' as const, rules: [] },
  modelRule: { mode: 'allow_all' as const, rules: [] },
})

const usage = (
  routeKey: string,
  values: { requests: number; errors?: number; billable?: number; uncached?: number; cacheRead?: number },
) => ({
  route: routeKey,
  endpoints: [`${routeKey}/v1/messages`],
  metrics: {
    requests: values.requests,
    successRequests: values.requests - (values.errors ?? 0),
    errorRequests: values.errors ?? 0,
    errorRate: values.requests > 0 ? (values.errors ?? 0) / values.requests : 0,
    inputTokens: 0,
    uncachedInputTokens: values.uncached ?? 0,
    outputTokens: 0,
    cacheReadInputTokens: values.cacheRead ?? 0,
    cacheCreationInputTokens: 0,
    estimatedCostUsd: 0,
    originalCostUsd: 0,
    pricedRequests: values.requests,
    unpricedRequests: 0,
    averageDurationMs: 0,
  },
  rawCostUsd: 0,
  shapedCostUsd: 0,
  upliftedCostUsd: 0,
  reportedCostUsd: 0,
  billableCostUsd: values.billable ?? 0,
  profitUsd: 0,
  costFloorDeltaUsd: 0,
  costFloorAppliedRequests: 0,
  accountCostUsd: 0,
})

test('用量里的路由键就是归一化的路由键，与后端口径一致', () => {
  assert.equal(routeUsageKey('/claude'), '/claude')
  assert.equal(routeUsageKey('claude/cc/'), '/claude/cc')
  assert.equal(routeUsageKey('/claude/team-a'), '/claude/team-a')
  assert.equal(routeUsageKey('/gemini/'), '/gemini')
})

test('路由表行：已配置路由（含无流量）+ 配置里已删除但仍有流量的前缀，有流量的按可计费排前', () => {
  const configs = [route(1, '/claude', 'default'), route(2, '/claude/cc', '/claude/cc'), route(3, '/claude/ha', '/claude/ha', false), route(4, '/claude/team', 'team')]
  const rows = buildRouteOverviewRows(
    configs,
    [
      usage('/claude/cc', { requests: 10, billable: 1 }),
      usage('/claude', { requests: 5, billable: 3 }),
      usage('/claude/gone', { requests: 2, billable: 0.5 }),
      usage('unknown', { requests: 1 }),
    ],
    [{ route: '/claude/cc', samples: 10, p50DurationMs: 100, p95DurationMs: 200, p99DurationMs: 300, firstTokenSamples: 0 }],
  )
  assert.deepEqual(rows.map((row) => [row.key, row.status]), [
    ['/claude', 'enabled'],
    ['/claude/cc', 'enabled'],
    ['/claude/gone', 'deleted'],
    ['unknown', 'unknown'],
    // 无流量的已配置路由按路由页顺序：内置在前，停用的也列出来。
    ['/claude/ha', 'disabled'],
    ['/claude/team', 'enabled'],
  ])
  assert.equal(rows.find((row) => row.key === '/claude/cc')?.latency?.p95DurationMs, 200)
  assert.equal(rows.find((row) => row.key === '/claude/gone')?.route, undefined)
  assert.equal(rows.find((row) => row.key === '/claude')?.name, 'default')
})

test('统计卡只看有流量的路由：可计费最高、命中率最低、错误率最高', () => {
  const configs = [route(1, '/claude', 'default'), route(2, '/claude/cc', '/claude/cc'), route(3, '/claude/ha', '/claude/ha', false)]
  const rows = buildRouteOverviewRows(configs, [
    usage('/claude', { requests: 10, billable: 3, uncached: 100, cacheRead: 900 }),
    usage('/claude/cc', { requests: 4, errors: 2, billable: 1, uncached: 600, cacheRead: 400 }),
    usage('/claude/gone', { requests: 1, billable: 0.2 }),
  ])
  const insights = routeInsights(rows)
  assert.equal(insights.activeRoutes, 3)
  assert.equal(insights.enabledRoutes, 2)
  assert.equal(insights.configuredRoutes, 3)
  assert.equal(insights.unconfiguredActiveRoutes, 1)
  assert.equal(insights.topBillable?.key, '/claude')
  assert.equal(insights.lowestHitRate?.row.key, '/claude/cc')
  assert.equal(insights.lowestHitRate?.rate, 0.4)
  assert.equal(insights.highestErrorRate?.row.key, '/claude/cc')
  assert.equal(insights.highestErrorRate?.rate, 0.5)

  // 没有错误、没有输入、没有可计费时不硬凑一个路由出来。
  const quiet = routeInsights(buildRouteOverviewRows(configs, [usage('/claude', { requests: 3 })]))
  assert.equal(quiet.highestErrorRate, undefined)
  assert.equal(quiet.lowestHitRate, undefined)
  assert.equal(quiet.topBillable, undefined)
})

test('路由显示名：名称与地址不同写成"名称 地址"，找不到配置时用地址；地址以平台开头', () => {
  // 入参是用量里的路由键（"/claude"、"/claude/cc"、"/gemini/team"），也就是地址。
  const labelOf = routeLabelResolver([
    route(1, '/claude', 'default'), route(2, '/claude/cc', '/claude/cc'), route(3, '/claude/team', ' '),
    route(4, '/gemini', '/gemini'), route(5, '/gemini/team', 'G 团队'), route(6, '/claude/ha', '/claude/ha'),
  ])
  assert.equal(labelOf('/claude'), 'default /claude')
  // 没有平台前缀的历史入口（迁移前的用量）按原样显示，不会对到现在的路由上。
  assert.equal(labelOf('/'), '/')
  assert.equal(labelOf('/cc'), '/cc')
  // 名称只是照抄路由键时按未命名处理，只写地址。
  assert.equal(labelOf('/claude/cc'), '/claude/cc')
  assert.equal(labelOf('/claude/ha'), '/claude/ha')
  assert.equal(labelOf('/claude/team'), '/claude/team')
  assert.equal(labelOf('/claude/gone'), '/claude/gone')
  assert.equal(labelOf('/gemini'), '/gemini')
  assert.equal(labelOf('/gemini/team'), 'G 团队 /gemini/team')
  assert.equal(labelOf('/gemini/gone'), '/gemini/gone')
  assert.equal(labelOf('unknown'), '未识别入口')
})

test('路由配置没加载成功时，配置里找不到的前缀不判成已删除', () => {
  const rows = buildRouteOverviewRows(
    [],
    [usage('/claude/cc', { requests: 3 }), usage('unknown', { requests: 1 })],
    [],
    false,
  )
  assert.deepEqual(rows.map((row) => [row.key, row.status]), [
    ['/claude/cc', 'unverified'],
    ['unknown', 'unknown'],
  ])
  const insights = routeInsights(rows)
  assert.equal(insights.unconfiguredActiveRoutes, 0)
  // 加载成功后同一前缀才是已删除。
  assert.equal(routeInsights(buildRouteOverviewRows([], [usage('/claude/cc', { requests: 3 })])).unconfiguredActiveRoutes, 1)
})

test('命中率最低排除缓存策略为“无缓存”的路由，并记下排除了几个', () => {
  const noCache = { ...route(2, '/claude/cc', '/claude/cc'), cachePolicy: { cacheType: 'no_cache' as const } }
  const configs = [route(1, '/claude', 'default'), noCache, route(3, '/claude/ha', '/claude/ha')]
  const rows = buildRouteOverviewRows(configs, [
    usage('/claude', { requests: 10, uncached: 100, cacheRead: 900 }),
    usage('/claude/cc', { requests: 10, uncached: 1000, cacheRead: 0 }),
    usage('/claude/ha', { requests: 10, uncached: 500, cacheRead: 500 }),
  ])
  const insights = routeInsights(rows)
  assert.equal(insights.lowestHitRate?.row.key, '/claude/ha')
  assert.equal(insights.lowestHitRate?.rate, 0.5)
  assert.equal(insights.noCacheExcluded, 1)

  // 只剩无缓存路由有流量时没有可比较的路由。
  const only = routeInsights(buildRouteOverviewRows([noCache], [usage('/claude/cc', { requests: 2, uncached: 10 })]))
  assert.equal(only.lowestHitRate, undefined)
  assert.equal(only.noCacheExcluded, 1)
})
