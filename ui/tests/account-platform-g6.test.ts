import assert from 'node:assert/strict'
import {test} from 'node:test'
import {parseImportText,buildImportPlan,initialImportDefaults,importDedupKey} from '../src/features/accounts/account-import.ts'
import {pickExportAccounts} from '../src/features/accounts/account-export.ts'
import {defaultAccountForm,buildAccountRequest,changeAccountPlatform,modelMappingPresetsForMode,streamRetryDescription,streamRetrySummary,accountStreamRetryOptions,accountFormFromAccount,accountModelMappingExample} from '../src/features/accounts/account-utils.ts'
import type {Account,AccountsConfig} from '../src/types/api.ts'
import {STREAM_RETRY_MODE_OPTIONS,ACCOUNT_HEADER_PROFILE_OPTIONS,accountHeaderProfileOptions} from '../src/lib/enum-labels.ts'
import {crossPlatformBatchError} from '../src/features/accounts/account-batch.ts'
import {buildAccountTestModelOptions,defaultAccountTestModelForOptions} from '../src/lib/test-models.ts'

const account={platform:'gemini',name:'g',baseUrl:'https://g.invalid',apiKey:'key-1234567890',authType:'query_key'}
test('Gemini独立导出再导入保平台与认证',()=>{
  const exported=pickExportAccounts([{id:1,...account}],null)
  assert.equal(exported[0].platform,'gemini')
  const parsed=parseImportText(JSON.stringify(exported))
  const plan=buildImportPlan([{origin:'export',entries:parsed.entries}],initialImportDefaults(),[])
  assert.equal(plan[0].request?.platform,'gemini')
  assert.equal(plan[0].request?.authType,'query_key')
})
test('旧JSON缺平台为Claude，v2缺平台拒绝，文本可选Gemini',()=>{
  const {platform:_,authType:__,...legacy}=account
  assert.equal(parseImportText(JSON.stringify(legacy)).entries[0].account?.platform,'claude')
  assert.match(parseImportText(JSON.stringify({formatVersion:2,accounts:[legacy]})).entries[0].error??'',/platform/)
  const parsed=parseImportText('https://g.invalid key-1234567890 text')
  const plan=buildImportPlan([{origin:'text',entries:parsed.entries}],{...initialImportDefaults(),platform:'gemini',authType:'x_goog_api_key'},[])
  assert.equal(plan[0].request?.platform,'gemini')
  assert.equal(plan[0].request?.authType,'x_goog_api_key')
})
test('相同地址密钥跨平台不去重',()=>{
  assert.notEqual(importDedupKey(account.baseUrl,account.apiKey,'claude'),importDedupKey(account.baseUrl,account.apiKey,'gemini'))
  const parsed=parseImportText(JSON.stringify([account,{...account,platform:'claude',authType:'bearer'}]))
  assert.deepEqual(buildImportPlan([{origin:'mixed',entries:parsed.entries}],initialImportDefaults(),[]).map(row=>row.state),['new','new'])
})
test('创建切平台重置专属字段，Gemini不提供Claude预设',()=>{
  const source={...defaultAccountForm(),supportedModelsText:'claude-sonnet-4-5',modelMappingRulesText:'a -> b',appendBetaQuery:true}
  const draft=changeAccountPlatform(source,'gemini')
  const request=buildAccountRequest(draft)
  assert.equal(request.platform,'gemini')
  assert.equal(request.authType,'x_goog_api_key')
  assert.equal(request.headerProfile,'generic')
  assert.equal(request.appendBetaQuery,false)
  assert.deepEqual(request.supportedModels,[])
  assert.deepEqual(request.modelMappingRules,[])
  // Gemini 也有快捷预设：先过全局映射的模式只给原样规则，按请求原名匹配的模式再带上“旧名 → 新名”，直通没有规则。
  assert.ok(modelMappingPresetsForMode('processed_mapping','gemini').every(preset=>preset.source===preset.target&&preset.source.startsWith('gemini-')))
  assert.equal(modelMappingPresetsForMode('processed_mapping','gemini').length,10)
  assert.equal(modelMappingPresetsForMode('direct_mapping','gemini').length,15)
  assert.deepEqual(modelMappingPresetsForMode('direct_mapping','gemini'),modelMappingPresetsForMode('passthrough_mapping','gemini'))
  assert.deepEqual(modelMappingPresetsForMode('passthrough','gemini'),[])
})
test('Gemini测试模型精确归一且无Claude兜底',()=>{
  const options=buildAccountTestModelOptions([{model:'models/Gemini-2.5-Pro'},{model:'claude-sonnet-4-5'}],['models/GEMINI-2.5-Pro'],'gemini')
  assert.deepEqual(options,[{id:'gemini-2.5-pro',label:'gemini-2.5-pro'}])
  assert.equal(defaultAccountTestModelForOptions([],'gemini'),'')
  assert.ok(defaultAccountTestModelForOptions([],'claude').startsWith('claude-'))
})
test('跨平台批量拒专属字段且共用usage与超时可修改',()=>{
  const accounts=[{platform:'claude' as const},{platform:'gemini' as const}]
  assert.match(crossPlatformBatchError(accounts,{supportedModels:{mode:'clear',models:[]}})??'',/跨平台/)
  assert.equal(crossPlatformBatchError(accounts,{enabled:true,priority:1,maxConcurrentRequests:3,usageProjectionMode:'pass_through',overrides:{requestTimeoutSecs:10}}),null)
})


