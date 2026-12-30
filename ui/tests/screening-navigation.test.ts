import assert from 'node:assert/strict'
import test from 'node:test'
import { navPages, pageMeta, pagesOfDomain } from '../src/types/ui.ts'

test('请求筛查有独立设置入口', () => {
  const screening = navPages.find(page => page.key === 'requestScreening')
  assert.equal(screening?.domain, 'settings')
  assert.equal(screening?.path, 'request-screening')
  assert.equal(screening?.label, '请求筛查')
  assert.equal(pageMeta.requestScreening.title, '请求筛查')
})

test('风控记录紧跟用量并保留原记录路径', () => {
  const pages = pagesOfDomain('analytics')
  const usageIndex = pages.findIndex(page => page.key === 'usage')
  const records = pages[usageIndex + 1]
  assert.equal(records.key, 'screeningRecords')
  assert.equal(records.path, 'screening-records')
  assert.equal(records.label, '风控记录')
  assert.equal(pageMeta.screeningRecords.title, '风控记录')
})
