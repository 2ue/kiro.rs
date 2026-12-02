const { chromium } = require(process.env.PLAYWRIGHT_CORE || 'playwright-core');
const fs = require('fs');
const assert = require('node:assert/strict');
(async () => {
 const browser=await chromium.launch({executablePath:'/Applications/Google Chrome Dev.app/Contents/MacOS/Google Chrome Dev',headless:true});
 const page=await browser.newPage({viewport:{width:1440,height:1100}});
 const errors=[], calls=[]; let failOnce=true, failModelsOnce=true, statusUnavailable=false, savedConfig=null;
 let accounts=Array.from({length:25},(_,i)=>({id:i+1,name:`演示外部账号 ${String(i+1).padStart(2,'0')}`,baseUrl:`https://pool-${i+1}.example.test/v1`,maskedApiKey:'sk-***demo',authType:i%2?'bearer':'x_api_key',headerProfile:'generic',appendBetaQuery:false,headerOverrides:{},wireProfile:'default',tlsProfile:'default',enabled:i%5!==0,priority:100+i,maxConcurrentRequests:10,rawUsageSource:'upstream_last',usageProjectionMode:'pass_through',requestBodyMode:'normalized',rawModelMode:'none',autoDisablePolicy:'inherit',preOutputStreamRetryMode:'inherit',autoDisabled:i===3,autoDisabledReason:i===3?'认证失败':undefined,modelMappingMode:'passthrough',modelMappingRules:[],modelMappingRequireMatch:false,preservePath:true,normalizeModelVersionDots:false,supportedModels:i%3?['claude-sonnet-4-6']:[],modelFilterMode:'allowlist',routeMode:'allow_all',routeRules:[],notes:i===2?'北京 验证备注':'历史回放测试账号',createdAt:new Date(Date.UTC(2026,0,i+1)).toISOString(),updatedAt:new Date(Date.UTC(2026,1,i+1)).toISOString()}));
 accounts.forEach(p=>{if(p.supportedModels.length===0){delete p.supportedModels;delete p.routeRules;delete p.headerOverrides}});
 accounts[1].supportedModels=null;
 page.on('pageerror',e=>{errors.push(e.message);console.error('PAGE_ERROR',e.message)});
 await page.addInitScript(()=>localStorage.setItem('adminApiKey','local-mock-key'));
 await page.route('**/api/admin/**',async route=>{
  const req=route.request(), url=new URL(req.url()), path=url.pathname.replace('/api/admin','');
  const send=(data,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(data)});
  if(req.method()!=='GET') calls.push({path,method:req.method(),body:req.postDataJSON()});
  if(path==='/config/load-balancing')return send({mode:'balanced'});
  if(path.includes('model'))return send({models:[]});
  if(path==='/system/version')return send({version:'0.0.276'});
  if(path==='/config/runtime'){if(req.method()==='PUT'){savedConfig=req.postDataJSON();return send(savedConfig)}return send(savedConfig??{externalPools:{externalPoolsEnabled:true}})}
  if(path==='/route-scenarios/options')return send({routes:[]});
  if(path==='/external-pools')return send({pools:accounts});
  if(path==='/external-pools/status' && statusUnavailable)return send({error:{message:'模拟状态服务不可用'}},503);
  if(path==='/external-pools/status')return send({pools:accounts.map(p=>({pool:p,inFlight:p.id%4,cooldownRemainingSecs:p.id===5?60:0,transientFailureStreak:p.id===5?2:0,transientFailureTtlSecs:60,dispatchable:p.enabled&&!p.autoDisabled&&p.id!==5,skippedReason:p.autoDisabled?'自动禁用':p.id===5?'冷却中':!p.enabled?'停用':undefined,quality:{recentErrorRate:.01*p.id,ttftEwmaMs:200+p.id*20,latencyEwmaMs:1800,sampleCount:30,scoringActive:true,inProbation:false,probationRemainingSecs:0,recoveryProgress:1}}))});
  const enabled=path.match(/^\/external-pools\/(\d+)\/enabled$/);
  if(enabled){const id=Number(enabled[1]);await new Promise(r=>setTimeout(r,100));if(id===24&&failOnce){failOnce=false;return send({error:{message:'模拟更新失败'}},409)}accounts=accounts.map(p=>p.id===id?{...p,enabled:req.postDataJSON().enabled}:p);return send(accounts.find(p=>p.id===id))}
  const modelUpdate=path.match(/^\/external-pools\/(\d+)$/);if(modelUpdate&&req.method()==='PUT'){const id=Number(modelUpdate[1]);if(id===3&&failModelsOnce){failModelsOnce=false;return send({error:{message:'模拟模型修改失败'}},409)}accounts=accounts.map(p=>p.id===id?{...p,...req.postDataJSON()}:p);return send(accounts.find(p=>p.id===id))}
  const del=path.match(/^\/external-pools\/(\d+)$/);if(del&&req.method()==='DELETE'){accounts=accounts.filter(p=>p.id!==Number(del[1]));return send({success:true})}
  return send({});
 });

 try {
 await page.goto((process.env.UI_CHECK_BASE || 'http://127.0.0.1:19049') + '/ui/external-pools');
 await page.getByRole('article').first().waitFor();
 assert.equal(await page.getByRole('article').count(),20);
 assert.equal(await page.getByText('Unexpected Application Error!',{exact:true}).count(),0);
 await page.getByRole('textbox',{name:'搜索外部账号'}).fill('#25');
 assert.equal(await page.getByRole('article').count(),1);
 assert.match(await page.getByRole('article').innerText(),/白名单：不限制/);
 await page.getByRole('button',{name:'列表',exact:true}).click();
 await page.getByRole('article').getByRole('button',{name:'编辑',exact:true}).click();
 await page.getByRole('dialog').waitFor();
 assert.equal(await page.getByText('Unexpected Application Error!',{exact:true}).count(),0);
 await page.getByRole('dialog').getByRole('button',{name:'取消',exact:true}).click();
 await page.getByRole('button',{name:'重置筛选'}).click();
 const filter=page.locator('select').filter({has:page.locator('option[value="__unrestricted__"]')});
 await filter.selectOption('__unrestricted__');
 assert.equal(await page.getByRole('article').count(),10);
 await filter.selectOption('claude-sonnet-4-6');
 assert.equal(await page.getByRole('article').count(),20);
 await page.getByRole('textbox',{name:'搜索外部账号'}).fill('#2');
 assert.equal(await page.getByRole('article').count(),1);
 assert.match(await page.getByRole('article').innerText(),/白名单：不限制/);
 await page.getByRole('button',{name:'卡片',exact:true}).click();
 await page.setViewportSize({width:390,height:844});
 assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
 assert.deepEqual(errors,[]);
 await page.screenshot({path:'tmp/external-models-hotfix/'+process.env.CHECK_BRANCH+'-mobile.png'});
 const result={passed:true,pageErrors:errors,checks:['API omits empty supportedModels, routeRules and headerOverrides','null supportedModels','initial cards render','keyword search on omitted model list','compact list and edit dialog','unrestricted model filter includes omitted/null/empty','specific model retains unrestricted pools','mobile no overflow']};
 fs.writeFileSync('tmp/external-models-hotfix/'+process.env.CHECK_BRANCH+'-browser.json',JSON.stringify(result,null,2)+'\n');
 console.log('EXTERNAL_MODELS_HOTFIX_PASS');
 } finally {await browser.close()}
})().catch(e=>{console.error(e);process.exit(1)});
