import http from 'node:http';
import { createHash } from 'node:crypto';
import { mkdirSync, appendFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { SOURCE,SCENARIOS,synthetic,ownedPath } from './common.mjs';
const hash=value=>createHash('sha256').update(value).digest('hex').slice(0,16);
export const googleError={error:{code:503,message:'G7 synthetic upstream overload detail',status:'UNAVAILABLE'}};
export function content(parts,finish=true) {return {candidates:[{content:{role:'model',parts},index:0,...(finish?{finishReason:'STOP'}:{})}],modelVersion:'gemini-g7-synthetic',responseId:'synthetic-g7-response',...(finish?{usageMetadata:{promptTokenCount:320,cachedContentTokenCount:120,candidatesTokenCount:20,thoughtsTokenCount:8,totalTokenCount:348,promptTokensDetails:[{modality:'TEXT',tokenCount:320}],candidatesTokensDetails:[{modality:'TEXT',tokenCount:20}],toolUsePromptTokenCount:4,syntheticUnknownField:{preserved:true}}}:{})};}
export function makeState({cliWorkspace,fixtureMarker}) {return {scenario:'normal',runId:'not-set',events:[],firstFailedHash:null,cliWorkspace,fixtureMarker,toolStep:0};}
export function plan(state,{method,path,body,accountKey}) {
 const match=path.match(/\/(v1beta|v1)\/models(?:\/([^/:]+)(?::([^/]+))?)?$/);
 if(!match)return {status:404,json:{error:{code:404,message:'Unimplemented synthetic Gemini path',status:'NOT_FOUND'}}};
 const [,version,model,action]=match;const stream=action==='streamGenerateContent';
 const responses=(body.contents||[]).flatMap(c=>c.parts||[]).filter(p=>p.functionResponse).map(p=>p.functionResponse);
 const calls=(body.contents||[]).flatMap(c=>c.parts||[]).filter(p=>p.functionCall).map(p=>p.functionCall);
 const accountHash=hash(accountKey),event={kind:'request',at:new Date().toISOString(),runId:state.runId,scenario:state.scenario,method,version,model:decodeURIComponent(model||''),action:action||'models',accountHash,body:structuredClone(body),functionCalls:calls,functionResponses:responses};
 state.events.push(event);
 if(method==='GET'&&!action){const item={name:`models/${model||'gemini-g7-synthetic'}`,version:'synthetic',displayName:'G7 Synthetic',inputTokenLimit:1000000,outputTokenLimit:65536,supportedGenerationMethods:['generateContent','streamGenerateContent','countTokens']};event.outcome='models';return {status:200,json:model?item:{models:[item]}};}
 if(method!=='POST')return {status:405,json:{error:{code:405,message:'Method not supported',status:'INVALID_ARGUMENT'}}};
 if(action==='countTokens'){event.outcome='countTokens';return {status:200,json:{totalTokens:24,cachedContentTokenCount:0}};}
 if(!['generateContent','streamGenerateContent'].includes(action))return {status:404,json:{error:{code:404,message:'Action not implemented',status:'NOT_FOUND'}}};
 if(state.scenario==='failover') {
  if(!state.firstFailedHash)state.firstFailedHash=accountHash;
  if(state.firstFailedHash===accountHash){event.outcome='pre-output-503';return {status:503,json:googleError};}
 }
 let items;
 if(state.scenario==='tool') {
  if(!responses.length){event.outcome='tool-call';items=[content([{functionCall:{id:'g7-call-1',name:'synthetic_weather',args:{city:'fixture-city'}},thoughtSignature:'c3ludGhldGlj'}])];}
  else {const response=responses.find(r=>r.name==='synthetic_weather');const paired=calls.some(c=>c.name===response?.name&&c.id===response?.id);const valid=paired&&response?.response?.temperature===23;event.functionPairing={paired,valid,name:response?.name,id:response?.id};event.outcome=valid?'tool-response-valid':'tool-response-invalid';if(!valid)return {status:400,json:{error:{code:400,status:'INVALID_ARGUMENT',message:'G7 function result or pairing mismatch'}}};items=[content([{text:'G7_TOOL_RESULT_OK temperature=23'}])];}
 } else if(state.scenario==='cli-tool') {
  const priorList=responses.find(r=>r.name==='list_directory'),priorRead=responses.find(r=>r.name==='read_file');
  if(!priorList){event.outcome='cli-list-call';items=[content([{functionCall:{id:'g7-cli-list',name:'list_directory',args:{dir_path:state.cliWorkspace}}}])];}
  else if(!priorRead){const paired=calls.some(c=>c.name===priorList.name&&(!priorList.id||c.id===priorList.id)),valid=paired&&JSON.stringify(priorList).includes('g7-fixture.txt');event.functionPairing={name:'list_directory',paired,valid};if(!valid)return {status:400,json:{error:{code:400,message:'Directory tool result missing fixture',status:'INVALID_ARGUMENT'}}};event.outcome='cli-read-call';items=[content([{functionCall:{id:'g7-cli-read',name:'read_file',args:{file_path:resolve(state.cliWorkspace,'g7-fixture.txt')}}}])];}
  else {const paired=calls.some(c=>c.name===priorRead.name&&(!priorRead.id||c.id===priorRead.id)),valid=paired&&JSON.stringify(priorRead).includes(state.fixtureMarker);event.functionPairing={name:'read_file',paired,valid};event.outcome=valid?'cli-tool-response-valid':'cli-tool-response-invalid';if(!valid)return {status:400,json:{error:{code:400,message:'Read tool result missing marker',status:'INVALID_ARGUMENT'}}};items=[content([{text:'G7_CLI_TOOL_OK'}])];}
 } else if(state.scenario==='posterror') {event.outcome='post-output-error';items=[content([{text:'G7_BEFORE_ERROR'}],false),googleError];}
 else {event.outcome=state.scenario==='failover'?'failover-success':'success';items=[content([{text:'G7_OK '}],false),content([{text:'synthetic response'}])];}
 if(!stream)return {status:200,json:items.length===1?items[0]:content([{text:items.flatMap(x=>x.candidates||[]).flatMap(x=>x.content?.parts||[]).map(x=>x.text||'').join('')}])};
 const frames=[];
 if(state.scenario==='heartbeat')frames.push({delayMs:0,bytes:': g7 synthetic keepalive\n\n',kind:'comment'},{delayMs:30,bytes:': g7 synthetic keepalive\n\n',kind:'comment'});
 for(let index=0;index<items.length;index++)frames.push({delayMs:index?50:10,bytes:`data: ${JSON.stringify(items[index])}\n\n`,kind:items[index].error?'google-error':'data'});
 return {status:200,frames};
}
export function createUpstream({controlKey,cliWorkspace,fixtureMarker='G7_SYNTHETIC_FILE_MARKER_4080',logs}) {
 synthetic(controlKey,'control-key');cliWorkspace=ownedPath(cliWorkspace,'cliWorkspace');logs=ownedPath(logs,'logs');
 mkdirSync(logs,{recursive:true,mode:0o700});const state=makeState({cliWorkspace:resolve(cliWorkspace),fixtureMarker});
 const emit=value=>appendFileSync(resolve(logs,'upstream.jsonl'),JSON.stringify({source:SOURCE,...value})+'\n',{mode:0o600});
 const json=(res,status,data)=>{res.writeHead(status,{'content-type':'application/json','x-g7-mock-source':SOURCE});res.end(JSON.stringify(data));};
 const server=http.createServer(async(req,res)=>{try{
  const url=new URL(req.url,'http://127.0.0.1');let body={};if(req.method==='POST'){let raw='';for await(const chunk of req){raw+=chunk;if(raw.length>8*1024*1024)throw new Error('Body limit');}body=raw?JSON.parse(raw):{};}
  if(url.pathname.startsWith('/__g7/')){
   if(req.headers['x-g7-control-key']!==controlKey)return json(res,401,{error:'Synthetic control key required'});
   if(req.method==='POST'&&url.pathname==='/__g7/control'){if(!SCENARIOS.includes(body.scenario))return json(res,400,{error:'Unknown scenario'});state.scenario=body.scenario;state.runId=String(body.runId||'anonymous');state.events=[];state.firstFailedHash=null;state.toolStep=0;emit({kind:'control',at:new Date().toISOString(),scenario:state.scenario,runId:state.runId});return json(res,200,{source:SOURCE,scenario:state.scenario,runId:state.runId});}
   if(req.method==='GET'&&url.pathname==='/__g7/events')return json(res,200,{source:SOURCE,synthetic:true,runId:state.runId,scenario:state.scenario,events:state.events});
   return json(res,404,{error:'Unknown control'});
  }
  const key=req.headers['x-goog-api-key']||String(req.headers.authorization||'').replace(/^Bearer /,'')||url.searchParams.get('key');
  if(typeof key!=='string'||!key.startsWith('synthetic-'))return json(res,401,{error:{code:401,status:'UNAUTHENTICATED',message:'Only synthetic account keys accepted'}});
  const start=state.events.length,result=plan(state,{method:req.method,path:url.pathname,body,accountKey:key});state.events.slice(start).forEach(emit);
  if(!result.frames)return json(res,result.status,result.json);
  res.writeHead(200,{'content-type':'text/event-stream','cache-control':'no-cache','x-g7-mock-source':SOURCE});res.flushHeaders();
  for(const frame of result.frames){await new Promise(resolve=>setTimeout(resolve,frame.delayMs));if(res.destroyed)break;res.write(frame.bytes);const event={kind:'frame',at:new Date().toISOString(),runId:state.runId,frameKind:frame.kind,bytes:Buffer.byteLength(frame.bytes),scenario:state.scenario};state.events.push(event);emit(event);}res.end();
 }catch(error){emit({kind:'server-error',at:new Date().toISOString(),error:String(error)});if(!res.headersSent)json(res,500,{error:{code:500,status:'INTERNAL',message:'Synthetic mock failure'}});else res.end();}});
 return {server,state};
}
if(process.argv[1]&&resolve(process.argv[1])===fileURLToPath(import.meta.url)) {
 const {values:args}=parseArgs({options:{port:{type:'string',default:'39487'},'control-key':{type:'string'},'cli-workspace':{type:'string'},logs:{type:'string'}}});
 if(!args['control-key']||!args['cli-workspace']||!args.logs)throw new Error('--control-key, --cli-workspace and --logs required');const port=Number(args.port);if(!Number.isInteger(port)||port<1024||port>65535)throw new Error('Invalid port');
 const {server}=createUpstream({controlKey:args['control-key'],cliWorkspace:args['cli-workspace'],logs:args.logs});
 server.listen(port,'127.0.0.1',()=>{const manifest={source:SOURCE,pid:process.pid,host:'127.0.0.1',port,synthetic:true};writeFileSync(resolve(args.logs,'server.json'),JSON.stringify(manifest,null,2)+'\n');console.log(JSON.stringify(manifest));});
 const stop=()=>server.close(()=>process.exit(0));process.once('SIGINT',stop);process.once('SIGTERM',stop);
}
