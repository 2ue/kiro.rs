import assert from 'node:assert/strict'
import test from 'node:test'
import { emptyRuntimeConfig } from '../src/lib/runtime-config-defaults.ts'
import {
  aliyunBaseUrlProblem, aliyunEndpoint, aliyunRegions, aliyunServices, changeAliyunDestination, changeAliyunRegion,
  changeDestination, changeProvider, changeStageAudience, channelConnectionProblem, channelProblem, channelProviderPatch, feeGroups, feeProblem,
  feeSummary, fullRule, importedRules, keywordGroups, localPreviewConfig, mergeRules,
  moderationStages, moveItem, newStage, nextEnabledStage, protectionSettings, qwenActions,
  relocateModerationChannel, removeModerationStage, replaceStages, screeningProblem, screeningSummary, stageAudience,
  ruleProblem, stageSummary, stageTrigger, validAliyunRegion,
} from '../src/lib/screening-settings.ts'
import type { ModerationChannel, RequestScreeningConfig } from '../src/types/api.ts'

const defaults = emptyRuntimeConfig.requestScreening.thirdPartyModeration
const channel: ModerationChannel = {
  id: 'test', name: '测试渠道', weight: 1, config: { ...defaults, enabled: true, apiKeyConfigured: true },
}
const current: RequestScreeningConfig = {
  rules: [], thirdPartyModeration: defaults,
  globalPolicy: { enabled: true, localPoolEnabled: true, externalPoolEnabled: false, riskFallbackEnabled: true },
}

test('local rule validation can be disabled without disabling channel review', () => {
  assert.equal(emptyRuntimeConfig.requestScreening.localRulesEnabled, true)
  assert.equal(screeningSummary(current).localRulesEnabled, true)
  const disabled = { ...current, localRulesEnabled: false }
  assert.equal(screeningSummary(disabled).localRulesEnabled, false)
  assert.match(screeningProblem(disabled)!.message, /本地规则校验已关闭/)
  const withChannel = replaceStages(disabled, [newStage(channel)])
  assert.equal(screeningProblem(withChannel), undefined)
  assert.equal(screeningSummary(withChannel).localRulesEnabled, false)
  assert.deepEqual(localPreviewConfig(withChannel), { globalPolicy: current.globalPolicy, schemaVersion: undefined, rules: [] })
})

test('legacy service migrates on edit and removing the last channel cannot reactivate it', () => {
  assert.deepEqual(moderationStages(current), [])
  const existing = { ...current, thirdPartyModeration: channel.config }
  const stages = moderationStages(existing)
  assert.equal(stages[0].channels[0].id, 'legacy')
  assert.equal(stages[0].channels[0].config.apiKeyConfigured, true)
  assert.equal(stages[0].onFailure, 'reject')
  assert.equal(existing.moderationStages, undefined)
  const migrated = replaceStages(existing, stages)
  assert.equal(migrated.thirdPartyModeration.enabled, false)
  assert.equal(migrated.thirdPartyModeration.clearApiKey, true)
  assert.equal(migrated.thirdPartyModeration.clearAliyunAccessKey, true)
  assert.equal(screeningProblem(migrated), undefined)
  const empty = replaceStages(migrated, [])
  assert.deepEqual(moderationStages(empty), [])
  assert.equal(empty.thirdPartyModeration.enabled, false)
  assert.equal(existing.thirdPartyModeration.enabled, true)
  const disabled = { ...defaults, timeoutMs: 9000 }
  assert.equal(moderationStages({ ...current, thirdPartyModeration: disabled })[0].channels[0].config.timeoutMs, 9000)
})

test('保存校验定位到对应渠道的连接页或阶段判定表单', () => {
  const check = (patch: Partial<ModerationChannel['config']>) => {
    const edited = { ...channel, config: { ...channel.config, ...patch } }
    const problem = screeningProblem(replaceStages(current, [newStage(edited)]))
    assert.equal(problem?.channel, channel.id)
    return problem?.panel
  }
  assert.equal(check({ baseUrl: 'invalid-url' }), 'channels')
  assert.equal(check({ apiKeyConfigured: false }), 'channels')
  assert.equal(check({ model: '' }), 'channels')
  assert.equal(check({ scopes: [] }), 'moderation')
  assert.equal(check({ blockThresholdPercent: 0 }), 'moderation')
  assert.equal(check({ timeoutMs: 0 }), 'moderation')
  assert.equal(check({ maxInputChars: 16 * 1024 * 1024 + 1 }), 'moderation')
})

