const {chromium}=require(process.env.PLAYWRIGHT_CORE || 'playwright-core');
const fs=require('fs');const assert=require('node:assert/strict');
(async()=>{
 const browser=await chromium.launch({executablePath:'/Applications/Google Chrome Dev.app/Contents/MacOS/Google Chrome Dev',headless:true});
 try {
 const page=await browser.newPage({viewport:{width:1440,height:1000}});const errors=[],pushes=[],queries=[];let firstFailures=true,idsDelay=0,interruptNext=false;
 const create=(id,extra={})=>({id,status:'stored',authMethod:'social',email:`stock-${id}@example.test`,authRegion:'us-east-1',hasProxy:false,refreshFailureCount:0,source:'本地模拟',group:id%2?'批次A':'批次B',createdAt:'2026-12-01T00:00:00Z',updatedAt:'2026-12-01T00:00:00Z',...extra});
 let inventory=[...Array.from({length:230},(_,i)=>create(i+1)),create(500,{status:'invalid'}),create(900,{status:'pushed',pool:{credentialId:1900,exists:true,disabled:false}})];
 page.on('pageerror',e=>errors.push(e.message));
 await page.addInitScript(()=>localStorage.setItem('adminApiKey','local-mock-key'));
 const filtered=(url,selectable=false)=>inventory.filter(i=>i.status!=='pushed'&&(!selectable||['stored','invalid'].includes(i.status))&&(!url.searchParams.get('status')||i.status===url.searchParams.get('status'))&&(!url.searchParams.get('group')||i.group===url.searchParams.get('group'))&&(!url.searchParams.get('q')||i.email.includes(url.searchParams.get('q'))||('#'+i.id)===url.searchParams.get('q'))).sort((a,b)=>b.id-a.id);
 await page.route('**/api/admin/**',async route=>{
  const req=route.request(),url=new URL(req.url()),path=url.pathname.replace('/api/admin','');const send=(data,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(data)});
  if(path==='/config/load-balancing')return send({mode:'balanced'});
  if(path==='/system/version')return send({version:'0.0.276'});
  if(path==='/proxy-resources')return send({resources:[]});
  if(path==='/model-capabilities')return send({models:[]});
  if(path==='/credentials')return send({credentials:[]});
  if(path==='/inventory/groups')return send({groups:[{name:'批次A',total:115,stored:115,invalid:0,pushing:0,pushed:0},{name:'批次B',total:116,stored:115,invalid:1,pushing:0,pushed:0}]});
  if(path==='/inventory/ids'){queries.push(Object.fromEntries(url.searchParams));const data=filtered(url,true);await new Promise(r=>setTimeout(r,idsDelay));return send({ids:data.map(i=>i.id),total:data.length,truncated:false})}
  if(path==='/inventory'){
   const data=filtered(url),pageNo=Number(url.searchParams.get('page')||1),limit=Number(url.searchParams.get('limit')||20);const live=inventory.filter(i=>i.status!=='pushed');
   return send({page:pageNo,limit,total:data.length,totalPages:Math.ceil(data.length/limit),items:data.slice((pageNo-1)*limit,pageNo*limit),counts:{total:live.length,stored:live.filter(i=>i.status==='stored').length,invalid:live.filter(i=>i.status==='invalid').length,pushing:live.filter(i=>i.status==='pushing').length,pushed:0},summary:{accounts:data.length,unchecked:data.length,exhausted:0,remaining:0,usageLimit:0,bySubscription:[],authKinds:['social']},renewal:{enabled:true,scanIntervalSecs:60,minIntervalSecs:3600,maxPerPass:200,tokenRefreshMaxRpm:60}})
  }
  if(path==='/inventory/push'){
   const payload=req.postDataJSON();pushes.push(payload);if(interruptNext){interruptNext=false;return route.fulfill({status:200,contentType:'application/x-ndjson',body:JSON.stringify({type:'progress',progress:{total:payload.ids.length,completed:0,success:0,skipped:0,failed:0,currentIndex:1,phase:'pushing'}})+'\n'})}const failThis=firstFailures;firstFailures=false;
   const results=payload.ids.map(id=>{
    if(failThis&&id===225)return {id,ok:false,message:'模拟刷新失败'};
    if(failThis&&id===224)return {id,ok:false,deferred:true,message:'模拟刷新限流'};
    if(failThis&&id===223){inventory=inventory.map(i=>i.id===id?{...i,status:'pushing'}:i);return {id,ok:false,credentialId:10000+id,message:'号池已创建，库存状态待核对'}}
    inventory=inventory.map(i=>i.id===id?{...i,status:'pushed',pool:{credentialId:10000+id,exists:true,disabled:false}}:i);return {id,ok:true,credentialId:10000+id};
   });
   const succeeded=results.filter(i=>i.ok).length,deferred=results.filter(i=>i.deferred).length,failed=results.length-succeeded-deferred;
   const frames=results.flatMap((_,index)=>({type:'progress',progress:{total:results.length,completed:index+1,success:results.slice(0,index+1).filter(i=>i.ok).length,failed:results.slice(0,index+1).filter(i=>!i.ok&&!i.deferred).length,skipped:results.slice(0,index+1).filter(i=>i.deferred).length,currentIndex:index+1,phase:'pushing'}}));
   frames.push({type:'result',result:{total:results.length,succeeded,failed,deferred,items:results}});
   await new Promise(r=>setTimeout(r,30));return route.fulfill({status:200,contentType:'application/x-ndjson',body:frames.map(f=>JSON.stringify(f)).join('\n')+'\n'});
  }
  return send({});
 });

 await page.goto((process.env.UI_CHECK_BASE||'http://127.0.0.1:19051')+'/ui/inventory');
 const quick=n=>page.getByRole('button',{name:`快捷推送 ${n} 个`,exact:true});
 await quick(200).click();let modal=page.getByRole('dialog');await modal.waitFor();
 const count=()=>modal.getByRole('spinbutton',{name:'本次推送数量',exact:true});
 await page.waitForTimeout(400);assert.equal(pushes.length,0);assert.equal(await count().inputValue(),'200');
 await count().fill('0');assert.equal(await modal.getByRole('button',{name:'推送到账号池',exact:true}).isDisabled(),true);
 await count().fill('3');await modal.getByText('当前筛选有 230 个候选，将按排序推送前 3 个。',{exact:true}).waitFor();
 await modal.getByRole('button',{name:'取消',exact:true}).click();assert.equal(pushes.length,0);
 await quick(200).click();modal=page.getByRole('dialog');assert.equal(await count().inputValue(),'200');await count().fill('3');
 const field=name=>modal.locator('label').filter({hasText:new RegExp('^'+name+'$')}).locator('..').locator('input');
 await field('默认优先级').fill('12');await modal.getByRole('button',{name:'推送到账号池',exact:true}).click();
 await modal.getByRole('button',{name:'完成',exact:true}).waitFor();assert.equal(pushes.length,1);assert.equal(pushes[0].ids.length,3);assert.equal(pushes[0].parallelByProxy,false);assert.equal(pushes[0].defaults.priority,12);
 await modal.getByRole('button',{name:'完成',exact:true}).click();await quick(3).waitFor();await page.reload();await quick(3).click();modal=page.getByRole('dialog');
 assert.equal(await count().inputValue(),'3');assert.equal(await field('默认优先级').inputValue(),'12');
 await count().fill('25');await page.waitForTimeout(300);assert.equal(pushes.length,1);
 await modal.getByRole('button',{name:'推送到账号池',exact:true}).click();await modal.getByRole('button',{name:'完成',exact:true}).waitFor();
 assert.deepEqual(pushes.slice(1).map(p=>p.ids.length),[20,5]);await modal.getByText('处理进度：已完成 25 / 25',{exact:false}).waitFor();
 await modal.getByRole('button',{name:'完成',exact:true}).click();await quick(25).waitFor();
 await page.getByRole('checkbox',{name:'选择库存账号 #500',exact:true}).click();await page.getByRole('button',{name:'推送已选（1）',exact:true}).click();modal=page.getByRole('dialog');
 assert.equal(await count().count(),0);assert.equal(pushes.length,3);await modal.getByRole('button',{name:'推送到账号池',exact:true}).click();await modal.getByRole('button',{name:'完成',exact:true}).waitFor();
 assert.deepEqual(pushes.at(-1).ids,[500]);await modal.getByRole('button',{name:'完成',exact:true}).click();await quick(25).click();modal=page.getByRole('dialog');
 await page.setViewportSize({width:390,height:844});assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);assert.deepEqual(errors,[]);
 await page.screenshot({path:'tmp/inventory-quick-confirm/'+process.env.CHECK_BRANCH+'-mobile.png'});
 fs.writeFileSync('tmp/inventory-quick-confirm/'+process.env.CHECK_BRANCH+'-browser.json',JSON.stringify({passed:true,pageErrors:errors,checks:['open sends no push request','cancel sends no accounts','editable count and invalid count blocked','confirm uses count and parameters','reload remembers settings','increase from 3 to 25 uses full candidates','25 accounts split 20/5 with continuous progress','manual selected account unaffected','mobile no overflow'],pushes:pushes.map(p=>({count:p.ids.length,parallelByProxy:p.parallelByProxy}))},null,2)+'\n');console.log('INVENTORY_QUICK_CONFIRM_PASS');
 } finally {await browser.close()}
})().catch(e=>{console.error(e);process.exit(1)});
