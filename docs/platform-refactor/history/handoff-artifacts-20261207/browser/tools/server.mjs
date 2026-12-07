import http from 'node:http';
import { createWriteStream, existsSync, readFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { resolve, extname, sep, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createMockApi } from './responses.mjs';
import { ADMIN_KEY, MOCK_SOURCE, PAGE_PATHS } from './fixtures.mjs';
import { sourceRepo } from './source-defaults.mjs';
export function browserCase(req) {
 try {return new URL(req.headers.referer||'http://127.0.0.1/').searchParams.get('g6case')||'normal'}catch{return 'normal'}
}
export function createMockServer({dist=resolve(sourceRepo,'ui/dist'),logs=resolve(dirname(fileURLToPath(import.meta.url)),'run-logs')}={}) {
 const ownedRoot=resolve(sourceRepo,'target/platform-refactor-validation/g6-final-browser');
 if(resolve(dist)!==resolve(sourceRepo,'ui/dist'))throw new Error('Serve only the real worktree ui/dist');
 if(resolve(logs)!==ownedRoot&&!resolve(logs).startsWith(ownedRoot+sep))throw new Error('Logs must stay within the owned worktree validation directory');
 mkdirSync(logs,{recursive:true,mode:0o700});
 const requests=createWriteStream(resolve(logs,'requests.jsonl'),{flags:'a',mode:0o600});
 const errors=createWriteStream(resolve(logs,'errors.jsonl'),{flags:'a',mode:0o600});
 const clientErrors=createWriteStream(resolve(logs,'client-errors.jsonl'),{flags:'a',mode:0o600});
 const api=createMockApi();
 const emit=(stream,value)=>stream.write(JSON.stringify({at:new Date().toISOString(),mockSource:MOCK_SOURCE,...value})+'\n');
 const sourceHeader={'x-g6-mock-source':MOCK_SOURCE,'cache-control':'no-store'};
 const json=(res,status,data)=>{res.writeHead(status,{...sourceHeader,'content-type':'application/json; charset=utf-8'});res.end(JSON.stringify(data));};
 const injection=`<script>localStorage.setItem('adminApiKey',${JSON.stringify(ADMIN_KEY)});window.__G6_MOCK_SOURCE__=${JSON.stringify(MOCK_SOURCE)};(()=>{const report=(data)=>fetch('/__mock/client-errors',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({...data,page:location.pathname+location.search})}).catch(()=>{});addEventListener('error',e=>report({kind:'error',message:e.message,file:e.filename,line:e.lineno}));addEventListener('unhandledrejection',e=>report({kind:'unhandledrejection',message:String(e.reason?.message||e.reason)}));for(const level of ['error','warn']){const original=console[level].bind(console);console[level]=(...args)=>{original(...args);report({kind:'console-'+level,message:args.map(x=>typeof x==='string'?x:JSON.stringify(x)).join(' ')})}};document.addEventListener('DOMContentLoaded',()=>{const b=document.createElement('div');b.id='g6-mock-banner';b.textContent='G6 本地合成 mock · 无真实账号/上游';b.style.cssText='position:fixed;bottom:4px;right:8px;z-index:99999;background:#172033;color:#fff;padding:3px 7px;border-radius:4px;font:11px monospace;pointer-events:none';document.body.append(b)});})();</script>`;
 const readBody=async(req)=>{let text='';for await(const chunk of req){text+=chunk;if(text.length>4*1024*1024)throw Object.assign(new Error('body too large'),{statusCode:413})}if(!text)return {};try{return JSON.parse(text)}catch{throw Object.assign(new Error('invalid JSON body'),{statusCode:400})}};
 const server=http.createServer(async(req,res)=>{
  const url=new URL(req.url,'http://127.0.0.1'),method=req.method||'GET';
  try {
   if(url.pathname==='/__mock/client-errors'&&method==='POST'){const body=await readBody(req);emit(clientErrors,body);return json(res,200,{accepted:true,mockSource:MOCK_SOURCE})}
   if(url.pathname==='/__mock/manifest'){return json(res,200,{source:MOCK_SOURCE,synthetic:true,upstreamCalls:0,pages:PAGE_PATHS,fixtureGeneratedAt:api.state.generatedAt,logs})}
   if(url.pathname==='/__mock/fixture'){return json(res,200,api.handle('GET','/api/admin/config/export').data)}
   if(url.pathname==='/__mock/calls'){return json(res,200,{calls:api.calls})}
   if(url.pathname==='/__mock/state'){return json(res,200,{models:api.state.models,prices:api.state.prices,cleanup:api.state.cleanup||null})}
   if(url.pathname.startsWith('/api/')){
    if(!url.pathname.startsWith('/api/admin/')){emit(errors,{kind:'unimplemented-api',method,url:req.url});return json(res,404,{error:'Only synthetic /api/admin routes exist',mockSource:MOCK_SOURCE})}
    const body=['GET','HEAD'].includes(method)?{}:await readBody(req);
    const selectedCase=browserCase(req);
    const result=api.handle(method,req.url,body,{case:selectedCase});
    const evidenceBody=url.pathname==='/api/admin/model-capabilities/manual'?{platform:body.platform,model:body.model,listed:body.listed,pricing:body.pricing}:url.pathname.startsWith('/api/admin/usage-records/cleanup/')?body:undefined;
    emit(requests,{method,url:req.url,status:result.status,platform:url.searchParams.get('platform'),case:selectedCase,body:evidenceBody,routeSource:'responses.mjs'});
    if(result.status>=400)emit(errors,{kind:'api-response',method,url:req.url,status:result.status,error:result.data.error});
    return json(res,result.status,result.data);
   }
   if(method!=='GET'&&method!=='HEAD')return json(res,405,{error:'Static files are read only',mockSource:MOCK_SOURCE});
   if(url.pathname==='/') {res.writeHead(302,{...sourceHeader,location:'/ui/overview'});return res.end()}
   const decoded=decodeURIComponent(url.pathname);
   if(!decoded.startsWith('/ui/'))return json(res,404,{error:'Unknown path',mockSource:MOCK_SOURCE});
   const relative=decoded.slice('/ui/'.length),file=resolve(dist,relative);
   if(file!==resolve(dist)&&!file.startsWith(resolve(dist)+sep))return json(res,403,{error:'Invalid static path',mockSource:MOCK_SOURCE});
   const asset=extname(file)!=='';
   if(asset&&extname(file)!=='.html'&&existsSync(file)){
    const types={'.js':'text/javascript; charset=utf-8','.css':'text/css; charset=utf-8','.svg':'image/svg+xml','.png':'image/png','.ico':'image/x-icon','.woff2':'font/woff2','.json':'application/json'};
    res.writeHead(200,{...sourceHeader,'content-type':types[extname(file)]||'application/octet-stream'});return res.end(method==='HEAD'?undefined:readFileSync(file));
   }
   if(asset&&relative!=='index.html')return json(res,404,{error:'Missing mock static asset',mockSource:MOCK_SOURCE});
   const html=readFileSync(resolve(dist,'index.html'),'utf8').replace('<head>','<head>'+injection);
   res.writeHead(200,{...sourceHeader,'content-type':'text/html; charset=utf-8','content-security-policy':"default-src 'self'; connect-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; object-src 'none'; base-uri 'self'"});
   res.end(method==='HEAD'?undefined:html);
  } catch(error) {emit(errors,{kind:'server-error',method,url:req.url,error:String(error)});if(!res.headersSent)json(res,error.statusCode||500,{error:'Synthetic mock failure',detail:String(error),mockSource:MOCK_SOURCE});else res.end();}
 });
 return {server,api,logs,closeLogs(){requests.end();errors.end();clientErrors.end();}};
}
if(process.argv[1]&&resolve(process.argv[1])===fileURLToPath(import.meta.url)) {
 const port=Number(process.env.G6_MOCK_PORT||39486);
 if(!Number.isInteger(port)||port<1024||port>65535)throw new Error('G6_MOCK_PORT must be an unprivileged local port');
 const dist=resolve(process.env.G6_MOCK_DIST||resolve(sourceRepo,'ui/dist'));
 if(!existsSync(resolve(dist,'index.html')))throw new Error(`Missing dist/index.html: ${dist}`);
 const {server,api,logs,closeLogs}=createMockServer({dist});
 server.once('error',error=>{console.error(error);closeLogs();process.exitCode=1});
 server.listen(port,'127.0.0.1',()=>{const manifest={pid:process.pid,host:'127.0.0.1',port,dist,logs,source:MOCK_SOURCE,synthetic:true,upstreamCalls:0,generatedAt:api.state.generatedAt};writeFileSync(resolve(logs,'server.json'),JSON.stringify(manifest,null,2)+'\n',{mode:0o600});console.log(JSON.stringify(manifest));});
 const stop=()=>server.close(()=>{closeLogs();process.exit(0)});
 process.once('SIGINT',stop);process.once('SIGTERM',stop);
}