test('new stages review all requests by default and keep sampling separate from suspicious review', () => {
  const first = newStage(channel)
  const second = newStage({ ...channel, id: 'second' })
  assert.equal(stageAudience(second), 'all')
  assert.equal(second.onFailure, 'reject')
  assert.equal(screeningProblem(replaceStages(current, [first, second])), undefined)
  assert.equal(stageSummary({ ...first, onFailure: undefined }), stageSummary(first))
  for (const [choice, percent, suspicious] of [
    ['all', 100, false], ['suspicious', 0, true], ['sample', 5, false], ['mixed', 5, true],
  ] as const) {
    const patch = changeStageAudience(second, choice)
    assert.equal(patch.samplePercent, percent)
    assert.equal(patch.includeSuspicious, suspicious)
    assert.equal(stageAudience({ ...second, ...patch }), choice)
  }
  const sample = { ...second, samplePercent: 23 }
  assert.deepEqual(changeStageAudience(sample, 'mixed'), { samplePercent: 23, includeSuspicious: true })
  const incomplete = { ...second, samplePercent: NaN, includeSuspicious: true }
  assert.equal(stageAudience(incomplete), 'mixed')
  assert.match(screeningProblem(replaceStages(current, [incomplete]))!.message, /抽检比例/)
})

test('old Qwen thresholds infer the three actions until edited, including the 50% boundary', () => {
  const config = changeProvider(channel.config, 'qwen3_guard')
  const legacy = moderationStages({ ...current, thirdPartyModeration: config })[0].channels[0]
  assert.deepEqual(qwenActions(legacy), { safe: 'pass', controversial: 'observe', unsafe: 'block' })
  assert.equal(legacy.qwenActions, undefined)
  const low = { ...legacy, config: { ...config, blockThresholdPercent: 50 } }
  assert.equal(qwenActions(low).controversial, 'block')
  assert.equal(qwenActions({ ...legacy, config: { ...config, blockThresholdPercent: 51 } }).controversial, 'observe')
  assert.deepEqual(qwenActions({ ...low, config: { ...low.config, action: 'observe' } }),
    { safe: 'pass', controversial: 'observe', unsafe: 'observe' })
  const explicit = { ...low, qwenActions: { ...qwenActions(low), controversial: 'force_review' as const } }
  assert.match(stageSummary(newStage(explicit)), /争议强制复核 · 不安全拦截/)
  assert.match(stageSummary(newStage(explicit), true), /争议强制复核 · 不安全仅记录/)
})

test('provider changes clear incompatible actions and restore settings for the saved provider', () => {
  const saved = { ...channel, reviewThresholdPercent: 40 }
  const switched = { ...saved, ...channelProviderPatch(saved, changeProvider(saved.config, 'qwen3_guard')) }
  assert.equal(switched.reviewThresholdPercent, undefined)
  const qwen = { ...switched, qwenActions: qwenActions(switched) }
  const back = { ...qwen, ...channelProviderPatch(qwen, changeProvider(qwen.config, 'open_ai'), saved) }
  assert.equal(back.reviewThresholdPercent, 40)
  assert(!JSON.stringify(back).includes('qwenActions'))
  assert.equal(back.config.apiKeyConfigured, false)
  assert.match(channelProblem({ ...channel, qwenActions: qwen.qwenActions })!, /仅 Qwen3Guard/)
  const restored = channelProviderPatch(back, qwen.config, qwen)
  assert.equal(restored.qwenActions, qwen.qwenActions)
  assert.equal(restored.reviewThresholdPercent, undefined)
})

test('Safety Gateway channels need an address and allow an optional API key and model', () => {
  const safety = changeProvider(channel.config, 'safety_gateway')
  assert.equal(safety.provider, 'safety_gateway')
  assert.equal(safety.baseUrl, 'http://127.0.0.1:8082')
  assert.equal(safety.model, 'safety-gateway')
  assert.equal(safety.clearApiKey, true)
  assert.equal(channelProblem({ ...channel, config: safety }), undefined)
  assert.equal(channelProblem({ ...channel, config: { ...safety, model: '' } }), undefined)
  assert.equal(channelProblem({ ...channel, config: { ...safety, baseUrl: '' } }), '请填写正确的服务地址')
  assert.match(channelProblem({ ...channel, config: safety, reviewThresholdPercent: 50 })!, /复核阈值/)
  const qwen = { ...channel, config: changeProvider(channel.config, 'qwen3_guard'), qwenActions: qwenActions({ ...channel, config: channel.config }), reviewThresholdPercent: 40 }
  const switched = { ...qwen, ...channelProviderPatch(qwen, changeProvider(qwen.config, 'safety_gateway')) }
  assert.equal(switched.qwenActions, undefined)
  assert.equal(switched.reviewThresholdPercent, undefined)
  assert.equal(switched.config.apiKey, '')
})

