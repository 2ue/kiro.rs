import assert from 'node:assert/strict'
import { test } from 'node:test'
import { navigationPlatform, navigationSearch, withNavigationPlatform } from '../src/lib/platform-navigation.ts'

test('全站导航仅继承合法平台，源页面的搜索页签页码不跨页', () => {
  const source = new URLSearchParams('platform=gemini&tab=logs&q=secret&page=8')
  assert.equal(withNavigationPlatform('/models', source), '/models?platform=gemini')
  assert.equal(withNavigationPlatform('/account-risk', source), '/account-risk?platform=gemini')
  assert.equal(source.toString(), 'platform=gemini&tab=logs&q=secret&page=8')
  assert.equal(navigationSearch(source), '?platform=gemini')
})

test('目标链接自带页签和锚点保留，不继承来源业务查询', () => {
  assert.equal(withNavigationPlatform('/runtime?tab=accounts#capacity', '?platform=claude&tab=all&q=old'), '/runtime?tab=accounts&platform=claude#capacity')
  assert.equal(withNavigationPlatform('/routes/3?tab=injection', '?platform=gemini&page=7'), '/routes/3?tab=injection&platform=gemini')
  assert.equal(withNavigationPlatform('/accounts?q=%237', '?platform=gemini'), '/accounts?q=%237&platform=gemini')
  assert.equal(withNavigationPlatform('/runtime#part#one', '?platform=gemini'), '/runtime?platform=gemini#part#one')
})

test('账号或链接明确的平台优先，跨平台详情回到真实来源', () => {
  assert.equal(withNavigationPlatform('/usage?accountId=7&platform=claude', '?platform=gemini'), '/usage?accountId=7&platform=claude')
  assert.equal(withNavigationPlatform('/models?platform=unknown', '?platform=gemini'), '/models')
  assert.equal(withNavigationPlatform('/overview?platform=all', '?platform=gemini'), '/overview')
  assert.equal(withNavigationPlatform('/overview?platform=all', '?platform=unknown'), '/overview')
})

test('非法平台不写入下一页，all保持不发平台的缺省行为', () => {
  for (const value of ['all', 'unknown', 'Gemini', '', '%20gemini%20']) {
    const source = `?platform=${value}&q=old&page=2`
    assert.equal(navigationPlatform(source), undefined)
    assert.equal(navigationSearch(source), '')
    assert.equal(withNavigationPlatform('/overview', source), '/overview')
  }
  assert.equal(navigationPlatform('?platform=claude'), 'claude')
  assert.equal(navigationPlatform('?platform=gemini'), 'gemini')
})
