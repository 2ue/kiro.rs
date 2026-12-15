export const kinds = {
  local: '本地规则',
  session: '封控复用',
  third_party: '第三方审核',
  upstream: '上游信号',
  error: '审核异常',
}

export const signals: Record<string, string> = {
  refusal: '上游拒答', cyber: 'CYBER', content_filtered: '内容过滤',
  empty_response: '空回', selected_model: '指定模型拒答',
  model_access_restricted: '模型访问受限', upstream_error_marker: '上游错误标记',
}

export const actions: Record<string, string> = {
  observe: '仅记录', pass: '审核通过', block: '拦截', external_only: '仅外部池', transfer: '风险转池',
}
export const verdicts: Record<string, string> = {
  confirm: '确认风险', false_positive: '误报', uncertain: '待查证', release: '解除封禁',
}
export const sides: Record<string, string> = { local: '本地账号', external: '外部池' }
export const sources: Record<string, string> = {
  system: '系统提示', current_user: '当前用户', tool_result: '工具结果', tool_results: '工具结果',
  user_history: '用户历史', third_party: '第三方内容审核', repeated_request: '重复请求',
}
export const fields: Record<string, string> = {
  all: '综合搜索', rule: '规则 / 命中词', identity: '请求 / 账号', note: '复核意见', raw: '请求原文',
}
export const hints: Record<string, string> = {
  all: '搜规则、关键词、模型、路由、请求 ID 或上游原因',
  rule: '输入规则 ID、规则名称、关键词、上下文或审核分类',
  identity: '搜索请求、会话、Key ID、账号或外部池',
  note: '查找人工或 AI 复核意见中的文字',
  raw: '精确查找原始请求中的连续文本',
}

export interface Hit {
  rule: string
  name: string
  category?: string
  action?: string
  matchKind?: string
  source?: string
  count?: number
  matchedKeywords?: string[]
  context?: string
  userCondition?: { source?: string; context?: string; matchedKeywords?: string[] }
  requiredSequence?: unknown
}

export const identityLabels: Record<string, string> = {
  explicit_scoped_uuid: '请求 Key 与会话 UUID',
  downstream_uuid: '请求 Key、下游用户与会话 UUID',
  downstream_history: '下游用户与完整对话前缀',
  missing_downstream_user: '缺少下游用户标识，仅处理本次',
  missing_authenticated_key: '缺少鉴权 Key，仅处理本次',
  missing_explicit_session: '缺少稳定会话标识，仅处理本次',
  insufficient_history: '对话历史不足，仅处理本次',
}

export interface ModerationTrace {
  stage: number
  mode?: string
  channelId: string
  channelName: string
  provider: string
  model: string
  status: string
  failureAction?: string
  forcedByFailure?: boolean
  forcedByVerdict?: boolean
  qwenVerdict?: 'safe' | 'controversial' | 'unsafe'
  qwenAction?: 'pass' | 'observe' | 'force_review' | 'block'
  historyReview?: {
    count: number | null
    windowMinutes: number
    minRequests: number
    samplePercent: number
    includeUpstream: boolean
    unavailable: boolean
    triggered?: boolean
  }
  reason?: string
  scope?: string[]
  categories?: string[]
  scores?: Record<string, number>
}

export function historyReviewLabel(history: ModerationTrace['historyReview']) {
  if (!history) return ''
  if (history.unavailable) return '历史查询失败，按 ' + history.samplePercent + '% 抽检'
  if (history.count == null) return ''
  const count = history.count >= 100 ? '至少 100' : history.count
  const span = '近 ' + history.windowMinutes + ' 分钟，同一会话有 ' + count + ' 次风险请求'
  const sources = history.includeUpstream ? '（含可信上游）' : ''
  return span + sources + (history.count >= history.minRequests
    ? '，按 ' + history.samplePercent + '% 抽检' : '，未达 ' + history.minRequests + ' 次')
}

export interface Screening {
  incidentId?: string
  action?: string
  hits?: Hit[]
  matchedRules?: number
  truncated?: boolean
  evaluationFailed?: boolean
  evaluationError?: string
  moderationProvider?: string
  from?: string
  target?: string
  facts?: Screening | null
  thirdPartyModeration?: {
    channels?: ModerationTrace[]
    status?: string
    hadFailure?: boolean
    provider?: string
    model?: string
    categories?: string[]
    scores?: Record<string, number>
    flagged?: boolean
    reviewSuggested?: boolean
  }
}

export interface Incident {
  id: string
  requestId: string
  createdAt: string
  source: string
  requestKeyId?: string
  conversationId?: string
  credentialId?: number
  credentialName?: string
  side?: string
  kind: keyof typeof kinds
  signals: string[]
  sessionBlocked: boolean
  verdict?: string
  data: {
    sessionIdentityStatus?: string
    downstreamUserHash?: string
    endpoint?: string
    model?: string
    stream?: boolean
    credentialLabel?: string
    externalPoolName?: string
    externalPoolId?: number
    requestKeyName?: string
    riskKind?: string
    reason?: string
    stopReason?: string
    category?: string
    matchedErrorMarkers?: string[]
    requestScreening?: Screening
    poolScreening?: Screening
    upstreamRefusal?: { stopReason?: string; stopDetails?: { refusal?: { category?: string; explanation?: string } } }
    riskError?: { message?: string; code?: string; tags?: string[] }
    accountTag?: string
  }
}

