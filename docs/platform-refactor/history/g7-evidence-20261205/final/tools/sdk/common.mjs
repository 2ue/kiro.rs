import { dirname,resolve,sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
export const RUNTIME_ROOT=resolve(dirname(fileURLToPath(import.meta.url)),'../runtime');
export function ownedPath(value,name='path') {const path=resolve(value);if(!path.startsWith(RUNTIME_ROOT+sep))throw new Error(`${name} must be owned under ${RUNTIME_ROOT}`);return path;}
export const SOURCE='platform-refactor-g7-sdk-synthetic-v1';
export const DEFAULT_JS_SDK='/Users/yuanfeijie/.volta/tools/image/packages/@enderfga/claw-orchestrator/lib/node_modules/@enderfga/claw-orchestrator/node_modules/@google/genai';
export const JS_SDK=process.env.G7_JS_SDK_PATH||DEFAULT_JS_SDK;
export function jsSdkIdentity(value=JS_SDK) {
 const path=resolve(value),metadata=JSON.parse(readFileSync(resolve(path,'package.json'),'utf8'));
 if(metadata.name!=='@google/genai'||typeof metadata.version!=='string')throw new Error('Explicit JS SDK path must contain @google/genai package metadata');
 return {name:metadata.name,version:metadata.version,path,packageSha256:createHash('sha256').update(readFileSync(resolve(path,'package.json'))).digest('hex'),entrySha256:createHash('sha256').update(readFileSync(resolve(path,'dist/node/index.mjs'))).digest('hex')};
}
export const GEMINI_CLI='/Users/yuanfeijie/.volta/tools/image/packages/@google/gemini-cli/lib/node_modules/@google/gemini-cli/bundle/gemini.js';
export const SCENARIOS=['normal','stream','tool','failover','posterror','heartbeat','cli-tool'];
export function localUrl(value,name='url') {
 const url=new URL(value);
 if(url.protocol!=='http:'||url.hostname!=='127.0.0.1'||url.username||url.password||!url.port)throw new Error(`${name} must be explicit http://127.0.0.1:PORT`);
 return url.toString().replace(/\/$/,'');
}
export function synthetic(value,name='key') {if(!String(value).startsWith('synthetic-'))throw new Error(`${name} must use synthetic- prefix`);return value;}
export function options(extra={}) {return parseArgs({options:{'base-url':{type:'string'},'mock-url':{type:'string'},'request-key':{type:'string'},'admin-key':{type:'string'},model:{type:'string',default:'gemini-g7-synthetic'},out:{type:'string'},versions:{type:'string',default:'v1beta,v1'},...extra},strict:true}).values;}
export function validateOptions(opts) {
 for(const key of ['base-url','mock-url','request-key','admin-key','out'])if(!opts[key])throw new Error(`--${key} required`);
 opts['base-url']=localUrl(opts['base-url'],'base-url');opts['mock-url']=localUrl(opts['mock-url'],'mock-url');
 opts.out=ownedPath(opts.out,'out');
 synthetic(opts['request-key'],'request-key');synthetic(opts['admin-key'],'admin-key');
 if(/\/(v1beta|v1)\/?$/.test(new URL(opts['base-url']).pathname))throw new Error('base-url is route root without API version');
 const versions=opts.versions.split(',');if(!versions.every(v=>['v1beta','v1'].includes(v)))throw new Error('versions only v1beta,v1');
 return opts;
}
export async function control(opts,scenario,id) {
 const response=await fetch(opts['mock-url']+'/__g7/control',{method:'POST',headers:{'content-type':'application/json','x-g7-control-key':opts['admin-key']},body:JSON.stringify({scenario,runId:id}),signal:AbortSignal.timeout(5000)});
 const result=await response.json();if(!response.ok)throw new Error(`mock control ${response.status}: ${JSON.stringify(result)}`);return result;
}
export async function events(opts) {
 const response=await fetch(opts['mock-url']+'/__g7/events',{headers:{'x-g7-control-key':opts['admin-key']},signal:AbortSignal.timeout(5000)});
 const result=await response.json();if(!response.ok)throw new Error(`mock events ${response.status}`);return result;
}
export function assertFailover(evidence) {
 const requests=evidence.events.filter(e=>e.kind==='request'&&/generateContent|streamGenerateContent/.test(e.action||''));
 const first=requests.find(r=>r.outcome==='pre-output-503'),success=requests.find(r=>r.outcome==='failover-success');if(!first||!success||requests.indexOf(first)>=requests.indexOf(success)||first.accountHash===success.accountHash)throw new Error('failover must record pre-output503 then successful different account key hash');
 return requests.map(r=>({accountHash:r.accountHash,outcome:r.outcome,at:r.at}));
}
export async function prepareFailover(opts) {
 const base=new URL(opts['base-url']).origin+'/api/admin';
 const headers={'authorization':`Bearer ${opts['admin-key']}`,'x-api-key':opts['admin-key'],'content-type':'application/json'};
 const response=await fetch(base+'/accounts?platform=gemini',{headers,signal:AbortSignal.timeout(5000)});
 if(!response.ok)throw new Error(`Failover admin accounts ${response.status}`);
 const data=await response.json(),accounts=(data.accounts||[]).filter(a=>a.platform==='gemini'&&a.baseUrl?.replace(/\/$/,'')===opts['mock-url']);
 if(accounts.length<2)throw new Error('Failover needs >=2 synthetic Gemini accounts at exact mock-url');
 for(const account of accounts)for(const operation of ['cooldown/clear','auto-disabled/clear']){const result=await fetch(`${base}/accounts/${account.id}/${operation}`,{method:'POST',headers,body:'{}',signal:AbortSignal.timeout(5000)});if(!result.ok)throw new Error(`Failover reset ${account.id} ${operation}: ${result.status}`);}
 return accounts.map(a=>a.id);
}
