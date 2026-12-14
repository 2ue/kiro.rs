import assert from 'node:assert/strict'
import test from 'node:test'
import { emptyRuntimeConfig } from '../src/lib/runtime-config-defaults.ts'
import {
  changeDestination, changeProvider, channelProblem, feeGroups, feeProblem, feeSummary, fullRule, importedRules,
  keywordGroups, localPreviewConfig, mergeRules, moderationStages, newStage, protectionSettings,
  replaceStages, screeningProblem, screeningSummary, stageSummary, stageTrigger,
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

test('legacy service migrates on edit and removing the last channel cannot reactivate it', () => {
  assert.deepEqual(moderationStages(current), [])
  const existing = { ...current, thirdPartyModeration: channel.config }
  const stages = moderationStages(existing)
  assert.equal(stages[0].channels[0].id, 'legacy')
  assert.equal(stages[0].channels[0].config.apiKeyConfigured, true)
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
