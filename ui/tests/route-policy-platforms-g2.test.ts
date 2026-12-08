import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  ROUTE_POLICY_FORMAT,
  ROUTE_POLICY_VERSION,
  buildRoutePolicyFile,
  parseRoutePolicyImport,
  routeFromImportedPolicy,
} from '../src/features/cache-policies/route-policy-transfer.ts'
import { routePlatform } from '../src/features/routes/route-platforms.ts'
import type { Platform, RouteConfig } from '../src/types/routes.ts'

const route = (platform?: Platform): RouteConfig => ({
  id: 4, prefix: platform === 'gemini' ? '/gemini/cc' : '/claude/cc', name: 'test', enabled: true,
  cachePolicy: {}, features: {}, promptInjection: {},
  accountRule: { mode: 'allow_all', rules: [] },
  modelRule: { mode: 'allow_list', rules: ['shared-model'] },
  ...(platform === undefined ? {} : { platform }),
})
const file = (extra: Record<string, unknown> = {}) => ({
  format: ROUTE_POLICY_FORMAT, version: ROUTE_POLICY_VERSION, cachePolicy: {},
  modelRule: { mode: 'allow_list', rules: ['shared-model'] },
  ...extra,
})
const parse = (value: unknown) => {
  const result = parseRoutePolicyImport(JSON.stringify(value))
  if (!result.ok) assert.fail(result.error)
  return result
}

test('Claude 路由的策略文件不带任何平台字段，与单平台时期导出的文件同形', () => {
  for (const source of [route(), route('claude')]) {
    const exported = buildRoutePolicyFile(source)
    assert.equal(Object.hasOwn(exported, 'platform'), false)
    assert.equal(Object.hasOwn(exported, 'platforms'), false)
    const imported = parse(exported)
    assert.equal(Object.hasOwn(imported.policy, 'platform'), false)
    assert.deepEqual(imported.highlights, [])
    const created = routeFromImportedPolicy(imported.policy)
    assert.equal(Object.hasOwn(created, 'platform'), false)
    assert.equal(routePlatform(created), 'claude')
    assert.deepEqual(created.modelRule, { mode: 'allow_list', rules: ['shared-model'] })
  }
  // 单平台时期导出的文件（没有平台字段）按 Claude 导入。
  assert.equal(routePlatform(routeFromImportedPolicy(parse(file()).policy)), 'claude')
})

test('Gemini 路由的平台贯穿导出、导入、新建路由，不与输入共享引用', () => {
  const source = route('gemini')
  const exported = buildRoutePolicyFile(source)
  assert.equal(exported.platform, 'gemini')
  assert.equal(Object.hasOwn(exported, 'platforms'), false)
  source.modelRule.rules.push('mutated-source')
  assert.deepEqual(exported.modelRule.rules, ['shared-model'])
  const imported = parse(exported)
  assert.equal(imported.policy.platform, 'gemini')
  const created = routeFromImportedPolicy(imported.policy)
  assert.equal(created.platform, 'gemini')
  created.modelRule.rules.push('mutated-created')
  assert.deepEqual(imported.policy.modelRule.rules, ['shared-model'])
  // 显式写 claude 也接受，结果与不写相同。
  assert.equal(Object.hasOwn(parse(file({ platform: 'claude' })).policy, 'platform'), false)
})

test('platform 只接受 claude 或 gemini', () => {
  for (const platform of [null, '', 'Gemini', 'openai', 1, true, ['gemini'], { gemini: true }]) {
    const result = parseRoutePolicyImport(JSON.stringify(file({ platform })))
    assert.equal(result.ok, false, JSON.stringify(platform))
    if (!result.ok) assert.match(result.error, /platform 取值无效/)
  }
})