test('each Qwen verdict can force the next enabled stage, even in global observe mode', () => {
  const qwen = { ...channel, config: changeProvider(channel.config, 'qwen3_guard') }
  const target = { ...newStage({ ...channel, id: 'target' }), samplePercent: 0, includeSuspicious: true }
  const disabled = newStage({ ...channel, id: 'disabled', config: { ...channel.config, enabled: false } })
  for (const verdict of ['safe', 'controversial', 'unsafe'] as const) {
    const source = { ...qwen, qwenActions: { ...qwenActions(qwen), [verdict]: 'force_review' } }
    const stage = newStage(source)
    const missing = screeningProblem(replaceStages({ ...current, observeOnly: true }, [stage, disabled]))
    assert.match(missing!.message, /强制复核/)
    assert.equal(missing!.channel, source.id)
    assert.equal(screeningProblem(replaceStages(current, [stage, disabled, target])), undefined)
    assert.match(screeningProblem(replaceStages(current, [target, stage]))!.message, /阶段 2 .*强制复核/)
    assert.equal(channelProblem({ ...source, config: { ...source.config, enabled: false } }, -1), undefined)
  }
  for (const bad of [{ safe: 'block' }, { controversial: 'pass' }, { unsafe: 'pass' }]) {
    const invalid = { ...qwenActions(qwen), ...bad } as ModerationChannel['qwenActions']
    assert.match(channelProblem({ ...qwen, qwenActions: invalid })!, /三级动作/)
  }
})

test('history boosts require valid windows, counts and higher rates and clear on full review', () => {
  const stage = newStage(channel)
  assert.equal(stage.historyReview, undefined)
  const history = { windowMinutes: 1, minRequests: 1, samplePercent: 1, includeUpstream: false }
  const suspicious = { ...stage, samplePercent: 0, includeSuspicious: true, historyReview: history }
  assert.equal(screeningProblem(replaceStages(current, [suspicious])), undefined)
  assert.match(stageSummary(suspicious), /可疑全检 · 历史风险 1%/)
  const max = { windowMinutes: 1440, minRequests: 100, samplePercent: 100, includeUpstream: true }
  const sampled = { ...stage, samplePercent: 99, historyReview: max }
  assert.equal(screeningProblem(replaceStages(current, [sampled])), undefined)
  assert.match(stageSummary(sampled), /抽检 99% · 历史风险 100%/)
  for (const bad of [{ windowMinutes: 0 }, { windowMinutes: 1441 }, { minRequests: 0 }, { minRequests: 101 },
    { minRequests: 1.5 }, { samplePercent: 99 }, { samplePercent: 101 }, { samplePercent: 10 }]) {
    const invalid = { ...sampled, historyReview: { ...max, ...bad } }
    assert.match(screeningProblem(replaceStages(current, [invalid]))!.message, /历史/)
  }
  assert.match(screeningProblem(replaceStages(current, [{ ...stage, historyReview: max }]))!.message, /全量/)
  const full = { ...sampled, ...changeStageAudience(sampled, 'all') }
  assert(!JSON.stringify(full).includes('historyReview'))
  assert.equal(screeningProblem(replaceStages(current, [full])), undefined)
  const mixed = { ...sampled, ...changeStageAudience(sampled, 'mixed') }
  assert.equal(mixed.historyReview, max)
})

test('reordering failover channels preserves channel identity, credentials and original order in saved config', () => {
  const backup = { ...channel, id: 'backup', config: { ...channel.config, apiKey: 'demo-draft' } }
  const stage = { ...newStage(channel), mode: 'failover' as const, channels: [channel, backup] }
  const channels = moveItem(stage.channels, 1, 0)
  assert.equal(channels[0], backup)
  assert.equal(channels[1], channel)
  assert.equal(stage.channels[0], channel)
  assert.deepEqual(moveItem(channels, 0, 1), stage.channels)
  assert.equal(stageSummary({ ...stage, channels }), '2 个渠道主备 · 全量')
  assert.equal(screeningProblem(replaceStages(current, [{ ...stage, channels }])), undefined)
})

