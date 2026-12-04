import assert from 'node:assert/strict'
import {test} from 'node:test'
import {enabledRoutePlatforms,routePlatformEndpoint,updateRoutePlatform,platformRuleForEditing} from '../src/features/routes/route-platforms.ts'
import {buildRoutePolicyFile,parseRoutePolicyImport,resolveRoutePlatform,routeFromImportedPolicy} from '../src/features/cache-policies/route-policy-transfer.ts'
import type {RouteConfig} from '../src/types/routes.ts'

const route=():RouteConfig=>({id:3,prefix:'/cc',name:'sample',enabled:true,cachePolicy:{},features:{},promptInjection:{},accountRule:{mode:'allow_all',rules:[]},modelRule:{mode:'deny_list',rules:['blocked']}})

test('入口默认仅Claude，总路由关闭优先',()=>{
  assert.deepEqual(enabledRoutePlatforms(route()),['claude'])
  assert.deepEqual(enabledRoutePlatforms({...route(),enabled:false,platforms:{gemini:{enabled:true}}}),[])
})
test('平台入口地址保根与自定义前缀',()=>{
  assert.equal(routePlatformEndpoint('','claude','https://p.invalid/'),'https://p.invalid/v1/messages')
  assert.equal(routePlatformEndpoint('/cc','gemini','https://p.invalid/'),'https://p.invalid/cc/v1beta/models/{model}:generateContent')
  assert.equal(routePlatformEndpoint('/dfcache/team','gemini','https://p.invalid'),'https://p.invalid/dfcache/team/v1beta/models/{model}:generateContent')
})
test('null继承与显式allow_all分别保存，平台不互相覆盖',()=>{
  let edited=updateRoutePlatform(route(),'gemini',{enabled:true,modelRule:{mode:'allow_all',rules:[]}})
  edited=updateRoutePlatform(edited,'claude',{enabled:false})
  assert.deepEqual(enabledRoutePlatforms(edited),['gemini'])
  assert.deepEqual(resolveRoutePlatform(edited,'gemini').modelRule,{mode:'allow_all',rules:[]})
  edited=updateRoutePlatform(edited,'gemini',{modelRule:null})
  assert.equal(platformRuleForEditing(edited,'gemini'),null)
  assert.deepEqual(resolveRoutePlatform(edited,'gemini').modelRule,{mode:'deny_list',rules:['blocked']})
  assert.equal(edited.platforms?.claude?.enabled,false)
})
test('编辑导出导入复制及场景快照保留双平台且不共享引用',()=>{
  const edited=updateRoutePlatform(route(),'gemini',{enabled:true,modelRule:{mode:'allow_list',rules:['models/gemini-2.5-pro']}})
  const parsed=parseRoutePolicyImport(JSON.stringify(buildRoutePolicyFile(edited)))
  if(!parsed.ok)assert.fail(parsed.error)
  const copied=routeFromImportedPolicy(parsed.policy)
  const scenario=structuredClone({routes:[copied],externalAccounts:[]})
  assert.deepEqual(copied.platforms,edited.platforms)
  assert.deepEqual(scenario.routes[0].platforms,edited.platforms)
  scenario.routes[0].platforms!.gemini!.modelRule!.rules.push('private-change')
  assert.deepEqual(edited.platforms?.gemini?.modelRule?.rules,['models/gemini-2.5-pro'])
})
