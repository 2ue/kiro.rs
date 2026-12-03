const {chromium}=require('/tmp/sub2api-cache-browser/node_modules/playwright-core');
const fs=require('node:fs');const assert=require('node:assert/strict');
(async()=>{
 const browser=await chromium.launch({executablePath:'/Applications/Google Chrome Dev.app/Contents/MacOS/Google Chrome Dev',headless:true});
 try{
 const page=await browser.newPage({viewport:{width:1440,height:1100}}),errors=[],saves=[],previews=[];
 let config=JSON.parse(fs.readFileSync('tmp/request-screening-validation/runtime-defaults.json','utf8'));
 page.on('pageerror',e=>errors.push(e.message));page.on('dialog',d=>d.accept());
 await page.addInitScript(()=>localStorage.setItem('adminApiKey','local-mock-key'));
 await page.route('**/api/admin/**',async route=>{
  const req=route.request(),path=new URL(req.url()).pathname.replace('/api/admin','');const send=(data,status=200)=>route.fulfill({status,contentType:'application/json',body:JSON.stringify(data)});
  if(path==='/config/runtime'){if(req.method()==='PUT'){saves.push(req.postDataJSON());config={...config,...saves.at(-1)}}return send(config)}
  if(path==='/config/request-screening/preview'){
   const payload=req.postDataJSON();previews.push(payload);
   if(payload.config.rules.some(r=>r.patterns?.includes('(')))return send({error:'invalid regex'},400);
   return send({hits:payload.body.messages?.length?[{rule:'fixture-custom',action:'block',source:'current_user',matchKind:'keywords',count:1}]:[],blocked:!!payload.body.messages?.length,note:'mock transport; matching verified by Rust tests'});
  }
  if(path==='/config/load-balancing')return send({mode:'balanced'});if(path==='/system/version')return send({version:'0.0.277'});if(path==='/model-capabilities')return send({models:[]});if(path==='/credentials')return send({credentials:[]});return send({});
 });
 const open=async()=>{await page.goto((process.env.PREVIEW_URL||'http://127.0.0.1:19055')+'/ui/runtime');await page.getByRole('tab',{name:/请求筛查/}).click()};
 const save=async()=>{await page.getByRole('button',{name:'保存配置',exact:true}).click();await page.waitForTimeout(150)};
 const choice=async(label,name)=>{await page.getByRole('combobox',{name:label,exact:true}).click();await page.getByRole('option',{name,exact:true}).click()};
 const blur=async()=>page.getByRole('textbox',{name:'规则名称',exact:true}).focus();
 await open();assert.equal(await page.getByRole('list',{name:'筛查规则列表'}).getByRole('listitem').count(),16);
 await page.getByRole('button',{name:'新增规则',exact:true}).click();await page.getByRole('textbox',{name:'规则名称',exact:true}).fill('自定义拦截');
 await page.getByRole('textbox',{name:'关键词组合',exact:true}).fill('星云 | 黑洞\n启动 | 开启');await blur();await choice('规则动作','拦截');
 await page.getByRole('textbox',{name:'排除词或短语',exact:true}).fill('说明文档\n模拟测试');await blur();
 await save();let custom=saves.at(-1).requestScreening.rules.find(r=>r.name==='自定义拦截');assert.deepEqual(custom.keywordGroups,[['星云','黑洞'],['启动','开启']]);assert.equal(custom.action,'block');assert.deepEqual(custom.exclusions,['说明文档','模拟测试']);
 await open();await page.getByRole('listitem').filter({hasText:'自定义拦截'}).click();assert.equal(await page.getByRole('textbox',{name:'关键词组合',exact:true}).inputValue(),'星云 | 黑洞\n启动 | 开启');
 await page.getByRole('textbox',{name:'试测请求JSON',exact:true}).fill(JSON.stringify({messages:[{role:'user',content:'启动星云'}]}));await blur();await page.getByRole('button',{name:'试测规则草稿',exact:true}).click();await page.getByLabel('试测结果',{exact:true}).filter({hasText:'fixture-custom'}).waitFor();assert.equal(previews.at(-1).body.messages[0].content,'启动星云');
 await page.getByText('粘贴批量编辑 / JSON导入导出',{exact:true}).click();
 await page.getByRole('textbox',{name:'粘贴规则文本',exact:true}).fill('新词甲\n新词乙');await blur();await page.getByRole('button',{name:'校验并加入草稿',exact:true}).click();await save();custom=saves.at(-1).requestScreening.rules.find(r=>r.id===custom.id);assert.deepEqual(custom.keywordGroups.at(-1),['新词甲','新词乙']);
 await choice('粘贴模式','完整规则JSON');await page.getByRole('textbox',{name:'粘贴规则文本',exact:true}).fill(JSON.stringify({rules:[{...custom,name:'JSON替换规则'},{...custom,id:'imported-rule',name:'JSON新增规则'}]}));await blur();await page.getByRole('button',{name:'校验并加入草稿',exact:true}).click();await page.getByRole('button',{name:'确认导入到草稿',exact:true}).waitFor();
 assert.equal(await page.getByRole('listitem').filter({hasText:'JSON新增规则'}).count(),0);await page.getByRole('button',{name:'确认导入到草稿',exact:true}).click();await save();fs.writeFileSync('tmp/request-screening-validation/browser-debug-editable.json',JSON.stringify({saves:saves.map(s=>s.requestScreening.rules.map(r=>({id:r.id,name:r.name}))),previews:previews.map(p=>({ids:p.config.rules.map(r=>r.id)})),body:await page.locator('body').innerText()},null,2));assert.equal(saves.at(-1).requestScreening.rules.length,18);
 await page.getByRole('button',{name:'删除当前规则',exact:true}).click();await save();assert.equal(saves.at(-1).requestScreening.rules.length,17);assert(!saves.at(-1).requestScreening.rules.some(r=>r.id===custom.id));
 const downloaded=page.waitForEvent('download');await page.getByRole('button',{name:'导出全部规则JSON',exact:true}).click();const download=await downloaded;await download.saveAs('tmp/request-screening-validation/export-'+(process.env.CHECK_BRANCH||'main')+'.json');assert.equal(JSON.parse(fs.readFileSync('tmp/request-screening-validation/export-'+(process.env.CHECK_BRANCH||'main')+'.json')).rules.length,17);
 await choice('添加规则模板','不受限制的模式与身份覆盖');await page.waitForFunction(() => document.querySelectorAll('[aria-label="筛查规则列表"] button').length === 18);
 await page.setViewportSize({width:390,height:844});await page.waitForTimeout(200);assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);assert.deepEqual(errors,[]);
 fs.writeFileSync(process.env.REPORT||'tmp/request-screening-validation/main-browser-editable.json',JSON.stringify({passed:true,checks:['independent screening tab','16 editable off templates','add rule and AND/OR keyword groups','exclude phrases','actions saved and refresh restored','draft preview sends correct JSON','plain text paste appends one OR group','JSON prevalidation and confirm before replace/add','delete only selected rule','JSON export contains current rules','add template copy','390px no overflow'],pageErrors:errors,savedRuleCounts:saves.map(s=>s.requestScreening.rules.length),previewCalls:previews.length},null,2)+'\n');console.log('EDITABLE_SCREENING_BROWSER_PASS');
 }finally{await browser.close()}
})().catch(e=>{console.error(e);process.exit(1)});