test('moving channels between stages preserves their connection and decision settings', () => {
  const moving: ModerationChannel = {
    ...channel, id: 'moving', weight: 7, reviewThresholdPercent: 40,
    config: { ...channel.config, apiKey: 'draft-connection-key', scopes: ['system', 'current_user'], action: 'observe' },
  }
  const first = { ...newStage(channel), mode: 'weighted' as const, channels: [channel, moving] }
  const last = { ...newStage({ ...channel, id: 'last' }), onFailure: 'allow' as const }
  const original = [first, last]
  const forward = relocateModerationChannel(original, moving.id, 1)
  assert.deepEqual(forward[0].channels, [channel])
  assert.equal(forward[1].channels[1], moving)
  assert.equal(forward[1].channels[1].config.apiKey, 'draft-connection-key')
  assert.equal(forward[0].mode, 'weighted')
  assert.equal(forward[1].onFailure, 'allow')
  assert.deepEqual(original[0].channels, [channel, moving])
  const backward = relocateModerationChannel(forward, moving.id, 0)
  assert.equal(backward[0].channels[1], moving)
  assert.deepEqual(backward[1].channels, last.channels)
})

test('moving the only channel removes its source stage and keeps the selected destination', () => {
  const first = newStage({ ...channel, id: 'first' })
  const middle = { ...newStage({ ...channel, id: 'middle' }), mode: 'failover' as const }
  const last = newStage({ ...channel, id: 'last' })
  const original = [first, middle, last]
  const forward = relocateModerationChannel(original, 'first', 2)
  assert.equal(forward.length, 2)
  assert.equal(forward[0], middle)
  assert.deepEqual(forward[1].channels, [last.channels[0], first.channels[0]])
  const backward = relocateModerationChannel(original, 'last', 0)
  assert.equal(backward.length, 2)
  assert.deepEqual(backward[0].channels, [first.channels[0], last.channels[0]])
  assert.equal(backward[1], middle)
  assert.deepEqual(original, [first, middle, last])
})

test('moving channels to the same stage or an invalid destination leaves the stages unchanged', () => {
  const stages = [newStage(channel)]
  assert.equal(relocateModerationChannel(stages, channel.id, 0), stages)
  assert.equal(relocateModerationChannel(stages, 'missing', 0), stages)
  for (const invalid of [-1, 1, 0.5, NaN]) {
    assert.equal(relocateModerationChannel(stages, channel.id, invalid), stages)
  }
  assert.deepEqual(relocateModerationChannel([], channel.id, 0), [])
})

test('removing a stage keeps its complete channels in the adjacent stage', () => {
  const moving: ModerationChannel = {
    ...channel, id: 'moving', weight: 7, reviewThresholdPercent: 40,
    config: { ...channel.config, apiKey: 'draft-connection-key', scopes: ['system', 'current_user'], action: 'observe' },
  }
  const first = { ...newStage({ ...channel, id: 'first' }), mode: 'weighted' as const }
  const middle = { ...newStage(moving), samplePercent: 5, includeSuspicious: true }
  const last = { ...newStage({ ...channel, id: 'last' }), mode: 'failover' as const, onFailure: 'allow' as const }
  const original = [first, middle, last]
  const removeMiddle = removeModerationStage(original, 1)
  assert.equal(removeMiddle.length, 2)
  assert.equal(removeMiddle[0], first)
  assert.deepEqual(removeMiddle[1], { ...last, channels: [...last.channels, moving] })
  assert.equal(removeMiddle[1].channels[1], moving)
  assert.equal(removeMiddle[1].channels[1].config, moving.config)
  assert.equal(screeningProblem(replaceStages(current, removeMiddle)), undefined)
  const removeFirst = removeModerationStage(original, 0)
  assert.deepEqual(removeFirst[0], { ...middle, channels: [...middle.channels, ...first.channels] })
  assert.equal(removeFirst[1], last)
  const removeLast = removeModerationStage(original, 2)
  assert.equal(removeLast[0], first)
  assert.deepEqual(removeLast[1], { ...middle, channels: [...middle.channels, ...last.channels] })
  assert.equal(removeLast[1].channels[1], last.channels[0])
  assert.deepEqual(original, [first, middle, last])
})

