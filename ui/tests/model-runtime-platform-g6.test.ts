import assert from 'node:assert/strict'
import { test } from 'node:test'
import { modelAdoptPayload, modelDeleteRequest, modelListedRequest, modelManualPayload, modelPlatformParams } from '../src/api/model-requests.ts'
import { buildManualPayload, emptyManualForm, formFromModel } from '../src/features/models/model-form.ts'
import { buildCapacityOverrides, capacityDraft } from '../src/features/runtime/runtime-platforms.ts'
import { runtimeTabParams } from '../src/features/runtime/runtime-tabs.ts'
import { configContainsRedacted, configPlatformCounts, parseConfigPackage } from '../src/api/config-package.ts'
import { accessRoutePrefix, clientAccessExamples } from '../src/features/security/client-access.ts'

test('模型读缺省全部，写请求显式固定平台且模型路径正确编码', () => {
  assert.equal(modelPlatformParams(), undefined)
  assert.deepEqual(modelPlatformParams('gemini'), { platform: 'gemini' })
  assert.deepEqual(modelDeleteRequest('models/a/b', 'gemini'), { url: '/model-capabilities/manual/models%2Fa%2Fb', params: { platform: 'gemini' } })
  assert.deepEqual(modelListedRequest('same', false, 'gemini'), { url: '/model-capabilities/same/listed', data: { listed: false }, params: { platform: 'gemini' } })
  assert.deepEqual(modelAdoptPayload(['same'], false, 'gemini'), { models: ['same'], listed: false, platform: 'gemini' })
  const payload = { model: 'same', supportedInputTypes: ['TEXT'], platform: 'claude' as const }
  assert.equal(modelManualPayload(payload, 'gemini').platform, 'gemini')
})

test('Gemini 手动模型不填假上限，模型 ID 仅精确归一，写价固定零', () => {
  const form = emptyManualForm('gemini')
  assert.equal(form.maxInputTokens, '')
  assert.equal(form.maxOutputTokens, '')
  assert.equal(form.supportsPromptCaching, false)
  assert.equal(form.supportedInputTypes.IMAGE, false)
  Object.assign(form, { model: ' Models/GEMINI-Custom ', includePricing: true, inputCostPerMillion: '2', outputCostPerMillion: '4', cacheCreationInputCostPerMillion: '999', cacheCreation1hInputCostPerMillion: '999' })
  const payload = buildManualPayload(form, 'gemini')
  assert.equal(payload.platform, 'gemini')
  assert.equal(payload.model, 'gemini-custom')
  assert.equal(payload.maxInputTokens, undefined)
  assert.equal(payload.pricing?.cacheCreationInputCostPerMillion, 0)
  assert.equal(payload.pricing?.cacheCreation1hInputCostPerMillion, 0)
  assert.equal(emptyManualForm('claude').maxInputTokens, '200000')
})

test('分档价格零值保留，可空回退；非法阈值、非有限、负价均拒绝', () => {
  const form = { ...emptyManualForm('gemini'), model: 'custom', includePricing: true, inputCostPerMillion: '0', outputCostPerMillion: '3', tierThresholdTokens: '200000', inputCostPerMillionAboveThreshold: '0' }
  const p = buildManualPayload(form, 'gemini').pricing!
  assert.equal(p.tierThresholdTokens, 200000)
  assert.equal(p.inputCostPerMillionAboveThreshold, 0)
  assert.equal(p.outputCostPerMillionAboveThreshold, undefined)
  assert.equal(p.cacheReadInputCostPerMillionAboveThreshold, undefined)
  for (const threshold of ['0', '-1', '1.5', 'Infinity', 'NaN', '']) assert.throws(() => buildManualPayload({ ...form, tierThresholdTokens: threshold }, 'gemini'))
  for (const price of ['-0.1', 'Infinity', 'NaN']) assert.throws(() => buildManualPayload({ ...form, outputCostPerMillionAboveThreshold: price }, 'gemini'))
  assert.throws(() => buildManualPayload({ ...form, maxInputTokens: '1.5' }, 'gemini'))
  const price = { inputCostPerToken: 0.000002, outputCostPerToken: 0.000004, cacheCreationInputTokenCost: 0, cacheCreation1hInputTokenCost: 0, cacheReadInputTokenCost: 0, tierThresholdTokens: 200000, inputCostPerTokenAboveThreshold: 0 }
  const edited = formFromModel('gemini', { platform: 'gemini', model: 'custom', listed: true, displayName: 'Custom', supportedInputTypes: ['TEXT'] }, price)
  assert.equal(edited.inputCostPerMillionAboveThreshold, '0')
  assert.equal(edited.tierThresholdTokens, '200000')
})

