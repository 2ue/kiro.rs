import { disabledKeepalive } from './heartbeat-contract.mjs';
import assert from 'node:assert/strict';
import { mkdirSync,writeFileSync,readFileSync } from 'node:fs';
import { resolve,dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { spawn } from 'node:child_process';
import { SOURCE,GEMINI_CLI,ownedPath,options,validateOptions,control,events,assertFailover,prepareFailover } from './common.mjs';
import { localCliSettings } from './cli-config.mjs';
const here=dirname(fileURLToPath(import.meta.url));
const opts=validateOptions(options({'cli-path':{type:'string',default:GEMINI_CLI},'cli-workspace':{type:'string'},timeout:{type:'string',default:'90'}}));
if(!opts['cli-workspace'])throw new Error('--cli-workspace required');opts['cli-workspace']=ownedPath(opts['cli-workspace'],'cli-workspace');
const workspace=resolve(opts['cli-workspace']);mkdirSync(workspace,{recursive:true,mode:0o700});mkdirSync(resolve(workspace,'.gemini'),{recursive:true,mode:0o700});writeFileSync(resolve(workspace,'.gemini/.env'),'# G7 owned synthetic fixture; stop parent env discovery\n',{mode:0o600});writeFileSync(resolve(workspace,'g7-fixture.txt'),'G7_SYNTHETIC_FILE_MARKER_4080\n',{mode:0o600});mkdirSync(opts.out,{recursive:true,mode:0o700});
const results=[];
async function runCli(version,scenario) {
 const dir=resolve(opts.out,`cli-${version}-${scenario}`),isolatedHome=resolve(dir,'isolated-home');mkdirSync(resolve(isolatedHome,'.gemini'),{recursive:true,mode:0o700});
 mkdirSync(resolve(dir,'temp'),{recursive:true,mode:0o700});
 const settings=localCliSettings(opts.model);
 writeFileSync(resolve(isolatedHome,'.gemini/settings.json'),JSON.stringify(settings,null,2)+'\n',{mode:0o600});writeFileSync(resolve(dir,'system-settings.json'),'{}\n');writeFileSync(resolve(dir,'system-defaults.json'),'{}\n');
 const env={PATH:process.env.PATH,LANG:'en_US.UTF-8',TERM:'dumb',CI:'1',NO_COLOR:'1',GEMINI_CLI_HOME:isolatedHome,GEMINI_CLI_NO_RELAUNCH:'true',GEMINI_CLI_SYSTEM_SETTINGS_PATH:resolve(dir,'system-settings.json'),GEMINI_CLI_SYSTEM_DEFAULTS_PATH:resolve(dir,'system-defaults.json'),GEMINI_API_KEY:opts['request-key'],GOOGLE_GEMINI_BASE_URL:opts['base-url'],GOOGLE_GENAI_API_VERSION:version,GEMINI_TELEMETRY_ENABLED:'false',GEMINI_TELEMETRY_LOG_PROMPTS:'false',GEMINI_TELEMETRY_USE_COLLECTOR:'false',G7_NETWORK_LOG:resolve(dir,'network.jsonl'),NODE_OPTIONS:`--require=${resolve(here,'cli-local-only.cjs')}`,XDG_CONFIG_HOME:resolve(isolatedHome,'xdg-config'),XDG_CACHE_HOME:resolve(isolatedHome,'xdg-cache'),TMPDIR:resolve(dir,'temp')};
 const prompt=scenario==='cli-tool'?`Use list_directory on ${workspace}, then read_file on ${resolve(workspace,'g7-fixture.txt')}; return the marker. Both are read only.`:'Reply to G7 synthetic acceptance. No tools unless requested by model response.';
 const args=[opts['cli-path'],'--model',opts.model,'--prompt',prompt,'--output-format','stream-json','--approval-mode','default'];
 writeFileSync(resolve(dir,'invocation.json'),JSON.stringify({source:SOURCE,node:process.execPath,args,cwd:workspace,environmentKeys:Object.keys(env),isolatedHome,version,scenario},null,2)+'\n');
 return await new Promise(resolveRun=>{const child=spawn(process.execPath,args,{cwd:workspace,env,stdio:['ignore','pipe','pipe'],detached:true});let stdout='',stderr='',timedOut=false;child.stdout.on('data',data=>stdout+=data);child.stderr.on('data',data=>stderr+=data);const signalOwned=signal=>{try{process.kill(-child.pid,signal);}catch(error){if(error.code!=='ESRCH')throw error;}};const timer=setTimeout(()=>{timedOut=true;signalOwned('SIGTERM');setTimeout(()=>signalOwned('SIGKILL'),2000).unref();},Number(opts.timeout)*1000);child.on('error',error=>stderr+=String(error));child.on('close',(code,signal)=>{clearTimeout(timer);writeFileSync(resolve(dir,'stdout.jsonl'),stdout);writeFileSync(resolve(dir,'stderr.log'),stderr);const messages=stdout.split('\n').filter(Boolean).map(line=>{try{return JSON.parse(line)}catch{return {unparsed:line}}});let network=[];try{network=readFileSync(resolve(dir,'network.jsonl'),'utf8').trim().split('\n').filter(Boolean).map(JSON.parse);}catch{}resolveRun({code,signal,timedOut,stdout,stderr,messages,network,dir});});});
}
for(const version of opts.versions.split(','))for(const scenario of ['normal','stream','cli-tool','failover','heartbeat','posterror']) {
 const record={source:SOURCE,client:'gemini-cli',version,scenario,startedAt:new Date().toISOString()};
 try {
  if(scenario==='failover')record.resetAccountIds=await prepareFailover(opts);
  await control(opts,scenario,`cli-${version}-${scenario}`);const run=await runCli(version,scenario);record.detail=run;const evidence=await events(opts);record.evidence=evidence;
  assert(!run.timedOut,'CLI timed out');assert(!run.network.some(event=>event.kind==='blocked'),'CLI attempted nonlocal network; see network log');
  const requestEvents=evidence.events.filter(e=>e.kind==='request'&&['generateContent','streamGenerateContent'].includes(e.action));assert(requestEvents.length>0,'CLI did not reach local mock');assert(requestEvents.every(e=>e.version===version),'CLI version mismatch');
  if(scenario==='posterror'){
   const hasText=run.stdout.includes('G7_BEFORE_ERROR');const errors=run.messages.filter(item=>item.type==='error'||item.error||item.is_error||item.status==='error');
   assert(hasText,'CLI lost text before stream error');assert(run.code!==0||errors.length>0,'SILENT_STREAM_ERROR: CLI returned success after Google error');
  } else {assert.equal(run.code,0,run.stderr);assert(run.stdout.includes(scenario==='cli-tool'?'G7_CLI_TOOL_OK':'G7_OK'),'Expected final marker missing');}
  if(scenario==='cli-tool'){assert(evidence.events.some(e=>e.functionPairing?.name==='list_directory'&&e.functionPairing.valid),'No real directory result');assert(evidence.events.some(e=>e.functionPairing?.name==='read_file'&&e.functionPairing.valid),'No real read result');}
  if(scenario==='failover')record.failover=assertFailover(evidence);
  if(scenario==='heartbeat'){const wire=Buffer.concat(run.network.filter(e=>e.kind==='response-bytes').map(e=>Buffer.from(e.base64,'base64'))).toString();const terminal=run.messages.filter(item=>item.type==='result'&&item.status==='success').at(-1)?.stats;record.keepalive=disabledKeepalive(evidence,wire,{input:terminal?.input_tokens,output:terminal?.output_tokens});record.keepalivePolicy='disabled';}
  record.status='PASS';
 }catch(error){record.status='FAIL';record.error={name:error.name,message:error.message};try{record.evidence=await events(opts);}catch{}}
 results.push(record);writeFileSync(resolve(opts.out,'cli-results.json'),JSON.stringify({source:SOURCE,limitations:['CLI has no standalone models/countTokens commands in this runner; SDK cases cover them','CLI normal output is delivered by its native streaming generator; normal case does not claim non-stream HTTP'],results},null,2)+'\n');
}
const counts={pass:results.filter(r=>r.status==='PASS').length,fail:results.filter(r=>r.status==='FAIL').length};console.log(JSON.stringify(counts));if(counts.fail)process.exitCode=1;
