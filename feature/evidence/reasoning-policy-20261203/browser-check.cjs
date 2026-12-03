const { chromium } = require(process.env.PLAYWRIGHT_CORE || '/tmp/sub2api-cache-browser/node_modules/playwright-core');
const fs = require('node:fs');
const assert = require('node:assert/strict');
(async () => {
 const browser = await chromium.launch({executablePath:'/Applications/Google Chrome Dev.app/Contents/MacOS/Google Chrome Dev',headless:true});
 try {
  const page = await browser.newPage({viewport:{width:1440,height:1000}});
  const errors=[], saves=[];
  let config=JSON.parse(fs.readFileSync(process.env.CONFIG_FIXTURE || 'tmp/reasoning-policy-validation/runtime-defaults.json','utf8'));
  delete config.forceHideThinking; delete config.reasoningExtractionGuard;
  page.on('pageerror',e=>errors.push(e.message));
  await page.addInitScript(()=>localStorage.setItem('adminApiKey','local-mock-key'));
  await page.route('**/api/admin/**',route=>{
   const req=route.request(),path=new URL(req.url()).pathname.replace('/api/admin','');
   const send=data=>route.fulfill({status:200,contentType:'application/json',body:JSON.stringify(data)});
   if(path==='/config/runtime'){
    if(req.method()==='PUT'){const payload=req.postDataJSON();saves.push(payload);config={...config,...payload};}
    return send(config);
   }
   if(path==='/config/load-balancing')return send({mode:'balanced'});
   if(path==='/system/version')return send({version:'0.0.277'});
   if(path==='/model-capabilities')return send({models:[]});
   if(path==='/credentials')return send({credentials:[]});
   return send({});
  });
  const open=async()=>{await page.goto((process.env.PREVIEW_URL||'http://127.0.0.1:19055')+'/ui/runtime');await page.getByRole('tab',{name:/接口兼容/}).click({timeout:10000}).catch(async e=>{fs.writeFileSync('tmp/reasoning-policy-validation/browser-debug.txt',JSON.stringify({url:page.url(),body:await page.locator('body').innerText(),errors},null,2));throw e;});};
  const toggle=label=>page.getByText(label,{exact:true}).locator('../..').getByRole('switch');
  const mode=()=>page.getByText('思考索取判断标准',{exact:true}).locator('..').getByRole('combobox');
  const save=()=>page.getByRole('button',{name:/保存配置/});
  await open();
  assert.equal(await toggle('强制隐藏思考文本').getAttribute('aria-checked'),'false');
  assert.equal(await toggle('拒绝索要内部思考').getAttribute('aria-checked'),'false');
  assert.equal(await mode().isDisabled(),true);
  await toggle('强制隐藏思考文本').click(); await toggle('拒绝索要内部思考').click();
  assert.equal(await mode().isDisabled(),false);
  await mode().click();await page.getByRole('option',{name:'扩展识别推理轨迹',exact:true}).click();
  await save().click();await page.getByText('配置已保存，新请求立即生效',{exact:true}).waitFor();
  assert.equal(saves.at(-1).forceHideThinking,true);
  assert.deepEqual(saves.at(-1).reasoningExtractionGuard,{enabled:true,mode:'extended'});
  await open();assert.equal(await toggle('强制隐藏思考文本').getAttribute('aria-checked'),'true');
  assert.equal(await toggle('拒绝索要内部思考').getAttribute('aria-checked'),'true');
  assert.match(await mode().innerText(),/扩展识别/);
  await mode().click();await page.getByRole('option',{name:'明确索取内部思考（推荐）',exact:true}).click();
  await toggle('拒绝索要内部思考').click();await save().click();await page.waitForTimeout(200);
  assert.equal(saves.at(-1).forceHideThinking,true);
  assert.deepEqual(saves.at(-1).reasoningExtractionGuard,{enabled:false,mode:'explicit'});
  await page.setViewportSize({width:390,height:844});
  await page.waitForTimeout(300); const layout=await page.evaluate(()=>({width:innerWidth,scroll:document.documentElement.scrollWidth,overflow:[...document.querySelectorAll('*')].filter(e=>e.getBoundingClientRect().right>innerWidth+2).map(e=>({tag:e.tagName,cls:e.className,text:(e.textContent||'').slice(0,100),width:e.getBoundingClientRect().width})).slice(-15)})); fs.writeFileSync('tmp/reasoning-policy-validation/browser-layout.json',JSON.stringify(layout,null,2)); assert.equal(layout.scroll>layout.width,false);
  assert.deepEqual(errors,[]);
  fs.writeFileSync(process.env.REPORT||'tmp/reasoning-policy-validation/main-browser.json',JSON.stringify({passed:true,pageErrors:errors,checks:['old configuration defaults off','mode disabled with guard off','independent switches','extended mode saved','refresh preserves settings','explicit mode and disabled guard saved','mobile no overflow'],saves:saves.map(s=>({forceHideThinking:s.forceHideThinking,reasoningExtractionGuard:s.reasoningExtractionGuard}))},null,2)+'\n');
  console.log('REASONING_POLICY_BROWSER_PASS');
 } finally {await browser.close();}
})().catch(error=>{console.error(error);process.exit(1)});