test('removing the only stage or an invalid stage leaves the configuration unchanged', () => {
  const stages = [newStage(channel)]
  assert.equal(removeModerationStage(stages, 0), stages)
  const multiple = [...stages, newStage({ ...channel, id: 'second' })]
  for (const invalid of [-1, 2, 0.5, NaN]) {
    assert.equal(removeModerationStage(multiple, invalid), multiple)
  }
  const empty: typeof stages = []
  assert.equal(removeModerationStage(empty, 0), empty)
})

test('removing a later stage keeps forced review settings and requires a valid destination before saving', () => {
  const guarded: ModerationChannel = {
    ...channel, config: changeProvider(channel.config, 'qwen3_guard'),
    qwenActions: { safe: 'force_review', controversial: 'observe', unsafe: 'block' },
  }
  const destination = newStage({ ...channel, id: 'destination' })
  const stages = [newStage(guarded), destination]
  assert.equal(screeningProblem(replaceStages(current, stages)), undefined)
  const remaining = removeModerationStage(stages, 1)
  assert.equal(remaining[0].channels[0].qwenActions, guarded.qwenActions)
  assert.match(screeningProblem(replaceStages(current, remaining))!.message, /强制复核/)
})

test('a forced handoff needs a later enabled stage after toggling or reordering', () => {
  const source = { ...newStage(channel), onFailure: 'next_stage' as const }
  const disabled = newStage({ ...channel, id: 'skip', config: { ...channel.config, enabled: false } })
  const destination = { ...newStage({ ...channel, id: 'review' }), samplePercent: 0, includeSuspicious: true }
  const stages = [source, disabled, destination]
  assert.equal(nextEnabledStage(stages, 0), 2)
  assert.equal(screeningProblem(replaceStages(current, stages)), undefined)
  assert.match(stageSummary(source), /故障转下一阶段/)
  const reordered = moveItem(stages, 2, 0)
  assert.equal(nextEnabledStage(reordered, 1), -1)
  assert.match(screeningProblem(replaceStages(current, reordered))!.message, /阶段 2 .*故障转交/)
  assert.match(screeningProblem(replaceStages(current, [source, disabled]))!.message, /阶段 1 .*故障转交/)
  assert.equal(screeningProblem(replaceStages(current, [{ ...disabled, onFailure: 'next_stage' }])), undefined)
  for (const onFailure of ['allow', 'reject'] as const) {
    assert.equal(screeningProblem(replaceStages(current, [{ ...source, onFailure }])), undefined)
  }
})

test('credentials only follow the same provider and destination and never enter local previews or exports', () => {
  const draft = { ...channel.config, apiKey: 'demo-draft-key' }
  const moved = changeDestination(draft, 'https://other.invalid')
  assert.equal(moved.apiKeyConfigured, false)
  assert.equal(moved.clearApiKey, true)
  assert.equal(moved.apiKey, '')
  assert.equal(changeDestination(draft, draft.baseUrl + '/').apiKey, draft.apiKey)
  const qwen = changeProvider(draft, 'qwen3_guard')
  assert.equal(qwen.clearApiKey, true)
  assert.equal(qwen.apiKey, '')
  assert.equal(channelProblem({ ...channel, config: qwen }), undefined)
  const ali = changeProvider({ ...draft, aliyunAccessKeySecret: 'demo-aliyun-secret' }, 'aliyun_guardrails')
  assert.equal(ali.aliyunAccessKeySecret, '')
  assert.equal(ali.clearAliyunAccessKey, true)
  const config = { ...current, thirdPartyModeration: draft, moderationStages: [newStage({ ...channel, config: draft })] }
  assert.deepEqual(Object.keys(localPreviewConfig(config)).sort(), ['globalPolicy', 'rules', 'schemaVersion'])
  assert(!JSON.stringify(localPreviewConfig(config)).includes('demo-draft-key'))
})

