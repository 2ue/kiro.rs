import { disabledKeepalive } from './heartbeat-contract.mjs';
import assert from 'node:assert/strict';
import { mkdirSync,writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { SOURCE,JS_SDK,jsSdkIdentity,options,validateOptions,control,events,assertFailover,prepareFailover } from './common.mjs';
const opts=validateOptions(options({'sdk-path':{type:'string',default:JS_SDK}}));
const sdk=jsSdkIdentity(opts['sdk-path']);
const {GoogleGenAI}=await import(pathToFileURL(resolve(opts['sdk-path'],'dist/node/index.mjs')));
mkdirSync(opts.out,{recursive:true,mode:0o700});const results=[];
const text=response=>response.candidates?.flatMap(c=>c.content?.parts||[]).map(p=>p.text||'').join('')||'';
const wire=[];
const captureFetch=async(input,init)=>{const url=new URL(typeof input==='string'||input instanceof URL?input:input.url);if(url.hostname!=='127.0.0.1'||url.protocol!=='http:')throw new Error('Nonlocal SDK request blocked');const response=await fetch(input,init);const record={url:url.origin+url.pathname,status:response.status,chunks:[],startedAt:new Date().toISOString()};wire.push(record);if(!response.body)return response;const reader=response.body.getReader();return new Response(new ReadableStream({async pull(controller){const {done,value}=await reader.read();if(done){record.completedAt=new Date().toISOString();controller.close();return;}record.chunks.push({at:new Date().toISOString(),base64:Buffer.from(value).toString('base64')});controller.enqueue(value);},cancel(reason){return reader.cancel(reason)}}),{status:response.status,statusText:response.statusText,headers:response.headers});};
for(const version of opts.versions.split(',')) {
 const ai=new GoogleGenAI({vertexai:false,apiKey:opts['request-key'],httpOptions:{baseUrl:opts['base-url'],apiVersion:version,timeout:20000,fetch:captureFetch,retryOptions:{attempts:1}}});
 const contents=[{role:'user',parts:[{text:'G7 synthetic client acceptance'}]}];
 const generate=(more={})=>ai.models.generateContent({model:opts.model,contents,...more});
 const stream=()=>ai.models.generateContentStream({model:opts.model,contents});
 for(const scenario of ['normal','stream','tool','countTokens','models','failover','heartbeat','posterror']) {
  const wireStart=wire.length,startedAt=new Date().toISOString(),chunks=[];let exception=null,evidence=null,detail={};
  try {
   if(scenario==='failover')detail.resetAccountIds=await prepareFailover(opts);
   await control(opts,['countTokens','models'].includes(scenario)?'normal':scenario,`js-${version}-${scenario}`);
   if(scenario==='normal'){const response=await generate();assert(text(response).includes('G7_OK'));detail.response=response;}
   else if(scenario==='tool'){
    const tools=[{functionDeclarations:[{name:'synthetic_weather',description:'Synthetic temperature lookup',parameters:{type:'OBJECT',properties:{city:{type:'STRING'}},required:['city']}}]}];
    const response=await generate({config:{tools}}),call=response.functionCalls?.[0];assert.equal(call?.name,'synthetic_weather');assert.equal(call?.args?.city,'fixture-city');
    const modelContent=response.candidates?.[0]?.content;assert(modelContent);const result={temperature:23,city:call.args.city};
    const returned=await generate({contents:[...contents,modelContent,{role:'user',parts:[{functionResponse:{id:call.id,name:call.name,response:result}}]}],config:{tools}});
    assert(text(returned).includes('G7_TOOL_RESULT_OK'));detail={call,result,returned};
   } else if(scenario==='countTokens'){const response=await ai.models.countTokens({model:opts.model,contents});assert(response.totalTokens>0);detail.response=response;}
   else if(scenario==='models'){const listed=[];for await(const model of await ai.models.list({config:{pageSize:10}})){listed.push(model);if(listed.length>=50)break;}assert(listed.some(model=>model.name?.includes(opts.model)));const item=await ai.models.get({model:opts.model});assert(item.name?.includes(opts.model));detail={listed,item};}
   else {
    try {for await(const chunk of await stream())chunks.push({text:text(chunk),raw:chunk});}catch(error){exception={name:error.name,message:error.message,status:error.status,code:error.code};}
    const output=chunks.map(c=>c.text).join('');
    if(scenario==='posterror'){
     assert(output.includes('G7_BEFORE_ERROR'),'No text before expected error');
     if(!exception)throw new Error('SILENT_STREAM_ERROR: SDK ended successfully after Google error object');
     assert(exception.status===503||exception.code===503,`Expected ApiError 503, got ${JSON.stringify(exception)}`);
    } else {assert.equal(exception,null,JSON.stringify(exception));assert(output.includes('G7_OK'));}
    detail={...detail,output,chunks,exception};
   }
   evidence=await events(opts);
   if(scenario==='failover')detail.failover=assertFailover(evidence);
   if(scenario==='heartbeat'){const downstream=wire.slice(wireStart).map(request=>Buffer.concat(request.chunks.map(chunk=>Buffer.from(chunk.base64,'base64'))).toString()).join('');const usage=chunks.at(-1)?.raw?.usageMetadata;detail.keepalive=disabledKeepalive(evidence,downstream,{input:usage?.promptTokenCount,output:usage?.candidatesTokenCount});detail.keepalivePolicy='disabled';}
   if(scenario==='tool')assert(evidence.events.some(e=>e.functionPairing?.valid),'Function response pairing not validated');
   results.push({client:'js',version,scenario,source:SOURCE,startedAt,status:'PASS',detail:{...detail,wire:wire.slice(wireStart)},evidence});
  }catch(error){try{evidence=await events(opts);}catch{}results.push({client:'js',version,scenario,source:SOURCE,startedAt,status:'FAIL',error:{name:error.name,message:error.message},detail:{...detail,chunks,exception,wire:wire.slice(wireStart)},evidence});}
  writeFileSync(resolve(opts.out,'js-results.json'),JSON.stringify({source:SOURCE,client:'@google/genai',sdk,results},null,2)+'\n');
 }
}
const counts={pass:results.filter(r=>r.status==='PASS').length,fail:results.filter(r=>r.status==='FAIL').length};console.log(JSON.stringify(counts));if(counts.fail)process.exitCode=1;