test('Gemini恢复说明区分Claude首包语义并保留early_commit配置',()=>{
  const claude=streamRetryDescription('early_commit')
  assert.match(claude,/message_start/)
  assert.match(claude,/message_delta/)
  assert.match(streamRetryDescription('enabled','claude'),/message_start/)
  for(const mode of ['enabled','early_commit','inherit'] as const){
    const gemini=streamRetryDescription(mode,'gemini')
    assert.match(gemini,/首个内容输出前缓冲/)
    assert.match(gemini,/EOF/)
    assert.doesNotMatch(gemini,/message_start|message_delta|usage 置 0/)
  }
  assert.match(streamRetryDescription('early_commit','gemini'),/early_commit 按 enabled 执行/)
  assert.match(streamRetryDescription('early_commit','gemini'),/不会提前提交首包/)
  assert.match(streamRetryDescription('disabled','gemini'),/不触发/)
  const fixture={...account,preOutputStreamRetryMode:'early_commit'} as unknown as Account
  assert.equal(buildAccountRequest(accountFormFromAccount(fixture)).preOutputStreamRetryMode,'early_commit')
})

test('账号摘要及下拉选项按平台显示实际恢复行为',()=>{
  const config={streamPreOutputRetryEnabled:true} as AccountsConfig
  const fixture={...account,preOutputStreamRetryMode:'early_commit'} as unknown as Account
  assert.equal(streamRetrySummary(fixture,config),'首输出恢复：启用（early_commit 按 enabled 执行）')
  assert.equal(streamRetrySummary({...fixture,platform:'claude'},config),'首输出恢复：先提交首包')
  assert.equal(streamRetrySummary({...fixture,preOutputStreamRetryMode:'inherit'},config),'首输出恢复：继承启用')
  assert.equal(streamRetrySummary({...fixture,preOutputStreamRetryMode:'inherit'},{...config,streamPreOutputRetryEnabled:false}),'首输出恢复：继承禁用')
  assert.equal(accountStreamRetryOptions(),STREAM_RETRY_MODE_OPTIONS)
  const gemini=accountStreamRetryOptions('gemini')
  assert.deepEqual(gemini.map(option=>option.value),STREAM_RETRY_MODE_OPTIONS.map(option=>option.value))
  const early=gemini.find(option=>option.value==='early_commit')!
  assert.match(early.label,/兼容/)
  assert.match(early.description!,/early_commit 按 enabled 执行/)
  assert.equal(STREAM_RETRY_MODE_OPTIONS.find(option=>option.value==='early_commit')!.label,'先提交首包再换池')
})


test('Gemini Header与映射例子使用平台语义且保留Claude默认',()=>{
  assert.equal(accountHeaderProfileOptions(),ACCOUNT_HEADER_PROFILE_OPTIONS)
  const gemini=accountHeaderProfileOptions('gemini')
  assert.deepEqual(gemini.map(option=>option.value),['generic'])
  assert.match(gemini[0].description!,/不追加 Anthropic beta/)
  assert.doesNotMatch(gemini[0].description!,/由开关控制/)
  assert.match(accountHeaderProfileOptions('claude')[0].description!,/由开关控制/)
  assert.match(accountModelMappingExample(),/claude-sonnet/)
  const example=accountModelMappingExample('gemini')
  assert.match(example,/gemini-client-alias -> gemini-upstream-model/)
  const request=buildAccountRequest({...defaultAccountForm(),platform:'gemini',modelMappingRulesText:example})
  assert.equal(request.modelMappingRules?.length,2)
  assert.equal(request.modelMappingRules?.[0].source,'gemini-client-alias')
  assert.equal(request.modelMappingRules?.[0].target,'gemini-upstream-model')
})
