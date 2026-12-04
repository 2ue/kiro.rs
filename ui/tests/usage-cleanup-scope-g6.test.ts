import assert from 'node:assert/strict'
import { test } from 'node:test'
import { cleanupTaskScope } from '../src/features/usage/usage-cleanup-scope.ts'

test('清理任务标识持久化平台，跨筛选时明确实际操作范围', () => {
  const scope = cleanupTaskScope({ platform: 'claude' }, 'gemini')
  assert.equal(scope.label, 'Claude')
  assert.match(scope.notice!, /此任务属于Claude，当前筛选为Gemini/)
  assert.match(scope.notice!, /停止或继续操作作用于此任务的实际范围/)
  assert.equal(cleanupTaskScope({ platform: 'gemini' }, 'gemini').notice, undefined)
})

test('缺省任务范围显示全部平台，不沿用当前筛选或给全部平台任务缩小范围', () => {
  assert.deepEqual(cleanupTaskScope({}), { label: '全部平台', notice: undefined })
  assert.match(cleanupTaskScope({}, 'gemini').notice!, /此任务属于全部平台，当前筛选为Gemini/)
  assert.match(cleanupTaskScope({ platform: 'gemini' }).notice!, /此任务属于Gemini，当前筛选为全部平台/)
})
