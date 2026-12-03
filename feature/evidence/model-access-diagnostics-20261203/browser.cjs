const {chromium}=require('/tmp/sub2api-cache-browser/node_modules/playwright-core');
const assert=require('node:assert/strict');
(async()=>{const browser=await chromium.launch({executablePath:'/Applications/Google Chrome Dev.app/Contents/MacOS/Google Chrome Dev',headless:true});try{
 const page=await browser.newPage({viewport:{width:1440,height:1100}}); const errors=[];page.setDefaultTimeout(5000);
 page.on('pageerror',e=>errors.push(e.message));await page.addInitScript(()=>localStorage.setItem('adminApiKey','mock-key'));
 const report={credentialId:1,credentialRevision:1,checkedAt:'2026-12-03T03:00:00Z',apiRegion:'us-east-1',kiroVersion:'1.4.200',contextKey:'same',comparison:'claude_only_in_ide',credentialChanged:false,sources:[
 {source:'ide',origin:'AI_EDITOR',status:'success',httpSends:2,current:{checkedAt:'2026-12-03',contextKey:'same',models:['claude-sonnet-4'],claudePresent:true},lastSuccess:null},
 {source:'cli',origin:'KIRO_CLI',status:'success',httpSends:1,current:{checkedAt:'2026-12-03',contextKey:'same',models:['other-model'],claudePresent:false},lastSuccess:null}]};
 let runs=0;
 await page.route('**/api/admin/**',async route=>{const path=new URL(route.request().url()).pathname.replace('/api/admin','');let data={};
 if(path==='/config/load-balancing')data={mode:'balanced'};
 else if(path==='/system/version')data={version:'0.0.278'};
 else if(path==='/credentials/list')data={page:1,limit:25,total:1,available:1,totalPages:1,items:[{id:1,disabled:false,endpoint:'ide',authMethod:'social',priority:0,successCount:1,failureCount:0,consecutiveFailures:0,lastUsedAt:null,supportedModels:[],routeRules:[],inFlightRequests:0}]};
 else if(path==='/credentials-paged')data={page:1,limit:25,total:1,hasNext:false,credentials:[{id:1,disabled:false,endpoint:'ide',authMethod:'social',priority:0,successCount:1,failureCount:0,consecutiveFailures:0,lastUsedAt:null,supportedModels:[],routeRules:[],inFlightRequests:0}]};
 else if(path==='/credentials/summary')data={total:1,enabled:1,disabled:0};
 else if(path==='/credentials/1/diagnostics')data={credentialId:1,records:[],page:1,limit:20,hasNext:false};
 else if(path==='/credentials/1/model-diagnostics'){
 if(route.request().method()==='POST'){runs++;data={...report,comparison:'inconclusive',credentialChanged:true,sources:[report.sources[0],{...report.sources[1],status:'error',errorKind:'timeout',current:null,lastSuccess:{...report.sources[1].current,contextKey:'old'}}]};}
 else data=report;
 }
 else if(path.includes('/credentials/') && ['runtime','account-info','usage-summary'].some(s=>path.endsWith(s)))data={items:[],updatedAt:new Date().toISOString(),fresh:true};
 else if(path==='/credentials/facets')data={enableAll:1,enabled:1,disabled:0,healthAll:1,normal:1,quotaExhausted:0,accountError:0,unknown:0,healthById:{1:'normal'},updatedAt:new Date().toISOString()};
 await route.fulfill({contentType:'application/json',body:JSON.stringify(data)});
 });
 await page.goto('http://127.0.0.1:19057/ui/credentials');
 await page.getByRole('button',{name:'诊断',exact:true}).first().click();
 await page.getByText('模型目录对比',{exact:true}).waitFor();
 assert((await page.locator('body').innerText()).includes('仅 IDE 目录出现 Claude'));
 await page.getByRole('button',{name:'查询 IDE / CLI 目录',exact:true}).click();
 await page.getByText(/本次查询失败：查询超时/).waitFor();
 const text=await page.locator('body').innerText();
 assert(text.includes('上次成功结果'));assert(text.includes('本次模型状态未知'));assert(text.includes('历史查询环境不同'));assert(text.includes('账号配置已变化'));assert.equal(runs,1);
 await page.getByText('查看模型 ID',{exact:true}).last().click();assert((await page.locator('body').innerText()).includes('other-model'));
 await page.setViewportSize({width:390,height:844});assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth));assert.deepEqual(errors,[]);
 console.log(JSON.stringify({passed:true,checks:['report on account modal','IDE-only Claude difference','manual POST','failure retains last successful catalog','unknown versus absent','changed context and revision','model IDs expandable','mobile layout'],pageErrors:errors}));
}finally{await browser.close()}})().catch(e=>{console.error(e);process.exit(1)});