test('旧文件只开一个平台：绑定那个平台，该平台自己的模型规则替换通用规则', () => {
  const geminiOnly = parse(file({ platforms: {
    claude: { enabled: false, modelRule: null },
    gemini: { enabled: true, modelRule: { mode: 'deny_list', rules: ['gemini-denied'] } },
  } }))
  assert.equal(geminiOnly.policy.platform, 'gemini')
  assert.deepEqual(geminiOnly.policy.modelRule, { mode: 'deny_list', rules: ['gemini-denied'] })
  assert.deepEqual(geminiOnly.highlights, [])
  assert.equal(Object.hasOwn(geminiOnly.policy, 'platforms'), false)
  assert.equal(Object.hasOwn(routeFromImportedPolicy(geminiOnly.policy), 'platforms'), false)

  // Gemini 没有自己的规则（省略或 null）：沿用通用规则。
  for (const gemini of [{ enabled: true }, { enabled: true, modelRule: null }]) {
    const inherited = parse(file({ platforms: { claude: { enabled: false }, gemini } }))
    assert.equal(inherited.policy.platform, 'gemini')
    assert.deepEqual(inherited.policy.modelRule, { mode: 'allow_list', rules: ['shared-model'] })
  }
  // 空对象规则是显式的“全部允许”，与 null 继承不同。
  const replaced = parse(file({ platforms: { claude: { enabled: false }, gemini: { enabled: true, modelRule: {} } } }))
  assert.deepEqual(replaced.policy.modelRule, { mode: 'allow_all', rules: [] })

  // 只开 Claude（含缺省：Claude 开、Gemini 关）：按 Claude 导入；Claude 的平台规则同样替换通用规则。
  for (const platforms of [{}, { claude: {} }, { claude: {}, gemini: { modelRule: null } }, { gemini: { enabled: false } }]) {
    const claude = parse(file({ platforms }))
    assert.equal(Object.hasOwn(claude.policy, 'platform'), false, JSON.stringify(platforms))
    assert.deepEqual(claude.policy.modelRule, { mode: 'allow_list', rules: ['shared-model'] })
    assert.deepEqual(claude.highlights, [])
  }
  const claudeRule = parse(file({ platforms: { claude: { modelRule: { mode: 'allow_list', rules: [' claude-only ', ''] } } } }))
  assert.deepEqual(claudeRule.policy.modelRule, { mode: 'allow_list', rules: ['claude-only'] })
  // 没开的平台的规则不会被用上。
  const unused = parse(file({ platforms: { gemini: { enabled: false, modelRule: { mode: 'allow_list', rules: ['gemini-x'] } } } }))
  assert.deepEqual(unused.policy.modelRule, { mode: 'allow_list', rules: ['shared-model'] })
})

test('旧文件两个平台都开或都关：按 Claude 导入并提示，不会悄悄丢掉 Gemini', () => {
  const both = parse(file({ platforms: {
    claude: { enabled: true },
    gemini: { enabled: true, modelRule: { mode: 'allow_list', rules: ['gemini-x'] } },
  } }))
  assert.equal(Object.hasOwn(both.policy, 'platform'), false)
  assert.deepEqual(both.policy.modelRule, { mode: 'allow_list', rules: ['shared-model'] })
  assert.equal(both.highlights.length, 1)
  assert.match(both.highlights[0], /同时开了 Claude 和 Gemini 入口/)
  assert.match(both.highlights[0], /按 Claude 导入/)
  assert.match(both.highlights[0], /Gemini 的平台模型规则不会带过去/)
  const bothWithoutRule = parse(file({ platforms: { gemini: { enabled: true } } }))
  assert.equal(bothWithoutRule.highlights.length, 1)
  assert.doesNotMatch(bothWithoutRule.highlights[0], /平台模型规则/)

  const neither = parse(file({ platforms: { claude: { enabled: false } } }))
  assert.equal(Object.hasOwn(neither.policy, 'platform'), false)
  assert.equal(neither.highlights.length, 1)
  assert.match(neither.highlights[0], /两个平台入口都是关闭的/)
})

test('文件同时有 platform 和旧的 platforms 时以 platform 为准，并列出被忽略的旧字段', () => {
  const result = parse(file({
    platform: 'gemini',
    platforms: { claude: { enabled: true }, gemini: { enabled: false, modelRule: { mode: 'deny_list', rules: ['x'] } } },
  }))
  assert.equal(result.policy.platform, 'gemini')
  assert.deepEqual(result.policy.modelRule, { mode: 'allow_list', rules: ['shared-model'] })
  assert.deepEqual(result.highlights, [])
  assert.equal(result.ignored.some((item) => item.startsWith('platforms')), true)
})

test('旧的平台对象仍严格校验：拒绝未知平台、非法开关、非法规则和未知子字段', () => {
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
    const result = parseRoutePolicyImport(JSON.stringify(file({ platforms })))
    assert.equal(result.ok, false, JSON.stringify(platforms))
    if (!result.ok) assert.match(result.error, /platforms/)
  }
})
