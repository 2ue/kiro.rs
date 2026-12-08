import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  normalizeRoutePrefix, displayRoutePrefix, sortRoutes, routeEditorPath, ruleSummary,
  displayRouteRule, displayUsageRoute, internalRoutePath, platformForRoutePrefix, publicEndpointPath, publicRoutePrefix,
  routeCustomName, routeNameError, routeNameFromPrefix, routePrefixForEndpoint, routePrefixForPlatform, usageRouteKey,
} from '../src/features/routes/route-utils.ts'
test('前缀归一化、根入口与显示排序', () => {
  for (const prefix of ['', '/', ' /v1/// ']) assert.equal(normalizeRoutePrefix(prefix), '')
  assert.equal(normalizeRoutePrefix(' team/// '), '/team')
  // 展示用的是对外地址：Claude 默认路由是 /claude。
  assert.equal(displayRoutePrefix(''), '/claude')
  assert.equal(routeEditorPath(3), '/routes/3')
  assert.deepEqual(sortRoutes(['/z','/ha','','/a','/na','/cc'].map(prefix=>({prefix}))).map(r=>r.prefix), ['', '/cc', '/ha', '/na', '/a', '/z'])
  // 内置路由在前，其余按地址排：Claude 的自定义路由、Gemini 默认路由、Gemini 命名路由。
  assert.deepEqual(
    sortRoutes(['/gemini/b', '/dfcache/z', '/gemini', '/cc', '/gemini/a', '', '/dfcache/a'].map(prefix=>({prefix}))).map(r=>r.prefix),
    ['', '/cc', '/dfcache/a', '/dfcache/z', '/gemini', '/gemini/a', '/gemini/b'],
  )
})
test('地址一律以平台开头：路由键与对外前缀一一对应', () => {
  const pairs: Array<[string, string, 'claude' | 'gemini', string]> = [
    ['', '/claude', 'claude', ''],
    ['/cc', '/claude/cc', 'claude', 'cc'],
    ['/ha', '/claude/ha', 'claude', 'ha'],
    ['/na', '/claude/na', 'claude', 'na'],
    ['/dfcache/team', '/claude/team', 'claude', 'team'],
    ['/dfcache/gemini', '/claude/gemini', 'claude', 'gemini'],
    ['/gemini', '/gemini', 'gemini', ''],
    ['/gemini/cc', '/gemini/cc', 'gemini', 'cc'],
    ['/gemini/team-a', '/gemini/team-a', 'gemini', 'team-a'],
  ]
  for (const [key, address, platform, name] of pairs) {
    assert.equal(publicRoutePrefix(key), address, key)
    assert.equal(displayRoutePrefix(key), address, key)
    assert.equal(platformForRoutePrefix(key), platform, key)
    assert.equal(routeNameFromPrefix(key), name, key)
    // 平台 + 路由名能换回同一个路由键，对外路径也能换回内部路径。
    assert.equal(routePrefixForPlatform(platform, name), key, key)
    assert.equal(internalRoutePath(`${address}/v1/models`), `${key}/v1/models`, address)
  }
  assert.equal(publicRoutePrefix('/'), '/claude')
  assert.equal(platformForRoutePrefix('/geminix'), 'claude')
  assert.equal(platformForRoutePrefix('/gemini-team'), 'claude')
})
test('对外路径换算成内部路径；没有平台前缀的不认', () => {
  for (const [address, internal] of [
    ['/claude/v1/messages', '/v1/messages'],
    ['/claude/api/hello', '/api/hello'],
    ['/claude/cc/v1/messages', '/cc/v1/messages'],
    ['/claude/team/v1/messages', '/dfcache/team/v1/messages'],
    ['/claude/v1beta/models/x:generateContent', '/v1beta/models/x:generateContent'],
    ['/claude', '/'],
    ['/claude/team', '/dfcache/team'],
    ['/gemini/v1beta/models', '/gemini/v1beta/models'],
    ['/gemini/team/v1/models', '/gemini/team/v1/models'],
    ['/gemini', '/gemini'],
  ]) assert.equal(internalRoutePath(address), internal, address)
  for (const path of ['/v1/messages', '/cc/v1/messages', '/dfcache/team/v1/messages', '/claudex/v1/messages', '/geminix/v1/models', '/', '', 'count_tokens']) {
    assert.equal(internalRoutePath(path), null, path)
  }
})
test('新建路由：平台 + 路由名生成路由键，接口路径用到的名字与非法名字被拒绝', () => {
  assert.equal(routePrefixForPlatform('claude', 'team-a'), '/dfcache/team-a')
  assert.equal(routePrefixForPlatform('claude', ' /Team.B_1/ '), '/dfcache/team.b_1')
  assert.equal(routePrefixForPlatform('gemini', 'team-a'), '/gemini/team-a')
  // 空名字是平台的默认路由；Claude 的内置名字落在内置路由上（已存在，页面会提示重复）。
  assert.equal(routePrefixForPlatform('claude', ''), '')
  assert.equal(routePrefixForPlatform('gemini', ''), '/gemini')
  assert.equal(routePrefixForPlatform('claude', 'cc'), '/cc')
  assert.equal(routePrefixForPlatform('gemini', 'cc'), '/gemini/cc')
  // /claude/v1/...、/claude/api/...、/gemini/v1beta/... 是默认路由的接口路径，这些段不能当路由名。
  for (const name of ['v1', 'v1beta', 'api']) {
    assert.equal(routePrefixForPlatform('claude', name), null, name)
    assert.match(routeNameError('claude', name) ?? '', /接口路径/)
  }
  for (const name of ['v1', 'v1beta']) assert.equal(routePrefixForPlatform('gemini', name), null, name)
  assert.equal(routePrefixForPlatform('gemini', 'api'), '/gemini/api')
  for (const bad of ['a/b', 'has space', 'x'.repeat(65), '中文']) {
    assert.equal(routePrefixForPlatform('claude', bad), null, bad)
    assert.equal(routePrefixForPlatform('gemini', bad), null, bad)
    assert.notEqual(routeNameError('gemini', bad), null, bad)
  }
  assert.equal(routeNameError('claude', ''), null)
  assert.equal(routeNameError('gemini', 'team-a'), null)
})
test('用量：路由键不变，展示换成地址；入口路径同理', () => {
  assert.equal(usageRouteKey(''), '/')
  assert.equal(usageRouteKey('/cc/'), '/cc')
  assert.equal(usageRouteKey('/gemini/team'), '/gemini/team')
  assert.equal(displayUsageRoute('/'), '/claude')
  assert.equal(displayUsageRoute('/cc'), '/claude/cc')
  assert.equal(displayUsageRoute('/dfcache/team'), '/claude/team')
  assert.equal(displayUsageRoute('/gemini'), '/gemini')
  assert.equal(displayUsageRoute('unknown'), 'unknown')
  // 与后端同一口径：取最后一个 /v1/ 或 /v1beta/ 之前的部分。
  for (const [endpoint, route] of [
    ['/v1/messages', '/'],
    ['/cc/v1/messages/count_tokens', '/cc'],
    ['/dfcache/v1/v1/messages', '/dfcache/v1'],
    ['/v1beta/models/x:generateContent', '/'],
    ['/gemini/v1beta/models/{model}:generateContent', '/gemini'],
    ['/gemini/team/v1beta/models/{model}:streamGenerateContent', '/gemini/team'],
    ['/gemini/team/v1/models', '/gemini/team'],
    ['/cc/v1beta', '/cc'],
    ['/healthz', '/healthz'],
    ['', 'unknown'],
    ['unknown', 'unknown'],
  ]) assert.equal(routePrefixForEndpoint(endpoint), route, endpoint)
  for (const [endpoint, shown] of [
    ['/v1/messages', '/claude/v1/messages'],
    ['/cc/v1/messages/count_tokens', '/claude/cc/v1/messages/count_tokens'],
    ['/dfcache/team/v1/messages', '/claude/team/v1/messages'],
    ['/gemini/team/v1beta/models/{model}:generateContent', '/gemini/team/v1beta/models/{model}:generateContent'],
    // 已经是对外地址的不再换算；推不出路由的原样显示。
    ['/claude/cc/v1/messages', '/claude/cc/v1/messages'],
    ['/healthz', '/healthz'],
    ['unknown', 'unknown'],
    ['', ''],
  ]) assert.equal(publicEndpointPath(endpoint), shown, endpoint)
  assert.equal(publicEndpointPath(null), '')
})
test('规则里的路由键与通配符、路由名称的展示', () => {
  assert.equal(displayRouteRule('*'), '*')
  assert.equal(displayRouteRule('/'), '/claude')
  assert.equal(displayRouteRule('/cc'), '/claude/cc')
  assert.equal(displayRouteRule('/gemini/team'), '/gemini/team')
  // 名称没填、或者只是照抄了路由键 / 地址：按未命名处理。
  for (const [prefix, name] of [['/cc', '/cc'], ['/cc', '/claude/cc'], ['', ''], ['', '/'], ['', '/claude'], ['/dfcache/team', ' /dfcache/team '], ['/gemini/team', '/gemini/team']]) {
    assert.equal(routeCustomName({ prefix, name }), '', `${prefix} ${name}`)
  }
  assert.equal(routeCustomName({ prefix: '/cc', name: ' Claude Code ' }), 'Claude Code')
  assert.equal(routeCustomName({ prefix: '/cc', name: null }), '')
})
test('账号规则三态的空列表有明确文案', () => {
  assert.equal(ruleSummary('allow_all', []), '全部')
  assert.equal(ruleSummary('allow_list', []), '不允许任何项')
  assert.equal(ruleSummary('deny_list', []), '全部')
})
import {
  CUSTOM_ROUTE_PREFIX,
  customRouteName,
  isBuiltinRoute,
  normalizeCustomRoutePrefix,
  routeBaseUrl,
  routeClaudeCodeEnv,
} from '../src/features/routes/route-utils.ts'

