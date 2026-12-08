import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  BUILTIN_ROUTE_PREFIXES, RESERVED_ROUTE_NAMES,
  normalizeRoutePrefix, displayRoutePrefix, sortRoutes, routeEditorPath, ruleSummary,
  accountAllowsRoute, displayRouteRule, isBuiltinRoute, platformForRoutePrefix, routeBaseUrl, routeClaudeCodeEnv,
  routeCustomName, routeNameError, routeNameFromPrefix, routePrefixForEndpoint, routePrefixForPlatform,
} from '../src/features/routes/route-utils.ts'

test('前缀归一化与显示排序', () => {
  for (const prefix of ['', '/', ' /// ']) assert.equal(normalizeRoutePrefix(prefix), '')
  assert.equal(normalizeRoutePrefix(' claude/team/// '), '/claude/team')
  assert.equal(normalizeRoutePrefix('/claude/'), '/claude')
  // 没有根入口的别名：/v1 只是一个（无效的）前缀，不会变成空串。
  assert.equal(normalizeRoutePrefix(' /v1/// '), '/v1')
  // 展示用的就是路由键。
  assert.equal(displayRoutePrefix('/claude'), '/claude')
  assert.equal(displayRoutePrefix(' claude/cc/ '), '/claude/cc')
  assert.equal(routeEditorPath(3), '/routes/3')
  // 内置路由在前，其余按路由键排：Claude 的命名路由、Gemini 默认路由、Gemini 命名路由。
  assert.deepEqual(
    sortRoutes(['/gemini/b', '/claude/z', '/claude/ha', '/gemini', '/claude/cc', '/claude/na', '/gemini/a', '/claude', '/claude/a'].map(prefix=>({prefix}))).map(r=>r.prefix),
    ['/claude', '/claude/cc', '/claude/ha', '/claude/na', '/claude/a', '/claude/z', '/gemini', '/gemini/a', '/gemini/b'],
  )
})

test('路由键就是地址：平台、路由名与路由键一一对应', () => {
  const routes: Array<[string, 'claude' | 'gemini', string]> = [
    ['/claude', 'claude', ''],
    ['/claude/cc', 'claude', 'cc'],
    ['/claude/ha', 'claude', 'ha'],
    ['/claude/na', 'claude', 'na'],
    ['/claude/team', 'claude', 'team'],
    ['/claude/gemini', 'claude', 'gemini'],
    ['/gemini', 'gemini', ''],
    ['/gemini/cc', 'gemini', 'cc'],
    ['/gemini/team-a', 'gemini', 'team-a'],
    ['/gemini/claude', 'gemini', 'claude'],
  ]
  for (const [key, platform, name] of routes) {
    assert.equal(displayRoutePrefix(key), key, key)
    assert.equal(platformForRoutePrefix(key), platform, key)
    assert.equal(platformForRoutePrefix(`${key}/v1/models`), platform, key)
    assert.equal(routeNameFromPrefix(key), name, key)
    // 平台 + 路由名能换回同一个路由键。
    assert.equal(routePrefixForPlatform(platform, name), key, key)
  }
  // 不以平台开头的写法（升级前的路由键、只是长得像平台的第一段）不属于任何平台。
  for (const key of ['', '/', '/cc', '/dfcache/team', '/v1/messages', '/geminix', '/gemini-team', '/claudex/cc', '/Claude/cc']) {
    assert.equal(platformForRoutePrefix(key), null, key)
  }
  assert.deepEqual([...BUILTIN_ROUTE_PREFIXES], ['/claude', '/claude/cc', '/claude/ha', '/claude/na'])
  for (const builtin of BUILTIN_ROUTE_PREFIXES) assert.equal(isBuiltinRoute(builtin), true)
  assert.equal(isBuiltinRoute(' claude/cc/ '), true)
  for (const other of ['/claude/team', '/gemini', '/gemini/cc', '', '/cc', '/v1']) assert.equal(isBuiltinRoute(other), false, other)
})

test('新建路由：平台 + 路由名生成路由键，接口路径用到的名字与非法名字被拒绝', () => {
  assert.equal(routePrefixForPlatform('claude', 'team-a'), '/claude/team-a')
  assert.equal(routePrefixForPlatform('claude', ' /Team.B_1/ '), '/claude/team.b_1')
  assert.equal(routePrefixForPlatform('gemini', 'team-a'), '/gemini/team-a')
  // 空名字是平台的默认路由；Claude 的内置名字落在内置路由上（已存在，页面会提示重复）。
  assert.equal(routePrefixForPlatform('claude', ''), '/claude')
  assert.equal(routePrefixForPlatform('gemini', ''), '/gemini')
  assert.equal(routePrefixForPlatform('claude', 'cc'), '/claude/cc')
  assert.equal(routePrefixForPlatform('gemini', 'cc'), '/gemini/cc')
  // /claude/v1/...、/claude/api/...、/gemini/v1beta/... 是默认路由的接口路径，这些段在两个平台都不能当路由名。
  assert.deepEqual([...RESERVED_ROUTE_NAMES], ['v1', 'v1beta', 'api'])
  for (const name of RESERVED_ROUTE_NAMES) {
    assert.equal(routePrefixForPlatform('claude', name), null, name)
    assert.equal(routePrefixForPlatform('gemini', name), null, name)
    assert.match(routeNameError(name) ?? '', /接口路径/)
    assert.match(routeNameError(name.toUpperCase()) ?? '', /接口路径/)
  }
  for (const bad of ['a/b', 'has space', 'x'.repeat(65), '中文', '..']) {
    assert.equal(routePrefixForPlatform('claude', bad), null, bad)
    assert.equal(routePrefixForPlatform('gemini', bad), null, bad)
    assert.notEqual(routeNameError(bad), null, bad)
  }
  assert.equal(routeNameError(''), null)
  assert.equal(routeNameError('team-a'), null)
  assert.equal(routeNameError('v1x'), null)
})

