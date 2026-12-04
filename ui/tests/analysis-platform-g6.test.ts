import assert from 'node:assert/strict'
import { test } from 'node:test'
import { analysisPlatform, platformQuery, platformSearch, scopedLink, analysisError, rawUsageDisplay, bucketSetsMatch } from '../src/features/shared/analysis-platform.ts'
import { accountEventQuery, accountEventView } from '../src/features/audit/account-events.ts'

test('平台 URL 与 API 精确对应，all 不发送 platform，切平台保留其他查询', () => {
  assert.equal(analysisPlatform('gemini'), 'gemini')
  assert.equal(analysisPlatform('claude'), 'claude')
  for (const value of ['unknown', '', null, undefined]) assert.equal(analysisPlatform(value), 'all')
  assert.equal(platformQuery('all'), undefined)
  assert.equal(platformQuery('gemini'), 'gemini')
  const current = new URLSearchParams('tab=routes&range=last7d&page=3&foo=keep')
  assert.equal(platformSearch(current, 'gemini').toString(), 'tab=routes&range=last7d&foo=keep&platform=gemini')
  assert.equal(current.get('page'), '3')
  assert.equal(platformSearch(new URLSearchParams('platform=gemini&tab=all'), 'all').toString(), 'tab=all')
})

test('跨页链接同时保平台、账号与绝对窗口', () => {
  assert.equal(scopedLink('/usage', 'gemini', { accountId: '7', since: '2026-12-04T00:00:00Z', until: '2026-12-05T00:00:00Z' }), '/usage?accountId=7&since=2026-12-04T00%3A00%3A00Z&until=2026-12-05T00%3A00%3A00Z&platform=gemini')
  assert.equal(scopedLink('/accounts', 'claude', { q: '#7' }), '/accounts?q=%237&platform=claude')
  assert.equal(scopedLink('/usage', 'all', { requestId: 'same' }), '/usage?requestId=same')
})

test('历史覆盖不足明确提示，原始 usage JSON 保留未知值与 Gemini 思考量', () => {
  assert.match(analysisError({ response: { status: 409, data: { code: 'platform_statistics_history_incomplete', platform: 'gemini', availableFrom: null, sampleScope: 'platform_rollup' } } })!, /历史汇总覆盖不足/)
  assert.equal(analysisError({ response: { status: 500 } }), undefined)
  const original = { promptTokenCount: 40, cachedContentTokenCount: 7, thoughtsTokenCount: 11, mystery: { tokens: -1, type: 'original' } }
  assert.deepEqual(JSON.parse(rawUsageDisplay(original)), original)
  assert.equal(rawUsageDisplay(null), '未记录原始 usage 对象')
})

test('覆盖提示只识别409顶层精确code，不把普通冲突或嵌套清理错误冒称覆盖不足', () => {
  for (const data of [undefined, null, '', 'platform_statistics_history_incomplete', [], {}, { code: 'other_conflict' }, { error: { code: 'platform_statistics_history_incomplete' } }, { code: null }]) {
    assert.equal(analysisError({ response: { status: 409, data } }), undefined)
  }
  assert.equal(analysisError({ response: { status: 500, data: { code: 'platform_statistics_history_incomplete' } } }), undefined)
  assert.equal(analysisError(null), undefined)
  assert.equal(analysisError(undefined), undefined)
})

test('堆叠仅接受一致时间桶，不把覆盖缺口当成零', () => {
  assert.equal(bucketSetsMatch([{ bucketStart: 'a' }, { bucketStart: 'b' }], [{ bucketStart: 'a' }, { bucketStart: 'b' }]), true)
  assert.equal(bucketSetsMatch([{ bucketStart: 'a' }], []), false)
  assert.equal(bucketSetsMatch([{ bucketStart: 'a' }], [{ bucketStart: 'b' }]), false)
})

test('账号异动平台来自响应或真实 detail，查询平台贯穿且不改旧缺省形状', () => {
  const filter = { range: 'all', kind: '__all__', source: '__all__', account: '' }
  assert.deepEqual(accountEventQuery(filter, 1, 20), { page: 1, limit: 20, accountEvents: true })
  assert.deepEqual(accountEventQuery({ ...filter, platform: 'gemini' }, 2, 30), { page: 2, limit: 30, accountEvents: true, platform: 'gemini' })
  const row = { id: 1, createdAt: 'now', actor: 'admin-api', action: 'account_account_event', objectType: 'account', objectId: '7', success: true, detail: { platform: 'gemini', accountEvent: 'manual_enabled' } }
  assert.equal(accountEventView(row)?.platform, 'gemini')
  assert.equal(accountEventView({ ...row, platform: 'claude' })?.platform, 'claude')
  assert.equal(accountEventView({ ...row, detail: { accountEvent: 'manual_enabled' } })?.platform, undefined)
})
