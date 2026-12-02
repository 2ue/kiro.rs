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

 await page.addInitScript(()=>{
  const original=window.fetch.bind(window);window.__pushPayloads=[];window.__pushGate=null;
  window.fetch=async(input,init)=>{
   const url=typeof input==='string'?input:input.url;
   if(!url.includes('/inventory/push'))return original(input,init);
   const payload=JSON.parse(init.body);window.__pushPayloads.push(payload);
   const encoder=new TextEncoder();
   const total=payload.ids.length;
   const frame=(completed,activeCount,currentIndex)=>JSON.stringify({type:'progress',progress:{total,completed,success:completed,skipped:0,failed:0,activeCount,currentIndex,phase:'pushing'}})+'\n';
   const body=new ReadableStream({async start(controller){
    controller.enqueue(encoder.encode(frame(0,payload.parallelByProxy?2:1,1)));
    await new Promise(resolve=>{window.__pushGate=resolve});
    controller.enqueue(encoder.encode(frame(total,0,null)));
    const items=payload.ids.map(id=>({id,ok:true,credentialId:10000+id}));
    controller.enqueue(encoder.encode(JSON.stringify({type:'result',result:{total,succeeded:total,failed:0,deferred:0,items}})+'\n'));controller.close();
   }});
   return new Response(body,{status:200,headers:{'content-type':'application/x-ndjson'}});
  };
 });
 const base=process.env.UI_CHECK_BASE||'http://127.0.0.1:19047';await page.goto(base+'/ui/inventory');
 await page.getByRole('button',{name:'快捷推送 200 个',exact:true}).waitFor();
 assert.equal(await page.getByRole('spinbutton',{name:'快捷推送数量',exact:true}).inputValue(),'200');
 assert.equal(await page.getByText('stock-900@example.test',{exact:true}).count(),0);
 // First click starts the default serial request; each batch must finish before the next starts.
 await page.getByRole('button',{name:'快捷推送 200 个',exact:true}).click();
 await page.getByText('正在推送第 1 / 200 个账号',{exact:true}).waitFor();
 assert.equal((await page.evaluate(()=>window.__pushPayloads))[0].parallelByProxy,false);
 assert.equal(await page.getByRole('button',{name:'取消',exact:true}).isDisabled(),true);
 assert.equal(await page.getByRole('button',{name:'推送中…',exact:true}).isDisabled(),true);
 await page.keyboard.press('Escape');assert.equal(await page.getByRole('dialog').count(),1);
 await page.screenshot({path:'tmp/inventory-proxy-push/'+process.env.CHECK_BRANCH+'-serial.png',fullPage:true});
 for(let batch=0;batch<10;batch++){
  await page.waitForFunction(n=>window.__pushPayloads.length===n&&typeof window.__pushGate==='function',batch+1);
  const current=await page.evaluate(()=>window.__pushPayloads);assert.equal(current.at(-1).ids.length,20);assert.equal(current.at(-1).parallelByProxy,false);
  await page.evaluate(()=>{const release=window.__pushGate;window.__pushGate=null;release()});
 }
 await page.getByRole('button',{name:'完成',exact:true}).waitFor();
 await page.getByText('处理进度：已完成 200 / 200',{exact:false}).waitFor();
 assert.equal((await page.evaluate(()=>window.__pushPayloads)).flatMap(p=>p.ids).length,200);
 await page.getByRole('button',{name:'完成',exact:true}).click();
 await page.getByRole('spinbutton',{name:'快捷推送数量',exact:true}).fill('3');
 await page.getByRole('button',{name:'修改参数',exact:true}).click();
 let modal=page.getByRole('dialog');await modal.waitFor();
 const checkbox=modal.getByRole('checkbox',{name:/按代理并发推送/});assert.equal(await checkbox.isChecked(),false);
 await checkbox.check();
 const field=(name)=>modal.locator('label').filter({hasText:new RegExp('^'+name+'$')}).locator('..').locator('input');
 await field('默认优先级').fill('12');
 await modal.getByRole('button',{name:'推送到账号池',exact:true}).click();
 await page.getByText('正在并发推送 2 个账号（不同代理）',{exact:true}).waitFor();
 const payload=(await page.evaluate(()=>window.__pushPayloads)).at(-1);assert.equal(payload.parallelByProxy,true);assert.equal(payload.ids.length,3);assert.equal(payload.defaults.priority,12);
 await page.screenshot({path:'tmp/inventory-proxy-push/'+process.env.CHECK_BRANCH+'-parallel.png',fullPage:true});
 await page.evaluate(()=>{const release=window.__pushGate;window.__pushGate=null;release()});
 await page.getByRole('button',{name:'完成',exact:true}).click();
 await page.reload();await page.getByRole('button',{name:'快捷推送 3 个',exact:true}).waitFor();
 await page.getByRole('button',{name:'修改参数',exact:true}).click();modal=page.getByRole('dialog');await modal.waitFor();
 assert.equal(await modal.getByRole('checkbox',{name:/按代理并发推送/}).isChecked(),false);
 assert.equal(await field('默认优先级').inputValue(),'12');
 await page.setViewportSize({width:390,height:844});
 assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
 await page.screenshot({path:'tmp/inventory-proxy-push/'+process.env.CHECK_BRANCH+'-mobile.png',fullPage:true});
 assert.deepEqual(errors,[]);
 fs.writeFileSync('tmp/inventory-proxy-push/'+process.env.CHECK_BRANCH+'-browser.json',JSON.stringify({passed:true,errors,checks:['default serial payload','incremental progress visible before result','running blocks duplicate submission and dismissal','200 accounts in ten sequential batches with continuous count','optional parallel payload and active count','quantity and parameters persist','parallel option resets to serial on reopening','pushed rows excluded','mobile no overflow'],backend:'mock NDJSON; proxy mutual exclusion verified separately by Rust executor tests'},null,2));
 console.log('INVENTORY_PROXY_BROWSER_PASS');
 } finally {await browser.close()}
})().catch(e=>{console.error(e);process.exit(1)});