test('Aliyun presets cover the reference regions and services and allow custom values', () => {
  assert.deepEqual(Object.keys(aliyunRegions), [
    'cn-beijing', 'cn-shanghai', 'cn-hangzhou', 'cn-shenzhen', 'cn-chengdu',
    'cn-hongkong', 'ap-southeast-1', 'eu-central-1', 'us-east-1',
  ])
  assert.deepEqual(Object.keys(aliyunServices), [
    'query_security_check_pro', 'query_security_check', 'query_security_check_cb', 'text_img_security_check',
  ])
  assert.equal(aliyunEndpoint('us-east-1'), 'https://green-cip.us-east-1.aliyuncs.com')
  assert.equal(aliyunEndpoint(' US-EAST-1 '), 'https://green-cip.us-east-1.aliyuncs.com')
  assert.equal(validAliyunRegion('us-east-1'), true)
  assert.equal(validAliyunRegion('us-west-1'), true)
  assert.equal(validAliyunRegion('us east 1'), false)
})

test('Aliyun connections accept presets, existing values and custom inputs and reject invalid endpoints', () => {
  const ali = {
    ...changeProvider(channel.config, 'aliyun_guardrails'),
    enabled: true, model: 'text_img_security_check', aliyunRegion: 'us-east-1', baseUrl: '',
    aliyunAccessKeyId: 'ExampleAccessId', aliyunAccessKeySecret: 'ExampleAccessSecret',
  }
  const check = (patch: Partial<typeof ali>) => channelConnectionProblem({ ...channel, config: { ...ali, ...patch } })
  assert.equal(check({}), undefined)
  assert.equal(check({ aliyunRegion: 'us-west-1', model: 'custom_guard_service', baseUrl: '' }), undefined)
  assert.equal(check({ baseUrl: 'https://green-cip-vpc.cn-hangzhou.aliyuncs.com', aliyunRegion: 'cn-hangzhou' }), undefined)
  assert.equal(check({ baseUrl: 'https://moderation-proxy.example.com', model: 'custom_service_v2' }), undefined)
  assert.equal(check({
    model: 'query_security_check_cb', aliyunRegion: 'us-east-1',
    baseUrl: 'https://green-cip.us-east-1.aliyuncs.com',
    aliyunAccessKeyId: undefined, aliyunAccessKeySecret: undefined,
    aliyunAccessKeyConfigured: true, aliyunAccessKeySecretConfigured: true,
  }), undefined)
  assert.match(check({ aliyunRegion: '' })!, /阿里云地域/)
  assert.match(check({ aliyunRegion: 'us east 1' })!, /阿里云地域/)
  assert.match(check({ baseUrl: 'http://green-cip.us-east-1.aliyuncs.com' })!, /HTTPS 根地址/)
  assert.match(check({ baseUrl: 'https://green-cip.us-east-1.aliyuncs.com/v1' })!, /HTTPS 根地址/)
  assert.match(check({ baseUrl: 'https://green-cip.us-east-1.aliyuncs.com:8443' })!, /HTTPS 根地址/)
  assert.match(check({ baseUrl: 'https://user:pass@green-cip.us-east-1.aliyuncs.com' })!, /服务地址/)
  assert.equal(aliyunBaseUrlProblem('https://green-cip.us-east-1.aliyuncs.com/'), undefined)
  assert.match(aliyunBaseUrlProblem('https://green-cip.us-east-1.aliyuncs.com/path')!, /HTTPS 根地址/)
})