test('用量：从入口路径推出路由键，与后端同一口径', () => {
  // 取最后一个 /v1/ 或 /v1beta/ 之前的部分。
  for (const [endpoint, route] of [
    ['/claude/v1/messages', '/claude'],
    ['/claude/cc/v1/messages/count_tokens', '/claude/cc'],
    ['/claude/team/v1/messages', '/claude/team'],
    ['/gemini/v1beta/models/{model}:generateContent', '/gemini'],
    ['/gemini/team/v1beta/models/{model}:streamGenerateContent', '/gemini/team'],
    ['/gemini/team/v1/models', '/gemini/team'],
    ['/claude/cc/v1beta', '/claude/cc'],
    // 没有平台前缀的历史记录（迁移前的入口）：按原样推，版本段之前为空时是 "/"。
    ['/v1/messages', '/'],
    ['/v1beta/models/x:generateContent', '/'],
    ['/cc/v1/messages', '/cc'],
    ['/dfcache/team/v1/messages', '/dfcache/team'],
    ['/healthz', '/healthz'],
    ['', 'unknown'],
    ['unknown', 'unknown'],
  ]) assert.equal(routePrefixForEndpoint(endpoint), route, endpoint)
  assert.equal(routePrefixForEndpoint(null), 'unknown')
})

test('规则里的路由键与通配符、路由名称的展示', () => {
  assert.equal(displayRouteRule('*'), '*')
  assert.equal(displayRouteRule(' * '), '*')
  assert.equal(displayRouteRule('/claude'), '/claude')
  assert.equal(displayRouteRule(' claude/cc/ '), '/claude/cc')
  assert.equal(displayRouteRule('/gemini/team'), '/gemini/team')
  // 名称没填、或者只是照抄了路由键：按未命名处理。
  for (const [prefix, name] of [['/claude/cc', '/claude/cc'], ['/claude', '/claude'], ['/claude', ''], ['/claude/team', ' /claude/team '], ['/gemini/team', '/gemini/team']]) {
    assert.equal(routeCustomName({ prefix, name }), '', `${prefix} ${name}`)
  }
  assert.equal(routeCustomName({ prefix: '/claude/cc', name: ' Claude Code ' }), 'Claude Code')
  assert.equal(routeCustomName({ prefix: '/claude/cc', name: null }), '')
  // 别的路由的键不算“照抄”。
  assert.equal(routeCustomName({ prefix: '/claude/cc', name: '/claude' }), '/claude')
})

test('账号规则三态的空列表有明确文案', () => {
  assert.equal(ruleSummary('allow_all', []), '全部')
  assert.equal(ruleSummary('allow_list', []), '不允许任何项')
  assert.equal(ruleSummary('deny_list', []), '全部')
})

test('账号路由规则按路由键精确匹配：默认路由的规则不连带匹配同平台的其它路由', () => {
  const allow = (routeRules: string[]) => ({ routeMode: 'allow_list' as const, routeRules })
  assert.equal(accountAllowsRoute(allow(['/claude']), '/claude'), true)
  assert.equal(accountAllowsRoute(allow(['/claude']), '/claude/cc'), false)
  assert.equal(accountAllowsRoute(allow(['/claude/cc']), '/claude/cc'), true)
  assert.equal(accountAllowsRoute(allow(['/claude/cc']), '/gemini/cc'), false)
  assert.equal(accountAllowsRoute(allow(['claude/cc/']), '/claude/cc'), true)
  assert.equal(accountAllowsRoute(allow(['*']), '/gemini/team'), true)
  assert.equal(accountAllowsRoute(allow([]), '/claude'), false)
  assert.equal(accountAllowsRoute({ routeMode: 'deny_list', routeRules: ['/claude'] }, '/claude'), false)
  assert.equal(accountAllowsRoute({ routeMode: 'deny_list', routeRules: ['/claude'] }, '/claude/cc'), true)
  assert.equal(accountAllowsRoute({ routeMode: 'allow_all', routeRules: ['/claude'] }, '/gemini'), true)
})

test('接入地址：base 就是路由键，平台开头', () => {
  const origin = 'https://proxy.example.com/'
  assert.equal(routeBaseUrl('/claude', origin), 'https://proxy.example.com/claude')
  assert.equal(routeBaseUrl('/claude/cc', origin), 'https://proxy.example.com/claude/cc')
  assert.equal(routeBaseUrl('/claude/team', origin), 'https://proxy.example.com/claude/team')
  assert.equal(routeBaseUrl('/gemini', origin), 'https://proxy.example.com/gemini')
  assert.equal(routeBaseUrl('/gemini/team', origin), 'https://proxy.example.com/gemini/team')
  assert.match(routeClaudeCodeEnv('/claude/cc', origin), /^ANTHROPIC_BASE_URL=https:\/\/proxy\.example\.com\/claude\/cc\n/)
})
