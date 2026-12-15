import assert from 'node:assert/strict'
import test from 'node:test'
import {
  actionLabel, bodyMatches, defaultFilters, displayBody, factsFor, incidentQuery,
  historyReviewLabel, incidentTitle, reasonLabel, reviewFilters, signalLabels, type Incident,
} from '../src/lib/screening-review.ts'

const incident = (props: Partial<Incident>): Incident => ({
  id: 'inc_1', requestId: 'req_a', createdAt: '2026-12-10T11:00:00Z', source: 'local_rule',
  kind: 'local', signals: [], sessionBlocked: false, data: {}, ...props,
})

test('历史抽检说明区分未达阈值、达到阈值、身份不足及查询失败', () => {
  const history = { count: 1, minRequests: 2, samplePercent: 80, windowMinutes: 15, includeUpstream: true, unavailable: false }
  assert.match(historyReviewLabel(history), /未达 2 次/)
  assert.match(historyReviewLabel({ ...history, count: 2 }), /含可信上游.*80%/)
  assert.match(historyReviewLabel({ ...history, count: 100 }), /至少 100/)
  assert.equal(historyReviewLabel({ ...history, count: null }), '')
  assert.equal(historyReviewLabel(undefined), '')
  assert.match(historyReviewLabel({ ...history, count: null, unavailable: true }), /历史查询失败.*80%/)
})

test('搜索稳定翻页，保留 SQL 特殊字符，未选维度不发送空值', () => {
  const end = Date.parse('2026-12-11T12:00:00Z')
  const filter = { ...defaultFilters, keyword: '  甲%_ 乙  ', field: 'raw', side: 'local', review: 'pending' }
  const query = incidentQuery(filter, end, 4, 50)
  assert.deepEqual(query, {
    keyword: '甲%_ 乙', field: 'raw', side: 'local', review: 'pending',
    page: 4, limit: 50, since: '2026-12-10T12:00:00.000Z', until: '2026-12-11T12:00:00.000Z',
  })
  assert.equal(incidentQuery({ ...filter, hours: '' }, end, 1, 20).since, undefined)
})

test('上游信号、来源快捷卡片和动作筛选互不冲突', () => {
  const cyber = reviewFilters({ ...defaultFilters, action: 'observe', kind: 'local' }, { signal: 'cyber' })
  assert.equal(cyber.kind, 'upstream')
  assert.equal(cyber.action, '')
  assert.equal(reviewFilters(cyber, { kind: 'local' }).signal, '')
  assert.equal(reviewFilters(cyber, { action: 'block' }).kind, '')
  assert.equal(reviewFilters(cyber, { action: 'block' }).signal, '')
  assert.equal(reviewFilters(cyber, { kind: '', review: '' }).signal, '')
})

test('处理直接命中、转池嵌套证据和旧数据缺失字段', () => {
  const facts = { action: 'block', hits: [{ rule: 'abc', name: '示例', matchedKeywords: ['甲'] }] }
  assert.equal(incidentTitle(incident({ data: { requestScreening: facts } })), '示例')
  const transferred = incident({ data: { poolScreening: { facts, from: 'local', target: 'external' } } })
  assert.deepEqual(factsFor(transferred), facts)
  assert.equal(actionLabel(transferred), '转至外部池')
  assert.deepEqual(factsFor(incident({})), {})
  assert.equal(incidentTitle(incident({ kind: 'error', data: { requestScreening: { evaluationError: '审核服务不可用' } } })), '审核服务不可用')
  assert.equal(incidentTitle(incident({ kind: 'third_party', data: { requestScreening: { thirdPartyModeration: {
    provider: 'openai', flagged: true, model: 'demo', categories: ['a', 'b'],
  } } } })), 'openai · a · b')
})

test('上游分类优先展现具体信号，模型权限和空回分别标识', () => {
  assert.deepEqual(signalLabels(incident({ signals: ['refusal', 'cyber', 'content_filtered'] })), ['CYBER', '内容过滤'])
  assert.deepEqual(signalLabels(incident({ signals: ['refusal'] })), ['上游拒答'])
  assert.deepEqual(signalLabels(incident({ signals: ['model_access_restricted'] })), ['模型访问受限'])
  assert.equal(incidentTitle(incident({ kind: 'upstream', signals: ['empty_response'] })), '空回')
  assert.match(reasonLabel('stream_pre_output_eof'), /首次输出前/)
  assert.equal(reasonLabel('其他说明'), '其他说明')
})

test('故障放行、备用审核通过、故障拒绝和真实命中分别展示', () => {
  const failure = {
    stage: 1, channelId: 'first', channelName: '主渠道', provider: 'qwen3guard', model: 'demo',
    status: 'failed', reason: '第三方审核超时', failureAction: 'failover',
  }
  const backup = { ...failure, stage: 2, channelId: 'backup', channelName: '备审', status: 'passed', forcedByFailure: true }
  const trace = { status: 'passed', hadFailure: true, channels: [failure, backup] }
  const row = incident({ kind: 'error', source: 'screening_recovered', data: {
    requestScreening: { action: 'allow', matchedRules: 0, thirdPartyModeration: trace },
  } })
  assert.equal(incidentTitle(row), '主渠道 · 第三方审核超时')
  assert.equal(actionLabel(row), '审核通过')
  assert.equal(factsFor(row).thirdPartyModeration?.channels?.[1].forcedByFailure, true)
  const allow = { ...trace, status: 'allowed', channels: [{ ...failure, failureAction: 'allow' }] }
  assert.equal(actionLabel({ ...row, data: { requestScreening: { thirdPartyModeration: allow } } }), '故障放行')
  const reject = { ...trace, status: 'failed', channels: [{ ...failure, failureAction: 'reject' }] }
  assert.equal(actionLabel({ ...row, data: { requestScreening: { evaluationFailed: true, thirdPartyModeration: reject } } }), '审核失败')
  const blocked = incident({ kind: 'third_party', data: { requestScreening: { facts: {
    action: 'block', thirdPartyModeration: { ...trace, status: 'blocked', provider: 'openai', flagged: true },
  } } } })
  assert.equal(incidentTitle(blocked), 'openai · 含渠道异常')
  assert.equal(actionLabel(blocked), '拦截')
})

test('历史抽检通过记录显示审核通过', () => {
  const row = incident({ kind: 'third_party', source: 'third_party_moderation', data: {
    requestScreening: { action: 'pass', thirdPartyModeration: {
      status: 'passed', channels: [{ status: 'passed', historyReview: { triggered: true } }],
    } },
  } })
  assert.equal(actionLabel(row), '审核通过')
})

test('原文按字面量查找，高亮有上限且不丢失余下内容', () => {
  const input = '前缀 [A+B]? 后缀 [a+b]?'
  const { parts, matches } = bodyMatches(input, '[A+B]?')
  assert.equal(matches, 2)
  assert.equal(parts.join(''), input)
  assert.equal(parts[3], '[a+b]?')
  const long = bodyMatches('文'.repeat(12000), '文')
  assert.equal(long.matches, 12000)
  assert.equal(long.parts.length, 1001)
  assert.equal(long.parts.join(''), '文'.repeat(12000))
  assert.deepEqual(bodyMatches(input, ''), { matches: 0, parts: [input] })
  assert.equal(displayBody('不完整的 {'), '不完整的 {')
  assert.equal(displayBody('{"text":"一"}'), '{\n  "text": "一"\n}')
})