test('Claude 自定义路由的路由键只接受 /dfcache/{name}，任意根级前缀被拒绝', () => {
  assert.equal(CUSTOM_ROUTE_PREFIX, '/dfcache/')
  assert.equal(normalizeCustomRoutePrefix('team-a'), '/dfcache/team-a')
  assert.equal(normalizeCustomRoutePrefix(' /dfcache/Team.B_1/ '), '/dfcache/team.b_1')
  for (const bad of ['', '/', 'a/b', 'has space', 'x'.repeat(65), '/dfcache/', 'dfcache']) {
    assert.equal(normalizeCustomRoutePrefix(bad), null, JSON.stringify(bad))
  }
  // 任何名字都只会落在 /dfcache/ 下，所以 /api、/ui 这类输入不会变成根级入口。
  assert.equal(normalizeCustomRoutePrefix('/api'), '/dfcache/api')
  assert.equal(normalizeCustomRoutePrefix('/ui'), '/dfcache/ui')
  assert.equal(customRouteName('/dfcache/team'), 'team')
  assert.equal(customRouteName('/cc'), null)
  for (const builtin of ['', '/v1', '/cc', '/ha', '/na']) assert.equal(isBuiltinRoute(builtin), true)
  assert.equal(isBuiltinRoute('/dfcache/team'), false)
})

test('接入地址：base 是路由的对外前缀，平台开头', () => {
  const origin = 'https://proxy.example.com/'
  assert.equal(routeBaseUrl('', origin), 'https://proxy.example.com/claude')
  assert.equal(routeBaseUrl('/cc', origin), 'https://proxy.example.com/claude/cc')
  assert.equal(routeBaseUrl('/dfcache/team', origin), 'https://proxy.example.com/claude/team')
  assert.equal(routeBaseUrl('/gemini', origin), 'https://proxy.example.com/gemini')
  assert.equal(routeBaseUrl('/gemini/team', origin), 'https://proxy.example.com/gemini/team')
  assert.match(routeClaudeCodeEnv('/cc', origin), /^ANTHROPIC_BASE_URL=https:\/\/proxy\.example\.com\/claude\/cc\n/)
})