test('Aliyun region presets update standard addresses and address changes require fresh credentials', () => {
  const saved = {
    ...changeProvider(channel.config, 'aliyun_guardrails'),
    enabled: true, model: 'query_security_check_cb', aliyunRegion: 'cn-shanghai',
    baseUrl: 'https://green-cip.cn-shanghai.aliyuncs.com',
    aliyunAccessKeyId: undefined, aliyunAccessKeySecret: undefined,
    aliyunAccessKeyConfigured: true, aliyunAccessKeySecretConfigured: true, clearAliyunAccessKey: false,
  }
  const moved = changeAliyunRegion(saved, 'us-east-1')
  assert.equal(moved.aliyunRegion, 'us-east-1')
  assert.equal(moved.baseUrl, 'https://green-cip.us-east-1.aliyuncs.com')
  assert.equal(moved.clearAliyunAccessKey, true)
  assert.equal(moved.aliyunAccessKeyConfigured, false)
  assert.equal(moved.aliyunAccessKeySecretConfigured, false)
  const derived = changeAliyunRegion({ ...saved, baseUrl: '' }, 'us-east-1')
  assert.equal(derived.aliyunRegion, 'us-east-1')
  assert.equal(derived.baseUrl, '')
  assert.equal(derived.aliyunAccessKeyConfigured, true)
  const custom = { ...saved, baseUrl: 'https://green-cip-vpc.cn-hangzhou.aliyuncs.com' }
  const customMoved = changeAliyunRegion(custom, 'us-east-1')
  assert.equal(customMoved.baseUrl, custom.baseUrl)
  assert.equal(customMoved.aliyunAccessKeyConfigured, true)
  const switched = changeAliyunDestination(saved, 'https://green-cip-vpc.us-east-1.aliyuncs.com')
  assert.equal(switched.clearAliyunAccessKey, true)
  assert.equal(switched.aliyunAccessKeyConfigured, false)
  assert.equal(switched.aliyunAccessKeySecretConfigured, false)
  assert.equal(switched.aliyunAccessKeyId, '')
  assert.equal(switched.aliyunAccessKeySecret, '')
  const same = changeAliyunDestination(saved, 'https://green-cip.cn-shanghai.aliyuncs.com/')
  assert.equal(same.aliyunAccessKeyConfigured, true)
  assert.equal(same.clearAliyunAccessKey, false)
})

test('stage summaries and validation distinguish suspicious escalation, sampling and weighted routing', () => {
  const stage = newStage(channel)
  assert.equal(stageSummary(stage), '测试渠道 · 全量')
  const suspicious = { ...newStage({ ...channel, id: 'review' }), samplePercent: 0, includeSuspicious: true }
  assert.equal(stageTrigger(suspicious), '仅可疑')
  assert.equal(stageTrigger({ ...suspicious, samplePercent: 5 }), '可疑 + 其余抽检 5%')
  const weighted = { ...stage, mode: 'weighted' as const, channels: [channel, { ...channel, id: 'second', weight: 3 }] }
  assert.equal(stageSummary(weighted), '2 个渠道分流 · 全量')
  assert.equal(screeningProblem(replaceStages(current, [suspicious, weighted])), undefined)
  assert.match(screeningProblem(replaceStages(current, [stage, weighted]))!.message, /重复/)
  assert.equal(screeningProblem(replaceStages(current, [{ ...stage, samplePercent: 0 }]))?.panel, 'moderation')
  assert.equal(screeningProblem(replaceStages(current, Array(9).fill(stage)))?.panel, 'moderation')
  assert.equal(screeningProblem(replaceStages(current, [{ ...stage, channels: Array(17).fill(channel) }]))?.panel, 'moderation')
  const bad = newStage({ ...channel, weight: 1001 })
  assert.equal(screeningProblem(replaceStages(current, [bad]))?.channel, channel.id)
  assert.equal(channelProblem({ ...channel, reviewThresholdPercent: 64 }), undefined)
  assert.match(channelProblem({ ...channel, reviewThresholdPercent: 65 })!, /复核阈值/)
  assert.match(channelProblem({ ...channel, config: changeProvider(channel.config, 'qwen3_guard'), reviewThresholdPercent: 10 })!, /复核阈值/)
})

test('the active pool determines both fallback directions and global observe-only wins', () => {
  assert.equal(screeningSummary(current).target, '外部池')
  assert.equal(screeningSummary(current).transfer, true)
  assert.equal(screeningSummary({ ...current, observeOnly: true }).transfer, false)
  const policy = { ...current.globalPolicy!, externalPoolEnabled: true }
  assert.equal(screeningSummary({ ...current, globalPolicy: policy }).target, null)
  assert.equal(screeningSummary({ ...current, globalPolicy: { ...policy, localPoolEnabled: false } }).target, '本地账号')
  assert.equal(screeningSummary({ ...current, globalPolicy: { ...policy, localPoolEnabled: false, externalPoolEnabled: false } }).missingPool, true)
})

test('fee presets preserve old defaults and show why a zero fee has no effect', () => {
  const fee = { ...protectionSettings().handlingFee, enabled: true, amountUsd: '0.25' }
  assert.deepEqual(fee.chargeableReasons, feeGroups.upstream)
  assert.deepEqual(feeGroups.all, [...feeGroups.upstream, ...feeGroups.screening, 'existing_session_hold'])
  assert.match(feeSummary({ ...fee, chargeableReasons: [] }), /未选计费原因/)
  assert.match(feeSummary({ ...fee, maxAddedOutputTokens: 0 }), /上限为 0/)
  assert.match(feeSummary({ ...fee, mode: 'output_tokens' }), /附加量为 0/)
  assert.equal(feeProblem({ ...fee, amountUsd: '0.00000001' }), undefined)
  assert.match(feeProblem({ ...fee, amountUsd: '1000.00000001' })!, /美元/)
})

