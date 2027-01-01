import type {
  ModerationChannel, ModerationStage, RequestScreeningConfig, ScreeningRule, SessionProtectionConfig, ThirdPartyModerationConfig,
  ThirdPartyModerationProvider, UpstreamHandlingFeeReason,
} from '../types/api.ts'
import { canFallbackOnScreeningRisk, screeningMode } from './request-screening-policy.ts'
import { emptyRuntimeConfig } from './runtime-config-defaults.ts'

export const maxModerationInputChars = 16_777_216

const defaults = emptyRuntimeConfig.requestScreening.thirdPartyModeration

export const panelNames = {
  rules: '本地规则',
  channels: '审核渠道',
  moderation: '审核阶段',
  response: '命中处置',
  protection: '会话与账号保护',
  fee: '风险处理费',
}
export type ScreeningPanel = keyof typeof panelNames

export const scopeNames = {
  current_user: '当前用户', system: '系统提示', user_history: '用户历史', tool_results: '工具结果',
}

export const feeReasons: Record<UpstreamHandlingFeeReason, string> = {
  content_filtered: '上游内容过滤',
  cyber: '上游 CYBER',
  local_rule: '本地规则拦截',
  third_party_moderation: '模型审核拦截',
  existing_session_hold: '已封控会话再次被拒',
}

export const feeGroups = {
  upstream: ['content_filtered', 'cyber'],
  screening: ['local_rule', 'third_party_moderation'],
  all: Object.keys(feeReasons) as UpstreamHandlingFeeReason[],
} satisfies Record<string, UpstreamHandlingFeeReason[]>

export const providers = {
  open_ai: { name: 'OpenAI', baseUrl: 'https://api.openai.com', model: 'omni-moderation-latest' },
  type_safe: { name: 'TypeSafe', baseUrl: 'https://api.typesafe.ai', model: 'jev-latest' },
  aliyun_guardrails: { name: '阿里云 AI 安全围栏', baseUrl: '', model: 'query_security_check_pro' },
  qwen3_guard: { name: '自建 Qwen3Guard', baseUrl: 'http://127.0.0.1:8000/v1', model: 'Qwen/Qwen3Guard-Gen-4B' },
  safety_gateway: { name: 'Safety Gateway', baseUrl: 'http://127.0.0.1:8082', model: 'safety-gateway' },
}

export const aliyunRegions = {
  'cn-beijing': '华北 2（北京）',
  'cn-shanghai': '华东 2（上海）',
  'cn-hangzhou': '华东 1（杭州）',
  'cn-shenzhen': '华南 1（深圳）',
  'cn-chengdu': '西南 1（成都）',
  'cn-hongkong': '中国香港',
  'ap-southeast-1': '新加坡',
  'eu-central-1': '德国（法兰克福）',
  'us-east-1': '美国（弗吉尼亚）',
} as const

export const aliyunServices = {
  query_security_check_pro: '文本输入 Pro（国内）',
  query_security_check: '文本输入（国内）',
  query_security_check_cb: '文本输入（出海）',
  text_img_security_check: '文本与图片（国内）',
} as const

export function validAliyunRegion(region: string) {
  return /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,62}[A-Za-z0-9])?$/.test(region.trim())
}

export function aliyunEndpoint(region: string) {
  return 'https://green-cip.' + region.trim().toLowerCase() + '.aliyuncs.com'
}