test('编辑已隐藏手动模型的价格和能力时保留 listed=false，新建仍默认列出', () => {
  for (const platform of ['claude', 'gemini'] as const) {
    const form = formFromModel(platform, { platform, model: 'hidden-model', listed: false, displayName: 'Hidden', supportedInputTypes: ['TEXT'] })
    form.displayName = 'Edited hidden model'
    form.includePricing = true
    form.inputCostPerMillion = '2'
    form.outputCostPerMillion = '4'
    const edited = JSON.parse(JSON.stringify(buildManualPayload(form, platform)))
    assert.equal(edited.listed, false)
    assert.equal(edited.displayName, 'Edited hidden model')
    assert.equal(edited.pricing.inputCostPerMillion, 2)
    assert.equal(buildManualPayload({ ...emptyManualForm(platform), model: 'new-model' }, platform).listed, true)
  }
})

test('平台容量清空继承、显式 0 保留、两平台隔离，页签切换保 query', () => {
  const initial = capacityDraft({ platforms: { claude: { globalMaxConcurrentRequests: 0 }, gemini: { maxQueuedRequests: null } } })
  assert.equal(initial.claude.globalMaxConcurrentRequests, '0')
  assert.equal(initial.gemini.maxQueuedRequests, '')
  initial.gemini.maxQueuedRequests = '0'
  assert.deepEqual(buildCapacityOverrides(initial), { claude: { globalMaxConcurrentRequests: 0 }, gemini: { maxQueuedRequests: 0 } })
  initial.claude.globalMaxConcurrentRequests = ''
  assert.deepEqual(buildCapacityOverrides(initial), { gemini: { maxQueuedRequests: 0 } })
  for (const value of ['-1', '1.5', '100001', 'Infinity']) assert.throws(() => buildCapacityOverrides({ ...initial, gemini: { ...initial.gemini, maxQueuedRequests: value } }))
  const params = new URLSearchParams('platform=gemini&tab=accounts&foo=keep')
  assert.equal(runtimeTabParams(params, 'models').toString(), 'platform=gemini&tab=models&foo=keep')
  assert.equal(params.get('tab'), 'accounts')
})

test('迁移按包内容分平台计数，v1 缺省 Claude，v2 缺省拒绝，脱敏仅预览', () => {
  const bundle = { formatVersion: 1, exportedAt: 'now', accounts: [{ platform: 'gemini' }, { apiKey: '<redacted>' }], modelPricing: [{ platform: 'gemini', model: 'same' }, { model: 'same' }], manualModels: [{ platform: 'claude' }], runtimeConfig: {}, routeScenarios: [], requestApiKeys: [] }
  const parsed = parseConfigPackage(bundle)
  assert.deepEqual(configPlatformCounts(parsed), { counts: { claude: { accounts: 1, modelPricing: 1, manualModels: 1 }, gemini: { accounts: 1, modelPricing: 1, manualModels: 0 } }, legacyDefaults: 2 })
  assert.equal(configContainsRedacted(parsed), true)
  assert.equal(configContainsRedacted({ field: 'redacted' }), false)
  assert.throws(() => parseConfigPackage({ ...bundle, formatVersion: 2 }))
  assert.throws(() => parseConfigPackage({ ...bundle, formatVersion: 3 }))
  assert.throws(() => parseConfigPackage({ ...bundle, accounts: [{ platform: 'other' }] }))
  assert.equal('platform' in bundle.accounts[1], false)
})

