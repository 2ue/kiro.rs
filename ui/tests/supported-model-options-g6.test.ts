import assert from 'node:assert/strict'
import {test} from 'node:test'
import {buildSupportedModelChoices,mergeSupportedModels,parseSupportedModelItems,supportedModelPlaceholder} from '../src/features/shared/supported-model-options.ts'

const catalog=[
  {platform:'claude' as const,model:'shared-alias'},
  {platform:'gemini' as const,model:'claude-name-on-gemini'},
  {platform:'claude' as const,model:'gemini-name-on-claude'},
  {platform:'gemini' as const,model:'gemini-catalog-model'},
]
test('系统模型只按条目platform选择，不以模型名前缀猜平台',()=>{
  assert.deepEqual(buildSupportedModelChoices(catalog,'gemini'),['claude-name-on-gemini','gemini-catalog-model'])
  assert.deepEqual(buildSupportedModelChoices(catalog),['gemini-name-on-claude','shared-alias'])
})
test('目录过滤保留已保存自定义模型和当前账号发现值',()=>{
  const current=['custom-model','claude-saved-alias']
  const discovered=['account-discovered-model']
  assert.deepEqual(buildSupportedModelChoices(catalog,'gemini',discovered,current),['account-discovered-model','claude-name-on-gemini','claude-saved-alias','custom-model','gemini-catalog-model'])
  assert.deepEqual(current,['custom-model','claude-saved-alias'])
  assert.deepEqual(discovered,['account-discovered-model'])
  assert.deepEqual(buildSupportedModelChoices([],'gemini',[],current),['claude-saved-alias','custom-model'])
})
test('平台输入示例和模型列表去重沿用现有行为',()=>{
  assert.equal(supportedModelPlaceholder(),'claude-sonnet-5')
  assert.equal(supportedModelPlaceholder('gemini'),'gemini-4-carbon')
  assert.deepEqual(parseSupportedModelItems(' a, A；b\nc '),['a','b','c'])
  assert.deepEqual(mergeSupportedModels([' A ','b'],['a',' C ','']),['A','b','C'])
})