export function aliyunBaseUrlProblem(value: string) {
  if (!value) return
  try {
    const url = new URL(value)
    if (url.protocol !== 'https:' || url.username || url.password || url.port || url.pathname !== '/' || /[?#]/.test(value))
      return '阿里云服务地址须为 HTTPS 根地址，不能包含端口、凭据、路径、查询或片段'
  } catch { return '请填写正确的服务地址' }
}

export function changeAliyunRegion(config: ThirdPartyModerationConfig, aliyunRegion: string) {
  if (config.aliyunRegion === aliyunRegion) return config
  const presetBase = /^https:\/\/green-cip\.[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?\.aliyuncs\.com\/?$/i
  if (presetBase.test(config.baseUrl.trim()) && validAliyunRegion(aliyunRegion))
    return changeAliyunDestination({ ...config, aliyunRegion }, aliyunEndpoint(aliyunRegion))
  return { ...config, aliyunRegion }
}

export function changeAliyunDestination(config: ThirdPartyModerationConfig, baseUrl: string) {
  const next = { ...config, baseUrl }
  if (config.baseUrl.replace(/\/+$/, '') === baseUrl.replace(/\/+$/, '')) return next
  return {
    ...next,
    aliyunAccessKeyId: '', aliyunAccessKeySecret: '', aliyunAccessKeyIdMasked: '',
    aliyunAccessKeyConfigured: false, aliyunAccessKeySecretConfigured: false,
    clearAliyunAccessKey: true,
  }
}

export function changeProvider(config: ThirdPartyModerationConfig, provider: ThirdPartyModerationProvider) {
  if (config.provider === provider) return config
  const { baseUrl, model } = providers[provider]
  return {
    ...config, provider, baseUrl, model,
    apiKey: '', apiKeyConfigured: false, clearApiKey: true,
    aliyunAccessKeyId: '', aliyunAccessKeySecret: '', aliyunAccessKeyIdMasked: '',
    aliyunAccessKeyConfigured: false, aliyunAccessKeySecretConfigured: false, clearAliyunAccessKey: true,
  }
}

export function channelProviderPatch(channel: ModerationChannel, config: ThirdPartyModerationConfig, saved?: ModerationChannel) {
  const previous = channel.config.provider
  const restore = previous !== config.provider && saved?.config.provider === config.provider
  const settings = restore ? saved : channel
  const threshold = settings.config.blockThresholdPercent
  return {
    name: channel.name === providers[previous].name ? providers[config.provider].name : channel.name,
    config: {
      ...config, action: settings.config.action,
      blockThresholdPercent: integer(threshold, 1, 100) ? threshold : defaults.blockThresholdPercent,
    },
    reviewThresholdPercent: supportsReviewScore(config.provider) ? settings.reviewThresholdPercent : undefined,
    qwenActions: config.provider === 'qwen3_guard' ? settings.qwenActions : undefined,
  }
}

export function qwenActions({ config, qwenActions }: ModerationChannel): NonNullable<ModerationChannel['qwenActions']> {
  return qwenActions ?? {
    safe: 'pass',
    controversial: config.blockThresholdPercent <= 50 ? config.action : 'observe',
    unsafe: config.action,
  }
}

export function qwenSummary(channel: ModerationChannel, observeOnly: boolean) {
  const actions = qwenActions(channel)
  const labels = { pass: '通过', force_review: '强制复核', observe: '仅记录', block: observeOnly ? '仅记录' : '拦截' }
  return '安全' + labels[actions.safe] + ' · 争议' + labels[actions.controversial] + ' · 不安全' + labels[actions.unsafe]
}

export function changeDestination(config: ThirdPartyModerationConfig, baseUrl: string) {
  if (baseUrl.replace(/\/+$/, '') === config.baseUrl.replace(/\/+$/, '')) return { ...config, baseUrl }
  return { ...config, baseUrl, apiKey: '', apiKeyConfigured: false, clearApiKey: true }
}

export function newStage(channel: ModerationChannel): ModerationStage {
  return { mode: 'parallel', onFailure: 'reject', samplePercent: 100, includeSuspicious: false, channels: [channel] }
}

export function moveItem<T>(items: T[], from: number, to: number) {
  const next = [...items]
  next.splice(to, 0, ...next.splice(from, 1))
  return next
}

export function relocateModerationChannel(stages: ModerationStage[], id: string, targetIndex: number) {
  if (!Number.isInteger(targetIndex) || targetIndex < 0 || targetIndex >= stages.length) return stages
  const sourceIndex = stages.findIndex(stage => stage.channels.some(channel => channel.id === id))
  if (sourceIndex < 0 || sourceIndex === targetIndex) return stages
  const channel = stages[sourceIndex].channels.find(candidate => candidate.id === id)!
  const remaining = stages[sourceIndex].channels.filter(candidate => candidate.id !== id)
  return stages.flatMap((stage, index) => {
    if (index === targetIndex) return [{ ...stage, channels: [...stage.channels, channel] }]
    if (index === sourceIndex) return remaining.length ? [{ ...stage, channels: remaining }] : []
    return [stage]
  })
}

export function removeModerationStage(stages: ModerationStage[], index: number) {
  if (stages.length < 2 || !Number.isInteger(index) || index < 0 || index >= stages.length) return stages
  const targetIndex = index < stages.length - 1 ? index + 1 : index - 1
  return stages.flatMap((stage, current) => {
    if (current === index) return []
    if (current === targetIndex) return [{ ...stage, channels: [...stage.channels, ...stages[index].channels] }]
    return [stage]
  })
}

// Only turn the old single service into a stored stage on the first edit.
export function moderationStages(value: RequestScreeningConfig): ModerationStage[] {
  if (value.moderationStages?.length) return value.moderationStages
  const config = value.thirdPartyModeration
  if (!config || Object.entries(defaults).every(([key, original]) =>
    JSON.stringify(config[key as keyof ThirdPartyModerationConfig]) === JSON.stringify(original))) return []
  return [newStage({ id: 'legacy', name: providers[config.provider].name, weight: 1, config })]
}

export function replaceStages(value: RequestScreeningConfig, stages: ModerationStage[]) {
  return {
    ...value, moderationStages: stages,
    thirdPartyModeration: { ...defaults, enabled: false, clearApiKey: true, clearAliyunAccessKey: true },
  }
}

export function stageTrigger({ samplePercent, includeSuspicious, historyReview }: ModerationStage) {
  if (samplePercent === 100) return '全量'
  const history = historyReview ? ' · 历史风险 ' + historyReview.samplePercent + '%' : ''
  if (samplePercent === 0 && includeSuspicious) return historyReview ? '可疑全检' + history : '仅可疑'
  if (!integer(samplePercent, 1, 99)) return '请检查抽检比例'
  return (includeSuspicious ? '可疑 + 其余抽检 ' : '抽检 ') + samplePercent + '%' + history
}

export const stageAudiences = {
  all: '全量',
  suspicious: '仅可疑',
  mixed: '可疑 + 其余抽检',
  sample: '按比例抽检',
}

export function stageAudience({ samplePercent, includeSuspicious }: ModerationStage) {
  if (samplePercent === 100) return 'all'
  if (includeSuspicious) return samplePercent === 0 ? 'suspicious' : 'mixed'
  return 'sample'
}

export function changeStageAudience(stage: ModerationStage, audience: keyof typeof stageAudiences) {
  if (audience === 'all') return { includeSuspicious: false, samplePercent: 100, historyReview: undefined }
  if (audience === 'suspicious') return { includeSuspicious: true, samplePercent: 0 }
  const samplePercent = integer(stage.samplePercent, 1, 99) ? stage.samplePercent : 5
  return { includeSuspicious: audience === 'mixed', samplePercent }
}

export function historyReviewProblem({ historyReview: history, samplePercent }: ModerationStage) {
  if (!history) return
  if (samplePercent === 100) return '全量审核无需历史抽检，请关闭历史抽检或更改进入条件'
  if (!integer(history.windowMinutes, 1, 1440)) return '历史统计窗口须为 1 至 1,440 分钟'
  if (!integer(history.minRequests, 1, 100)) return '历史风险请求数须为 1 至 100 的整数'
  if (!integer(history.samplePercent, samplePercent + 1, 100))
    return '历史风险抽检比例须高于基础比例 ' + samplePercent + '%，最高 100%'
}

export function nextEnabledStage(stages: ModerationStage[], index: number) {
  return stages.findIndex((stage, i) => i > index && stage.channels.some(c => c.config.enabled))
}

export function stageSummary(stage: ModerationStage, observeOnly = false) {
  const enabled = stage.channels.filter(c => c.config.enabled)
  if (!enabled.length) return ''
  const mode = { parallel: '并行', weighted: '分流', failover: '主备' }[stage.mode]
  const name = enabled.length === 1 ? enabled[0].name : enabled.length + ' 个渠道' + mode
  const failure = { reject: '', allow: ' · 故障放过本阶段', next_stage: ' · 故障转下一阶段' }[stage.onFailure ?? 'reject']
  const actions = enabled.length === 1 && enabled[0].config.provider === 'qwen3_guard'
    ? ' · ' + qwenSummary(enabled[0], observeOnly) : ''
  return name + ' · ' + stageTrigger(stage) + actions + failure
}

export function supportsReviewScore(provider: ThirdPartyModerationProvider) {
  return provider === 'open_ai' || provider === 'type_safe'
}

export function validChannelWeight(weight: number) {
  return integer(weight, 1, 1000)
}

export function channelDecisionProblem(channel: ModerationChannel, next?: number) {
  const { config, weight, reviewThresholdPercent: threshold } = channel
  if (!validChannelWeight(weight)) return '渠道权重须为 1 至 1,000 的整数'
  if (!config.scopes.length) return '至少选择一种送审内容'
  if (!integer(config.timeoutMs, 1, 30000)) return '超时须为 1 至 30,000 毫秒'
  if (!integer(config.maxInputChars, 1, maxModerationInputChars)) return '输入上限须为 1 至 16,777,216 个字符'
  if (!integer(config.blockThresholdPercent, 1, 100)) return '命中阈值须为 1 至 100 的整数'
  if (channel.qwenActions) {
    if (config.provider !== 'qwen3_guard') return '仅 Qwen3Guard 支持三级动作'
    const { safe, controversial, unsafe } = channel.qwenActions
    const riskActions = ['observe', 'force_review', 'block']
    if (!['pass', 'force_review'].includes(safe) || !riskActions.includes(controversial) || !riskActions.includes(unsafe))
      return '请检查 Qwen3Guard 三级动作'
    if (config.enabled && next === -1 && Object.values(channel.qwenActions).includes('force_review'))
      return '强制复核需要后续阶段启用渠道，请新增阶段、启用后续渠道或更改判定动作'
  }
  if (threshold != null && (!supportsReviewScore(config.provider) || !integer(threshold, 1, config.blockThresholdPercent - 1)))
    return '复核阈值须为大于 0 且低于命中阈值的整数'
}

export function channelProblem(channel: ModerationChannel, next?: number) {
  return channelConnectionProblem(channel) ?? channelDecisionProblem(channel, next)
}

export function protectionSettings(value?: SessionProtectionConfig) {
  return {
    enabled: false, blockOnLocalRule: true, blockContentFilteredSession: true, blockCyberSession: true,
    disableSelectedModelAccount: false, blockModelAccessRestrictedSession: false,
    disableModelAccessRestrictedAccount: false, blockMatchedErrorSession: false,
    upstreamErrorMarkers: [
      'CONTENT_FILTERED', 'CYBER', 'The selected model cannot continue this conversation',
      'Your access to this model is restricted.', 'model_access_restricted',
    ],
    ...value,
    handlingFee: {
      enabled: false, amountUsd: '0', mode: 'usd' as const, outputTokens: 0, maxAddedOutputTokens: 100000,
      chargeableReasons: [...feeGroups.upstream] as UpstreamHandlingFeeReason[],
      ...value?.handlingFee,
    },
  }
}

export type ProtectionSettings = ReturnType<typeof protectionSettings>

export function feeSummary(fee: ProtectionSettings['handlingFee']) {
  if (!fee.enabled) return '已关闭'
  if (!fee.chargeableReasons.length) return '未选计费原因，实际不收费'
  if (!fee.maxAddedOutputTokens) return '上限为 0，实际不收费'
  const usd = fee.mode === 'usd'
  if (!(usd ? Number(fee.amountUsd) > 0 : fee.outputTokens > 0)) return '附加量为 0，实际不收费'
  const amount = usd ? '$' + fee.amountUsd : fee.outputTokens.toLocaleString() + ' Token'
  return '每次 ' + amount + '，最多附加 ' + fee.maxAddedOutputTokens.toLocaleString() + ' Token'
}

const integer = (v: number, min: number, max: number) => Number.isInteger(v) && v >= min && v <= max

export function channelConnectionProblem({ name, config: m }: ModerationChannel) {
  if (!name.trim() || [...name].length > 64 || /\p{Cc}/u.test(name)) return '渠道名称须为 1 至 64 个可见字符'
  const encoder = new TextEncoder()
  if (encoder.encode(m.model).length > 256 || encoder.encode(m.baseUrl).length > 2048)
    return '模型名称最多 256 字节，服务地址最多 2,048 字节'
  if (m.baseUrl || (m.enabled && m.provider !== 'aliyun_guardrails')) {
    try {
      const url = new URL(m.baseUrl)
      if (!['https:', 'http:'].includes(url.protocol) || url.username || url.password || /[?#]/.test(m.baseUrl)) {
        return '服务地址仅支持 HTTP(S)，请移除凭据、查询参数或片段'
      }
    } catch { return '请填写正确的服务地址' }
  }
  if (!m.enabled) return
  if (!m.model.trim() && m.provider !== 'safety_gateway') return '请填写模型名称'
  if (m.apiKey && /[^!-~]/.test(m.apiKey)) return 'API Key 仅允许可见的 ASCII 字符，不能有空格'
  if (m.provider === 'aliyun_guardrails') {
    if (!validAliyunRegion(m.aliyunRegion)) return '请填写有效的阿里云地域，例如 us-east-1'
    if (m.baseUrl) {
      const problem = aliyunBaseUrlProblem(m.baseUrl)
      if (problem) return problem
    }
    if (!m.aliyunAccessKeyId?.trim() && !m.aliyunAccessKeyConfigured) return '请填写 AccessKey ID'
    if (!m.aliyunAccessKeySecret?.trim() && !m.aliyunAccessKeySecretConfigured) return '请填写 AccessKey Secret'
    if ([m.aliyunAccessKeyId, m.aliyunAccessKeySecret].some(key => key && !/^[a-zA-Z0-9]{1,128}$/.test(key)))
      return 'AccessKey 仅允许字母和数字，最多 128 个字符'
  } else if (!['qwen3_guard', 'safety_gateway'].includes(m.provider) && !m.apiKey?.trim() && !m.apiKeyConfigured) {
    return '请填写 ' + providers[m.provider].name + ' API Key'
  }
}

export function feeProblem(fee: ProtectionSettings['handlingFee']) {
  const amount = fee.amountUsd.trim()
  if (amount && (!/^\d+(\.\d{0,8})?$/.test(amount) || Number(amount) > 1000))
    return '处理费须在 0 至 1,000 美元之间，最多 8 位小数'
  if (!integer(fee.outputTokens, 0, 2147483647)) return '附加的输出 Token 须在 0 至 2,147,483,647 之间'
  if (!integer(fee.maxAddedOutputTokens, 0, 100000)) return '单次附加上限须在 0 至 100,000 之间'
}

export function ruleProblem(r: ScreeningRule) {
  if (!r.name.trim()) return '请填写规则名称'
  if (!r.scopes.length) return '至少选择一种检测范围'
  if (Object.entries(r.downstreamGroups ?? {}).some(([key, groups]) =>
    !key.trim() || !Array.isArray(groups) || !groups.length || groups.some(id => !Number.isSafeInteger(id) || id <= 0)))
    return '下游分组须绑定 Key ID 并填写正整数分组 ID'
  if (r.plainUserExceptions?.length && (!['keywords', 'regex'].includes(r.matchType) || !r.scopes.includes('current_user')))
    return '单轮纯文本例外只适用于检测当前用户的关键词或正则规则'
  if (r.matchType === 'lanjie') {
    const m = r.lanjie
    if (!m || m.unit !== 'message' || !Array.isArray(m.conditions)) return '请导入完整的 Lanjie 消息条件'
    if (m.latest_user_history_only && (r.scopes.length !== 1 || r.scopes[0] !== 'user_history' || !m.require_current_user?.length))
      return '最近一轮历史必须配合当前用户条件'
    if (m.source_sha256 || m.require_current_user_sha256 || m.fingerprint_protocol) {
      const sha = /^[a-f0-9]{64}$/
      if (!sha.test(m.source_sha256 ?? '') || !sha.test(m.require_current_user_sha256 ?? '') ||
        m.fingerprint_protocol !== 'anthropic_messages' || r.scopes.length !== 1 || r.scopes[0] !== 'system' ||
        m.match !== 'all' || r.windowChars !== 0 || m.conditions.length || m.decode_base64 ||
        r.requireEmptySystem || m.exceptions?.length || m.not?.length || m.require_current_user?.length)
        return '双指纹须同时匹配系统和当前用户原文，且只适用于 Anthropic Messages'
    } else if (!m.conditions.length) return '缺少消息匹配条件'
  } else if (r.lanjie) return '匹配方式与导入的消息条件不一致'
  if (r.matchType === 'keywords' && !r.keywordGroups.length) return '请填写关键词组合'
  if (r.keywordGroups.some(g => !g.length)) return '每组至少需要一个关键词'
  if (r.matchType === 'regex' && !r.patterns.length) return '请填写正则表达式'
  if (!integer(r.windowChars, 0, 4096) || !integer(r.minChars, 0, 8388608)) return '请检查组合窗口和最少文本字符数'
  if ((r.maxMessages != null && !integer(r.maxMessages, 1, 100000)) ||
    (r.maxOutputTokens != null && !integer(r.maxOutputTokens, 1, 1000000))) return '请检查消息数和输出上限条件'
  if (!integer(r.minMatches, 1, 1000) || !integer(r.repeatWindowSeconds, 1, 3600)) return '请检查命中次数和重复时间窗'
  if (r.routes.some(route => !route.startsWith('/'))) return '路由前缀须以 / 开头'
  if (r.requiredSequence && (r.scopes.length !== 1 || r.scopes[0] !== 'current_user' || r.matchType === 'repeated_request'))
    return '有序证据仅支持当前用户的关键词或正则规则'
}

export type ScreeningProblem = { panel: ScreeningPanel; message: string; rule?: string; channel?: string }
export function screeningProblem(config: RequestScreeningConfig): ScreeningProblem | undefined {
  const stages = moderationStages(config)
  if (config.localRulesEnabled === false && config.globalPolicy?.enabled &&
    !stages.some(stage => stage.channels.some(channel => channel.config.enabled)))
    return { panel: 'moderation', message: '本地规则校验已关闭，请启用至少一个审核渠道' }
  if (stages.length > 8 || stages.flatMap(stage => stage.channels).length > 16)
    return { panel: 'moderation', message: '最多 8 个审核阶段，共 16 个渠道' }
  const ids = new Set<string>()
  for (const [index, stage] of stages.entries()) {
    const label = '阶段 ' + (index + 1) + ' · '
    if (!stage.channels.length || !integer(stage.samplePercent, stage.includeSuspicious ? 0 : 1, 100))
      return { panel: 'moderation', message: label + '请检查渠道和抽检比例' }
    const historyProblem = historyReviewProblem(stage)
    if (historyProblem) return { panel: 'moderation', message: label + historyProblem }
    const next = nextEnabledStage(stages, index)
    if (stage.onFailure === 'next_stage' && stage.channels.some(c => c.config.enabled) && next < 0)
      return { panel: 'moderation', message: label + '故障转交需要后续阶段启用渠道，请启用后续渠道或更改故障策略' }
    for (const channel of stage.channels) {
      if (ids.has(channel.id) || !/^[a-zA-Z0-9_.-]{1,64}$/.test(channel.id))
        return { panel: 'moderation', message: label + '渠道 ID 无效或重复' }
      ids.add(channel.id)
      const connection = channelConnectionProblem(channel)
      const message = connection ?? channelDecisionProblem(channel, next)
      if (message) return {
        panel: connection ? 'channels' : 'moderation',
        message: label + (channel.name || '未命名渠道') + ' · ' + message,
        channel: channel.id,
      }
    }
  }
  const protection = protectionSettings(config.sessionProtection)
  const fee = feeProblem(protection.handlingFee)
  if (fee) return { panel: 'fee', message: fee }
  const markers = protection.upstreamErrorMarkers
  if (markers.length > 64 || markers.some(marker => [...marker].length > 256))
    return { panel: 'protection', message: '上游错误标识最多 64 行，每行最多 256 个字符' }
  for (const rule of config.rules) {
    const message = ruleProblem(rule)
    if (message) return { panel: 'rules', message: (rule.name || rule.id) + ' · ' + message, rule: rule.id }
  }
}

export function screeningSummary(value: RequestScreeningConfig) {
  const policy = value.globalPolicy
  const mode = screeningMode(policy)
  const paused = mode === 'off'
  const legacy = mode === 'legacy'
  const missingPool = paused && !!policy?.enabled
  const canTransfer = !!policy && canFallbackOnScreeningRisk(policy)
  const target = canTransfer ? (policy.localPoolEnabled ? '外部池' : '本地账号') : null
  const transfer = !value.observeOnly && !!target && !!policy?.riskFallbackEnabled
  const counts = { off: 0, observe: 0, block: 0, external_only: 0 }
  for (const r of value.rules) counts[r.action === 'external_only' && !legacy ? 'block' : r.action]++
  const scope = {
    legacy: '沿用旧策略', off: missingPool ? '未选择账号池' : '筛查已关闭',
    both: '两个池均受检', local_only: '仅本地账号受检', external_only: '仅外部池受检',
  }[mode]
  const fallback = value.observeOnly ? '保留命中记录，继续审核和请求' : legacy ? '按旧策略处理'
    : paused ? '当前没有受检的账号池'
      : !target ? '两个池都受检，没有免检池可转入'
        : transfer ? '路由允许时尝试转至' + target : '可选择转至' + target + '（免检）'
  return { scope, mode, paused, legacy, missingPool, localRulesEnabled: value.localRulesEnabled !== false, counts, target, transfer, fallback }
}

export function fullRule(rule: Partial<ScreeningRule>): ScreeningRule {
  return {
    id: '', name: '', category: 'custom', action: 'off', matchType: 'keywords',
    scopes: ['system', 'current_user'], keywordGroups: [], patterns: [], exclusions: [],
    routes: [], exemptKeyIds: [], ignoreQuoted: true, ignoreNegated: true, ignoreDiscussion: true,
    windowChars: 400, minChars: 0, maxOutputTokens: null, maxMessages: null,
    requireNoTools: false, requireEmptySystem: false, minMatches: 1, repeatWindowSeconds: 60,
    ...rule,
  }
}

export function ruleActionLabel(action: ScreeningRule['action'], legacy: boolean) {
  return { off: '关闭', observe: '仅记录', block: '拦截', external_only: legacy ? '仅外部池（旧）' : '拦截（旧动作）' }[action]
}

export const lines = (text: string) => text.split('\n').map(s => s.trim()).filter(Boolean)
export const keywordGroups = (text: string) => lines(text).map(line => line.split('|').map(s => s.trim()).filter(Boolean))

export function mergeRules(current: ScreeningRule[], incoming: ScreeningRule[]) {
  const updates = new Map(incoming.map(rule => [rule.id, rule]))
  if (!updates.size) throw new Error('没有可导入的规则')
  if (updates.size !== incoming.length) throw new Error('导入的规则 ID 重复')
  const existing = new Set(current.map(rule => rule.id))
  const next = current.map(rule => updates.get(rule.id) ?? rule)
  next.push(...incoming.filter(rule => !existing.has(rule.id)))
  return next
}

// Explicit defaults let a replacement clear old optional conditions on the server's partial-update API.
export function importedRules(text: string) {
  const parsed = JSON.parse(text)
  const entries = Array.isArray(parsed) ? parsed : parsed?.rules ?? [parsed]
  if (!Array.isArray(entries)) throw new Error('rules 必须是数组')
  return entries.map(entry => {
    if (!entry || typeof entry.id !== 'string' || !entry.id) throw new Error('每条规则都需要 ID')
    return fullRule({ lanjie: null, downstreamGroups: {}, plainUserExceptions: [], requiredUserPatterns: [], requiredUserRawFullMatch: false, requiredSequence: null, ...entry })
  })
}

export function localPreviewConfig(value: RequestScreeningConfig, rules = value.rules) {
  const { globalPolicy, schemaVersion } = value
  return { globalPolicy, schemaVersion, rules }
}
