import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  ROUTE_POLICY_FORMAT,
  ROUTE_POLICY_VERSION,
  buildRoutePolicyFile,
  parseRoutePolicyImport,
  resolveRoutePlatform,
  routeFromImportedPolicy,
} from '../src/features/cache-policies/route-policy-transfer.ts'
import type { RouteConfig, RoutePlatforms } from '../src/types/routes.ts'

const route = (platforms?: RoutePlatforms): RouteConfig => ({
  id: 4, prefix: '/cc', name: 'test', enabled: true,
  cachePolicy: {}, features: {}, promptInjection: {},
  accountRule: { mode: 'allow_all', rules: [] },
  modelRule: { mode: 'allow_list', rules: ['shared-model'] },
  ...(platforms === undefined ? {} : { platforms }),
})
const file = (platforms?: unknown) => ({
  format: ROUTE_POLICY_FORMAT, version: ROUTE_POLICY_VERSION, cachePolicy: {},
  modelRule: { mode: 'allow_list', rules: ['shared-model'] },
  ...(platforms === undefined ? {} : { platforms }),
})
const parse = (value: unknown) => {
  const result = parseRoutePolicyImport(JSON.stringify(value))
  if (!result.ok) assert.fail(result.error)
  return result
}

test('G2旧策略不新增platforms字段，生效默认Claude开Gemini关', () => {
  const exported = buildRoutePolicyFile(route())
  assert.equal(Object.hasOwn(exported, 'platforms'), false)
  const imported = parse(exported)
  assert.equal(Object.hasOwn(imported.policy, 'platforms'), false)
  assert.equal(Object.hasOwn(routeFromImportedPolicy(imported.policy), 'platforms'), false)
  assert.deepEqual(resolveRoutePlatform(imported.policy, 'claude'), {
    enabled: true, modelRule: { mode: 'allow_list', rules: ['shared-model'] },
  })
  assert.deepEqual(resolveRoutePlatform(imported.policy, 'gemini'), {
    enabled: false, modelRule: { mode: 'allow_list', rules: ['shared-model'] },
  })
})

test('G2显式双平台开关与规则贯穿导出导入新路由，不与输入共享引用', () => {
  const source = route({
    claude: { enabled: false, modelRule: null },
    gemini: { enabled: true, modelRule: { mode: 'deny_list', rules: ['gemini-denied'] } },
  })
  const expected = structuredClone(source.platforms)
  const exported = buildRoutePolicyFile(source)
  assert.deepEqual(exported.platforms, expected)
  source.platforms!.gemini!.modelRule!.rules.push('mutated-source')
  assert.deepEqual(exported.platforms, expected)
  const imported = parse(exported)
  const created = routeFromImportedPolicy(imported.policy)
  assert.deepEqual(created.platforms, expected)
  assert.deepEqual(resolveRoutePlatform(imported.policy, 'claude'), {
    enabled: false, modelRule: { mode: 'allow_list', rules: ['shared-model'] },
  })
  assert.deepEqual(resolveRoutePlatform(imported.policy, 'gemini'), {
    enabled: true, modelRule: { mode: 'deny_list', rules: ['gemini-denied'] },
  })
  created.platforms!.gemini!.modelRule!.rules.push('mutated-created')
  assert.deepEqual(imported.policy.platforms, expected)
})

test('G2空平台对象保留，子enabled省略取平台默认，null规则继承', () => {
  const imported = parse(file({ claude: {}, gemini: { modelRule: null } }))
  assert.deepEqual(imported.policy.platforms, { claude: {}, gemini: { modelRule: null } })
  assert.equal(resolveRoutePlatform(imported.policy, 'claude').enabled, true)
  assert.equal(resolveRoutePlatform(imported.policy, 'gemini').enabled, false)
  assert.deepEqual(resolveRoutePlatform(imported.policy, 'gemini').modelRule, imported.policy.modelRule)
  assert.deepEqual(routeFromImportedPolicy(parse(file({})).policy).platforms, {})
})

test('G2空modelRule对象显式替换为全部允许，与null继承分离', () => {
  const inherited = parse(file({ gemini: { modelRule: null } }))
  const replaced = parse(file({ gemini: { modelRule: {} } }))
  assert.deepEqual(resolveRoutePlatform(inherited.policy, 'gemini').modelRule, { mode: 'allow_list', rules: ['shared-model'] })
  assert.deepEqual(resolveRoutePlatform(replaced.policy, 'gemini').modelRule, { mode: 'allow_all', rules: [] })
  assert.deepEqual(parse(file({ gemini: { modelRule: { mode: 'allow_list', rules: [' models/X ', ''] } } })).policy.platforms,
    { gemini: { modelRule: { mode: 'allow_list', rules: ['models/X'] } } })
})

test('G2平台对象严格拒绝未知平台、非法开关、非法规则和未知子字段', () => {
  const invalid = [
    null, [], 'gemini', { openai: {} }, { Gemini: {} },
    { gemini: null }, { claude: [] }, { gemini: true },
    { gemini: { enabled: null } }, { gemini: { enabled: 1 } }, { gemini: { enabled: 'true' } },
    { gemini: { modelRule: [] } }, { gemini: { modelRule: false } },
    { gemini: { modelRule: { mode: null } } }, { gemini: { modelRule: { mode: 'unknown' } } },
    { gemini: { modelRule: { rules: null } } }, { gemini: { modelRule: { rules: [1] } } },
    { gemini: { modelRule: { rules: 'all' } } }, { gemini: { modelRule: { list: [] } } },
    { gemini: { extra: true } },
  ]
  for (const platforms of invalid) {
    const result = parseRoutePolicyImport(JSON.stringify(file(platforms)))
    assert.equal(result.ok, false, JSON.stringify(platforms))
    if (!result.ok) assert.match(result.error, /platforms/)
  }
})
