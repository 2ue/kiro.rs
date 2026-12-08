import assert from 'node:assert/strict'
import {test} from 'node:test'
import {ROUTE_PLATFORMS,routeModelsEndpoint,routePlatform,routePlatformEndpoint,sameRouteConfig,setRoutePlatform} from '../src/features/routes/route-platforms.ts'
import {buildRoutePolicyFile,parseRoutePolicyImport,routeFromImportedPolicy} from '../src/features/cache-policies/route-policy-transfer.ts'
import type {RouteConfig} from '../src/types/routes.ts'

const route=():RouteConfig=>({id:3,prefix:'/cc',name:'sample',enabled:true,cachePolicy:{},features:{},promptInjection:{},accountRule:{mode:'allow_all',rules:[]},modelRule:{mode:'deny_list',rules:['blocked']}})

test('一条路由只有一个平台：没写就是 Claude，与路由总开关无关',()=>{
  assert.deepEqual(ROUTE_PLATFORMS.map(item=>item.value),['claude','gemini'])
  assert.equal(routePlatform(route()),'claude')
  assert.equal(routePlatform({...route(),platform:'claude'}),'claude')
  assert.equal(routePlatform({...route(),platform:'gemini'}),'gemini')
  assert.equal(routePlatform({...route(),enabled:false,platform:'gemini'}),'gemini')
  // 不认识的值按 Claude 处理，不会凭空变成另一个平台。
  assert.equal(routePlatform({platform:'openai' as never}),'claude')
})
test('已保存路由的平台由路由键决定：/gemini 下的是 Gemini 路由，其余是 Claude 路由',()=>{
  for(const prefix of ['/gemini','/gemini/team','/gemini/cc'])assert.equal(routePlatform({...route(),prefix}),'gemini',prefix)
  // 名字里带 gemini 的 Claude 路由、前缀不是完整一段的，都还是 Claude。
  for(const prefix of ['','/cc','/dfcache/team','/dfcache/gemini','/geminix'])assert.equal(routePlatform({...route(),prefix}),'claude',prefix)
})
test('改绑平台：Claude 不写 platform 字段（与后端输出同形），其余字段原样保留，不改动输入',()=>{
  const source=route()
  const snapshot=structuredClone(source)
  const gemini=setRoutePlatform(source,'gemini')
  assert.equal(gemini.platform,'gemini')
  assert.deepEqual({...gemini,platform:undefined},{...source,platform:undefined})
  assert.deepEqual(source,snapshot)
  const back=setRoutePlatform(gemini,'claude')
  assert.equal(Object.hasOwn(back,'platform'),false)
  assert.deepEqual(back,source)
  assert.equal(Object.hasOwn(setRoutePlatform({...route(),platform:'claude'},'claude'),'platform'),false)
  assert.equal(JSON.stringify(setRoutePlatform(route(),'claude')),JSON.stringify(route()))
})
test('接口地址以平台开头，默认路由、内置路由与命名路由都正确',()=>{
  assert.equal(routePlatformEndpoint('','claude','https://p.invalid/'),'https://p.invalid/claude/v1/messages')
  assert.equal(routePlatformEndpoint('/cc','claude','https://p.invalid/'),'https://p.invalid/claude/cc/v1/messages')
  assert.equal(routePlatformEndpoint('/dfcache/team','claude','https://p.invalid'),'https://p.invalid/claude/team/v1/messages')
  assert.equal(routePlatformEndpoint('/gemini','gemini','https://p.invalid/'),'https://p.invalid/gemini/v1beta/models/{model}:generateContent')
  assert.equal(routePlatformEndpoint('/gemini/team','gemini','https://p.invalid'),'https://p.invalid/gemini/team/v1beta/models/{model}:generateContent')
  assert.equal(routeModelsEndpoint('','claude','https://p.invalid/'),'https://p.invalid/claude/v1/models')
  assert.equal(routeModelsEndpoint('/dfcache/team','claude','https://p.invalid'),'https://p.invalid/claude/team/v1/models')
  assert.equal(routeModelsEndpoint('/gemini','gemini','https://p.invalid'),'https://p.invalid/gemini/v1beta/models')
  assert.equal(routeModelsEndpoint('/gemini/team','gemini','https://p.invalid'),'https://p.invalid/gemini/team/v1beta/models')
})
test('未保存改动的判断不看字段顺序，platform 省略与 claude 等价',()=>{
  const saved=route()
  assert.equal(sameRouteConfig(saved,structuredClone(saved)),true)
  assert.equal(sameRouteConfig(saved,{...saved,platform:'claude'}),true)
  // 改成 Gemini 再改回来：没有改动。
  assert.equal(sameRouteConfig(saved,setRoutePlatform(setRoutePlatform(saved,'gemini'),'claude')),true)
  assert.equal(sameRouteConfig(saved,setRoutePlatform(saved,'gemini')),false)
  // 后端输出的 Gemini 路由 platform 在中间，改绑得到的在末尾：顺序不同仍然相同。
  const fromBackend:RouteConfig={id:3,platform:'gemini',prefix:'/cc',name:'sample',enabled:true,cachePolicy:{},features:{},promptInjection:{},accountRule:{mode:'allow_all',rules:[]},modelRule:{mode:'deny_list',rules:['blocked']}}
  assert.notEqual(JSON.stringify(fromBackend),JSON.stringify(setRoutePlatform(saved,'gemini')))
  assert.equal(sameRouteConfig(fromBackend,setRoutePlatform(saved,'gemini')),true)
  // Gemini 路由的草稿没写 platform 字段时与后端输出（带 platform）等价：平台由路由键决定。
  const geminiSaved:RouteConfig={...saved,prefix:'/gemini/cc',platform:'gemini'}
  const {platform:_platform,...geminiDraft}=geminiSaved
  assert.equal(sameRouteConfig(geminiSaved,geminiDraft),true)
  assert.equal(sameRouteConfig(saved,{...saved,name:'renamed'}),false)
  assert.equal(sameRouteConfig(saved,{...saved,modelRule:{mode:'deny_list',rules:['blocked','other']}}),false)
  // 数组顺序是配置的一部分，不能忽略。
  const ordered={...saved,modelRule:{mode:'deny_list' as const,rules:['a','b']}}
  assert.equal(sameRouteConfig(ordered,{...saved,modelRule:{mode:'deny_list',rules:['b','a']}}),false)
})
test('编辑、导出、导入、复制及场景快照保留路由的平台且不共享引用',()=>{
  // 导出文件不带路由键，平台写在文件里；这条路由没写 platform 字段，平台来自路由键。
  const edited:RouteConfig={...route(),prefix:'/gemini/cc',modelRule:{mode:'allow_list',rules:['gemini-2.5-pro']}}
  const parsed=parseRoutePolicyImport(JSON.stringify(buildRoutePolicyFile(edited)))
  if(!parsed.ok)assert.fail(parsed.error)
  const copied=routeFromImportedPolicy(parsed.policy)
  const scenario=structuredClone({routes:[copied],externalAccounts:[]})
  assert.equal(routePlatform(copied),'gemini')
  assert.equal(routePlatform(scenario.routes[0]),'gemini')
  assert.deepEqual(copied.modelRule,edited.modelRule)
  scenario.routes[0].modelRule.rules.push('private-change')
  copied.modelRule.rules.push('copied-change')
  assert.deepEqual(edited.modelRule.rules,['gemini-2.5-pro'])
  assert.deepEqual(parsed.policy.modelRule.rules,['gemini-2.5-pro'])
})