test('接入说明使用真实代理路由和本地 origin，两平台认证保独立', () => {
  // 路由列表还没读到：Claude 用内置的 /cc（地址 /claude/cc），Gemini 没有内置路由，给带占位符的地址。
  const value = clientAccessExamples('http://127.0.0.1:9023/')
  assert.equal(value.claude.env, 'ANTHROPIC_API_KEY=<请求 Key>\nANTHROPIC_BASE_URL=http://127.0.0.1:9023/claude/cc')
  assert.equal(value.claude.curl, "curl 'http://127.0.0.1:9023/claude/cc/v1/models' -H 'x-api-key: <请求 Key>'")
  assert.equal(value.gemini.curl, "curl 'http://127.0.0.1:9023/gemini/<路由名>/v1beta/models' -H 'x-goog-api-key: <请求 Key>'")
  assert.match(value.gemini.auth, /x-goog-api-key/)
  assert.match(value.gemini.auth, /\?key=/)
  assert.match(value.claude.auth, /Authorization: Bearer/)
})

test('接入说明按平台指向该平台的路由，地址以平台开头，不会把 Gemini 客户端指到 Claude 路由', () => {
  // 路由的平台由路由键决定：/claude 下的是 Claude 路由，/gemini 下的是 Gemini 路由。
  const routes = [
    { prefix: '/claude', enabled: true },
    { prefix: '/claude/cc', enabled: true },
    { prefix: '/gemini/zz', enabled: true, platform: 'gemini' as const },
    { prefix: '/gemini/aa', enabled: true },
    { prefix: '/gemini/off', enabled: false, platform: 'gemini' as const },
  ]
  assert.equal(accessRoutePrefix(routes, 'claude'), '/claude/cc')
  // 只在已启用的 Gemini 路由里选，按路由页的顺序取第一条。
  assert.equal(accessRoutePrefix(routes, 'gemini'), '/gemini/aa')
  assert.equal(accessRoutePrefix(routes.slice(0, 2), 'gemini'), null)
  // 有默认路由 /gemini 时它排在最前；Claude 的 /claude/cc 停用后示例退到默认路由 /claude。
  const withDefaults = [{ prefix: '/claude', enabled: true }, { prefix: '/claude/cc', enabled: false }, { prefix: '/gemini/aa', enabled: true }, { prefix: '/gemini', enabled: true }]
  assert.equal(accessRoutePrefix(withDefaults, 'gemini'), '/gemini')
  assert.equal(accessRoutePrefix(withDefaults, 'claude'), '/claude')
  // Gemini 也优先取名为 cc 的路由。
  assert.equal(accessRoutePrefix([...withDefaults, { prefix: '/gemini/cc', enabled: true }], 'gemini'), '/gemini/cc')
  assert.equal(accessRoutePrefix([{ prefix: '/claude/cc', enabled: false }], 'claude'), null)

  const value = clientAccessExamples('http://127.0.0.1:9023/', { claude: '/claude', gemini: '/gemini/aa' })
  assert.equal(value.claude.env, 'ANTHROPIC_API_KEY=<请求 Key>\nANTHROPIC_BASE_URL=http://127.0.0.1:9023/claude')
  assert.equal(value.claude.curl, "curl 'http://127.0.0.1:9023/claude/v1/models' -H 'x-api-key: <请求 Key>'")
  assert.equal(value.gemini.curl, "curl 'http://127.0.0.1:9023/gemini/aa/v1beta/models' -H 'x-goog-api-key: <请求 Key>'")
  assert.equal(value.gemini.generate, 'http://127.0.0.1:9023/gemini/aa/v1beta/models/<真实模型 ID>:generateContent')
  // 路由键就是地址：Claude 命名路由 /claude/{name}，Gemini 默认路由 /gemini。
  const custom = clientAccessExamples('http://h', { claude: '/claude/team', gemini: '/gemini' })
  assert.equal(custom.claude.env, 'ANTHROPIC_API_KEY=<请求 Key>\nANTHROPIC_BASE_URL=http://h/claude/team')
  assert.equal(custom.gemini.generate, 'http://h/gemini/v1beta/models/<真实模型 ID>:generateContent')
  const none = clientAccessExamples('http://h', { claude: null, gemini: null })
  assert.equal(none.claude.env, 'ANTHROPIC_API_KEY=<请求 Key>\nANTHROPIC_BASE_URL=http://h/claude/<路由名>')
  assert.match(none.gemini.curl, /http:\/\/h\/gemini\/<路由名>\/v1beta\/models/)
})