export interface IncidentDetail extends Incident {
  rawBody: string
  blockIncidentId?: string
  accountTags?: string[]
  accountDisabled?: boolean
  reviews: { actor: string; verdict: string; note: string; at: string }[]
}

export type IncidentResponse = {
  items: Incident[]
  total: number
  summary: Record<'total' | 'pending' | 'local' | 'session' | 'thirdParty' | 'upstream' | 'errors' | 'blocked', number>
}

export const defaultFilters = {
  keyword: '', field: 'all', kind: '', signal: '', side: '', action: '', review: '', hours: '24',
}
export type Filters = typeof defaultFilters

export function incidentQuery(filters: Filters, until: number, page: number, limit: number) {
  const { hours, keyword, ...rest } = filters
  return {
    ...Object.fromEntries(Object.entries(rest).filter(([, value]) => value)),
    keyword: keyword.trim(),
    since: hours ? new Date(until - Number(hours) * 3600000).toISOString() : undefined,
    until: new Date(until).toISOString(), page, limit,
  }
}

export function factsFor(row: Incident): Screening {
  const meta = row.data.requestScreening ?? row.data.poolScreening
  return meta?.facts ?? meta ?? {}
}

export function signalLabels(row: Incident): string[] {
  const labels = row.signals.filter(name => name !== 'refusal' || row.signals.length === 1)
    .map(name => signals[name] ?? name)
  return labels.length ? labels : [row.data.category || row.data.stopReason || '上游拒答']
}

export function actionLabel(row: Incident) {
  const meta = row.data.requestScreening ?? row.data.poolScreening
  if (meta?.target) return '转至' + (sides[meta.target] || meta.target)
  if (row.kind === 'upstream') return row.sessionBlocked ? '会话已封禁' : row.verdict ? '已复核' : '待分析'
  const facts = factsFor(row)
  if (row.kind === 'error') {
    const trace = facts.thirdPartyModeration
    if (facts.evaluationFailed || trace?.status === 'failed') return '审核失败'
    if (trace?.status === 'allowed') return '故障放行'
    if (trace?.status === 'passed') return '审核通过'
    return facts.action === 'allow' ? '已放行' : '审核失败'
  }
  return actions[facts.action ?? ''] ?? '命中'
}

export const failureActions: Record<string, string> = {
  failover: '切换备用渠道', allow: '按策略放行该渠道', next_stage: '转下一启用阶段',
  reject: '停止请求', blocked: '其他渠道已拦截',
}

export function incidentTitle(row: Incident) {
  const facts = factsFor(row)
  if (row.kind === 'upstream') return signalLabels(row).join(' · ')
  if (row.kind === 'session') return '沿用已有封控，跳过重复审核'
  const trace = facts.thirdPartyModeration
  if (row.kind === 'error') {
    const failed = trace?.channels?.find(channel => channel.failureAction === 'reject')
      ?? trace?.channels?.find(channel => channel.status === 'failed')
    if (failed) return [failed.channelName || failed.provider, failed.reason || facts.evaluationError || '审核异常'].join(' · ')
    return facts.evaluationError || '审核未完成'
  }
  const title = row.kind === 'third_party' && trace
    ? [trace.provider, ...(trace.categories ?? []).slice(0, 2)].filter(Boolean).join(' · ')
    : facts.hits?.[0]?.name
  return [title || kinds[row.kind], trace?.hadFailure && '含渠道异常'].filter(Boolean).join(' · ')
}

export function displayBody(raw: string) {
  try { return JSON.stringify(JSON.parse(raw), null, 2) }
  catch { return raw }
}

export function timestamp(value: string) {
  return new Date(value).toLocaleString('zh-CN', { hour12: false })
}

export function bodyMatches(content: string, query: string, limit = 500) {
  const term = query.trim()
  if (!term) return { parts: [content], matches: 0 }
  const escaped = term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  const pattern = new RegExp(escaped, 'giu')
  const parts: string[] = []
  let last = 0
  let matches = 0
  for (const match of content.matchAll(pattern)) {
    matches++
    if (matches > limit) continue
    parts.push(content.slice(last, match.index), match[0])
    last = match.index! + match[0].length
  }
  parts.push(content.slice(last))
  return { parts, matches }
}

export function reviewFilters(current: Filters, patch: Partial<Filters>): Filters {
  const next = { ...current, ...patch }
  if (patch.signal) {
    next.kind = 'upstream'
    next.action = ''
  } else if (patch.action) {
    next.signal = ''
    if (next.kind === 'upstream' || next.kind === 'error') next.kind = ''
  } else if (patch.kind !== undefined) {
    if (next.kind !== 'upstream') next.signal = ''
    if (next.kind === 'upstream' || next.kind === 'error') next.action = ''
  }
  return next
}

export function reasonLabel(reason?: string) {
  const reasons: Record<string, string> = {
    empty_delivery: '响应结束时没有可交付的正文、思考或工具内容',
    empty_body: '上游返回空响应体',
    stream_pre_output_eof: '上游流在首次输出前结束',
    json_stream_empty_body: '上游流的 JSON 响应体为空',
    json_stream_incomplete_body: '上游流返回的 JSON 不完整',
    'upstream eventstream ended without any frames': '上游流没有返回任何事件',
    'upstream eventstream ended with only usage/metadata events and no assistant, reasoning, or tool output': '上游只返回用量或元数据，没有有效内容',
  }
  return reason ? reasons[reason] ?? reason : ''
}