test('replacing a rule clears old optional conditions and keeps unrelated rules', () => {
  const old = fullRule({ id: 'keep', name: '保留', keywordGroups: [['甲']] })
  const replace = fullRule({ id: 'update', name: '旧规则', requiredUserPatterns: ['原条件'], requiredUserRawFullMatch: true })
  const incoming = importedRules(JSON.stringify({ id: 'update', name: '新规则', keywordGroups: keywordGroups('甲 | 乙\n丙') }))
  const result = mergeRules([old, replace], incoming)
  assert.equal(result[0], old)
  assert.deepEqual(result[1].keywordGroups, [['甲', '乙'], ['丙']])
  assert.equal(result[1].requiredSequence, null)
  assert.deepEqual(result[1].requiredUserPatterns, [])
  assert.equal(result[1].requiredUserRawFullMatch, false)
  assert.equal(screeningProblem({ ...current, rules: result }), undefined)
  assert.throws(() => mergeRules([], [...incoming, ...incoming]), /重复/)
  assert.equal(screeningProblem({ ...current, rules: [fullRule({ id: 'draft' })] })?.rule, 'draft')
})

test('local screening rules have no configured rule, entry, or text capacity cap', () => {
  const largeRule = fullRule({
    id: 'r'.repeat(100),
    name: '规则'.repeat(200),
    keywordGroups: Array.from({ length: 17 }, () => Array(1025).fill('x')),
    patterns: Array(9).fill('x'),
    requiredUserPatterns: Array(5).fill('x'),
    exclusions: Array(65).fill('排除'),
    routes: Array(33).fill('/'),
    exemptKeyIds: Array(129).fill('key'),
  })
  assert.equal(ruleProblem(largeRule), undefined)
  const manyRules = Array.from({ length: 641 }, (_, index) => fullRule({
    id: 'rule-' + index,
    name: '规则 ' + index,
    enabled: true, action: 'block', matchType: 'regex', patterns: ['^sample-' + index + '$'],
  }))
  const rules = mergeRules(manyRules.slice(0, 68), importedRules(JSON.stringify(manyRules.slice(68))))
  assert.equal(rules.length, 641)
  assert.equal(screeningProblem({ ...current, rules }), undefined)
  assert.equal(localPreviewConfig(current, rules).rules[640].id, 'rule-640')
})

test('import preserves an indivisible fingerprint pair, group binding and transfer policy', () => {
  const entry = {
    id: 'pair', name: '双指纹', matchType: 'lanjie', action: 'block', transferOverride: false,
    scopes: ['system'], windowChars: 0, downstreamGroups: { partner: [5] },
    ignoreQuoted: false, ignoreNegated: false, ignoreDiscussion: false,
    lanjie: { unit: 'message', match: 'all', conditions: [], fingerprint_protocol: 'anthropic_messages',
      source_sha256: 'a'.repeat(64), require_current_user_sha256: 'b'.repeat(64) },
  }
  const [rule] = importedRules(JSON.stringify([entry]))
  assert.equal(ruleProblem(rule), undefined)
  assert.equal(rule.transferOverride, false)
  assert.deepEqual(rule.downstreamGroups, entry.downstreamGroups)
  assert.deepEqual(rule.lanjie, entry.lanjie)
  assert.equal(rule.action, 'block')
  assert.match(ruleProblem({ ...rule, requireEmptySystem: true })!, /双指纹/)
  assert.match(ruleProblem({ ...rule, downstreamGroups: { partner: [0] } })!, /下游分组/)
  assert.match(ruleProblem({ ...rule, plainUserExceptions: ['example'] })!, /单轮纯文本/)
  assert.match(ruleProblem({ ...rule, lanjie: { ...rule.lanjie!, source_sha256: '' } })!, /双指纹/)
  const [replacement] = importedRules(JSON.stringify({ id: 'pair', keywordGroups: [['x']] }))
  assert.equal(replacement.lanjie, null)
  assert.deepEqual(replacement.downstreamGroups, {})
})
