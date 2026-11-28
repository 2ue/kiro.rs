#!/usr/bin/env node
// Runs only against the repository's designated instance, already seeded with fake accounts.
// Does not start kiro.rs, create a database, clear Redis, or contact a remote upstream.
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { execFileSync } from 'node:child_process'
import { performance } from 'node:perf_hooks'

const BASE = 'http://127.0.0.1:19023'
const MOCK = 'http://127.0.0.1:39091'
const EXT = 'http://127.0.0.1:39191'
const BACKUP = 'http://127.0.0.1:39192'
const RUN = `retry-handoff-${Date.now()}`
const OUT = process.env.KIRO_HANDOFF_REPORT
assert(OUT && path.isAbsolute(OUT), 'KIRO_HANDOFF_REPORT must be an absolute report path')
const ADMIN = process.env.KIRO_HANDOFF_ADMIN_KEY
const KEY = process.env.KIRO_HANDOFF_API_KEY
assert(ADMIN && KEY, 'test-only admin/API keys are required')
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))
const results = []
const resources = []
let pid
const filter = new Set((process.env.KIRO_HANDOFF_CASES || "").split(",").filter(Boolean))
const QUIET = { scenario: 'success', retryAfter: null, errorRate: 0, errorStatus: 500, failTokens: [], headerDelayMs: 10, streamChunks: 0, chunkDelayMs: 0, midStreamResetRate: 0, hangRate: 0, trickleRate: 0, slowTokens: [], slowExtraMs: 0 }
async function json(url, body, key = null, method = body ? 'POST' : 'GET') {
  const response = await fetch(url, { method, headers: { 'content-type': 'application/json', ...(key ? { 'x-api-key': key } : {}) }, ...(body ? { body: JSON.stringify(body) } : {}), signal: AbortSignal.timeout(15000) })
  const text = await response.text()
  assert.equal(response.status, 200, `${method} ${new URL(url).pathname}: ${response.status} ${text.slice(0, 180)}`)
  return JSON.parse(text || '{}')
}
const admin = (suffix, body, method) => json(`${BASE}/api/admin/${suffix}`, body, ADMIN, method)
const control = (patch, external = false) => json(`${external ? EXT : MOCK}/__control`, patch)
const externalControl = patch => Promise.all([EXT,BACKUP].map(url=>json(url+'/__control',patch)))
const percentile = (values, p) => values.length ? [...values].sort((a,b) => a-b)[Math.min(values.length-1, Math.floor((values.length-1)*p))] : null
function metrics(samples) {
  const fields = ['ttfbMs','durationMs','firstTextMs','firstThinkingMs']
  return Object.fromEntries(fields.map(field => [field, Object.fromEntries([['p50',.5],['p95',.95],['p99',.99]].map(([name,p]) => [name,percentile(samples.map(s=>s[field]).filter(Number.isFinite),p)]))]))
}
function resourceSample() {
  try {
    const rss = Number(execFileSync('ps',['-p',String(pid),'-o','rss='],{encoding:'utf8'}).trim())
    const fd = execFileSync('lsof',['-nP','-p',String(pid)],{encoding:'utf8',maxBuffer:4*1024*1024}).split('\n').length-2
    resources.push({at:Date.now(),rssKiB:rss,fd})
  } catch {}
}
function save() { fs.writeFileSync(OUT, JSON.stringify({runId:RUN,results,resources}, null, 2)) }
async function request({stream=false, route='/v1/messages', extra={}, abortMs, timeoutMs=20000}={}) {
  const start=performance.now(), ac=new AbortController()
  const timer=setTimeout(()=>ac.abort(),abortMs || timeoutMs)
  try {
    const response=await fetch(BASE+route,{method:'POST',headers:{'x-api-key':KEY,'content-type':'application/json','anthropic-version':'2023-06-01'},body:JSON.stringify({model:'claude-sonnet-4',max_tokens:128,stream,messages:[{role:'user',content:`${RUN} reply briefly`}],...extra}),signal:ac.signal})
    const ttfbMs=performance.now()-start
    let text='',firstTextMs=null,firstThinkingMs=null
    for await (const chunk of response.body) {
      text+=Buffer.from(chunk).toString()
      if (firstTextMs===null && text.includes('text_delta')) firstTextMs=performance.now()-start
      if (firstThinkingMs===null && text.includes('thinking_delta')) firstThinkingMs=performance.now()-start
    }
    return {status:response.status,ttfbMs,durationMs:performance.now()-start,firstTextMs,firstThinkingMs,requestId:response.headers.get('x-request-id'),text}
  } catch(e) { return {status:e.name==='AbortError'?'aborted':'network_error',durationMs:performance.now()-start,message:e.message} }
  finally {clearTimeout(timer)}
}
let baseline, ids, pools
async function configure(overrides={}, external={}) {
  const current=await admin('config/runtime')
  await admin('config/runtime', {...current,...baseline,...overrides,externalPools:{...baseline.externalPools,...external}},'PUT')
}
async function reset(overrides={}, external={}) {
  await configure(overrides,external)
  for(const id of ids) await admin(`credentials/${id}/reset`,{},'POST')
  for(const p of pools) {
    await admin(`external-pools/${p.id}`,{enabled:true,priority:p.name.endsWith('primary')?5:10,maxConcurrentRequests:100,supportedModels:['claude-sonnet-4'],routeMode:'allow_all',routeRules:[]},'PUT')
    await admin(`external-pools/${p.id}/cooldown/clear`,{},'POST')
    await admin(`external-pools/${p.id}/auto-disabled/clear`,{},'POST')
  }
  await control({...QUIET,resetCounters:true})
  await externalControl({errorRate:0,errorStatus:503,headerDelayMs:10,streamChunks:4,chunkDelayMs:0,resetCounters:true})
}
async function run(name, fn) {
  if (filter.size && !filter.has(name)) return
  const start=Date.now()
  try {const detail=await fn();results.push({name,passed:true,elapsedMs:Date.now()-start,...detail});console.log(`PASS ${name}`)}
  catch(error) {results.push({name,passed:false,elapsedMs:Date.now()-start,error:error.stack});console.log(`FAIL ${name}: ${error.message}`)}
  resourceSample();save()
}
async function counts() {
  const [local,primary,backup]=await Promise.all([control({}),control({},true),json(BACKUP+'/__control',{})])
  return {local:local.counters.requests,external:primary.counters.requests+backup.counters.requests,localDetail:local.counters,externalDetail:{primary:primary.counters,backup:backup.counters},perToken:local.perToken}
}
async function burst(n=20,concurrency=8,options={}) {
  const samples=[];let next=0
  await Promise.all(Array.from({length:concurrency},async()=>{while(next++<n)samples.push(await request(options))}))
  return {samples,metrics:metrics(samples),status:Object.fromEntries([...new Set(samples.map(s=>s.status))].map(s=>[s,samples.filter(x=>x.status===s).length]))}
}
function success(sample,stream=false) {
  assert.equal(sample.status,200,sample.text?.slice(0,250)||sample.message)
  if(stream) {assert(sample.text.includes('message_start'));assert(sample.text.includes('message_stop'))}
  else {const body=JSON.parse(sample.text);assert(body.content?.length);assert(body.usage?.input_tokens>0)}
}

try {
  pid=Number(execFileSync('lsof',['-nP','-iTCP:19023','-sTCP:LISTEN','-t'],{encoding:'utf8'}).trim())
  assert(Number.isSafeInteger(pid))
  const command=execFileSync('ps',['-p',String(pid),'-o','command='],{encoding:'utf8'})
  assert(command.includes('kiro-rs') && command.includes('tmp/thinking-budget-local/config.json'))
  const creds=await admin('credentials');ids=creds.credentials.map(c=>c.id)
  assert(ids.length===9 && ids.every(id=>id>=880001&&id<=880009),'only owned fake fixtures may be exercised')
  const config=await admin('config/runtime')
  assert.equal(process.env.KIRO_HANDOFF_UPSTREAM_URL,MOCK,'fixture preparation must attest the loopback upstream')
  const poolList=await admin('external-pools');pools=poolList.pools
  assert(pools.length===2 && pools.every(p=>p.name.startsWith('k1-local-test-')))
  baseline={...config,loadBalancingMode:'balanced',requestAdmission:{rpm:0,maxConcurrentRequests:0,maxQueuedRequests:0,queueTimeoutMs:0},credentialRpm:0,credentialMaxConcurrentRequests:3,credentialRetryMaxAttempts:10,inferenceUpstreamMaxAttempts:10,credentialDispatchMaxWaitSecs:10,dispatchMaxQueuedRequests:100,dispatchGlobalMaxConcurrentRequests:1000,credentialWarmupRequests:0,credentialRateLimitCooldownSecs:1,credentialTransientCooldownSecs:1,credentialServerErrorCooldownSecs:1,credentialNetworkErrorCooldownSecs:1,credentialDegradeEnabled:false,localBerserkModeEnabled:false,kiroEndpointFallbackEnabled:false,kiroUpstreamResponseTimeoutSecs:15,kiroUpstreamStreamIdleTimeoutSecs:2,kiroUpstreamStreamRetryMaxAttempts:2,externalPools:{...config.externalPools,externalPoolsEnabled:true,externalDirectPolicyEnabled:false,localPoolRouteMode:'allow_all',localPoolRouteRules:[],externalPoolRouteMode:'allow_all',externalPoolRouteRules:[],localPoolPreflightEnabled:true,localRetryHandoffEnabled:true,localRetryHandoffAfterFailures:2,fallbackOnLocalTransientExhausted:true,fallbackOnLocalCapacityExhausted:true,fallbackOnNoAvailableCredentials:true,fallbackOnSchedulerRedisDegraded:true,externalPoolRequestTimeoutSecs:30,externalPoolDispatchMaxWaitSecs:1,externalPoolLocalRescueMaxWaitSecs:1,externalPoolCapacityMode:'fail_fast',externalPoolSamePoolRetryCount:0,externalPoolRetryMaxAttempts:2,externalPoolQualityAwareSchedulingEnabled:false,externalPoolRateLimitCooldownSecs:1,externalPoolServerErrorCooldownSecs:1}}
  resourceSample()
  for(const mode of ['priority','balanced','health_balanced','weighted_least_inflight']) for(const enabled of [false,true]) for(const stream of [false,true]) {
    await run(`normal-${mode}-handoff-${enabled}-${stream?'stream':'json'}`,async()=>{
      await reset({loadBalancingMode:mode},{localRetryHandoffEnabled:enabled})
      const b=await burst(6,3,{stream});b.samples.forEach(s=>success(s,stream));const c=await counts();assert.equal(c.local,6);assert.equal(c.external,0);return {metrics:b.metrics,status:b.status,counts:c}
    })
  }
  await run('thinking-stream-protocol',async()=>{
    await reset();await control({scenario:'thinking'});const s=await request({stream:true,extra:{thinking:{type:'enabled',budget_tokens:1024},max_tokens:2048}});success(s,true);assert(s.text.includes('thinking_delta'));return {metrics:metrics([s])}
  })
  await run('tool-use-stream-protocol',async()=>{
    await reset();await control({scenario:'tool-flow'});const s=await request({stream:true,extra:{tools:[{name:'Bash',description:'local test',input_schema:{type:'object',properties:{command:{type:'string'},description:{type:'string'}}}}]}});success(s,true);assert(s.text.includes('tool_use'));return {metrics:metrics([s])}
  })
  await run('configured-dfcache-and-onlylocal-route-policy',async()=>{
    await reset({definedCacheRoutes:['/dfcache/k1test','/dfcache/k1onlylocal']},{externalPoolRouteMode:'deny_list',externalPoolRouteRules:['/dfcache/k1onlylocal']});const normal=await request({route:'/dfcache/k1test/v1/messages',stream:true});success(normal,true);
    await control({errorRate:1,errorStatus:429});const external=await request({route:'/dfcache/k1test/v1/messages'});success(external);for(const id of ids)await admin(`credentials/${id}/reset`,{},'POST');await configure({definedCacheRoutes:['/dfcache/k1test','/dfcache/k1onlylocal'],credentialDispatchMaxWaitSecs:1},{externalPoolRouteMode:'deny_list',externalPoolRouteRules:['/dfcache/k1onlylocal']});const before=await counts();const only=await request({route:'/dfcache/k1onlylocal/v1/messages'});assert.notEqual(only.status,200);const after=await counts();assert.equal(after.external,before.external);return {normal:normal.status,external:external.status,onlylocal:only.status,counts:after}
  })
  await run('missing-dfcache-route-fails-without-send',async()=>{
    await reset();const s=await request({route:'/dfcache/k1-test-missing/v1/messages'});assert.equal(s.status,404);const c=await counts();assert.equal(c.local+c.external,0);return {status:s.status,counts:c}
  })
  for(const status of [429,500,503,'reset']) for(const stream of [false,true]) await run(`all-local-${status}-${stream?'stream':'json'}`,async()=>{
    await reset();await control({errorRate:1,errorStatus:status})
    const s=await request({stream});success(s,stream);const c=await counts();assert(c.local<=2,`local sent ${c.local}`);assert.equal(c.external,1);return {counts:c,metrics:metrics([s])}
  })
  await run('explicit-retry-after-handoff',async()=>{
    await reset();await control({errorRate:1,errorStatus:429,retryAfter:'30'});const s=await request();success(s);const c=await counts();assert(c.local<=2);assert.equal(c.external,1);return {counts:c}
  })
  for(const max of [1,2,4,10]) await run(`shared-budget-${max}`,async()=>{
    await reset({inferenceUpstreamMaxAttempts:max});await control({errorRate:1,errorStatus:429})
    const s=await request();const c=await counts();assert(c.local+c.external<=max);if(max>1){success(s);assert.equal(c.external,1)}else assert.notEqual(s.status,200);return {status:s.status,counts:c}
  })
  await run('handoff-disabled-exhausts-local-before-external',async()=>{
    await reset({credentialDispatchMaxWaitSecs:30},{localRetryHandoffEnabled:false});await control({errorRate:1,errorStatus:429})
    const s=await request({timeoutMs:35000});success(s);const c=await counts();assert.equal(c.local,9);assert.equal(c.external,1);return {counts:c,metrics:metrics([s])}
  })
  await run('retry-20-still-obeys-shared-10',async()=>{
    await reset({credentialRetryMaxAttempts:20,credentialDispatchMaxWaitSecs:30},{localRetryHandoffEnabled:false});await control({errorRate:1,errorStatus:500})
    const s=await request({timeoutMs:35000});success(s);const c=await counts();assert(c.local+c.external<=10);return {counts:c}
  })
  for(const kind of ['external-disabled','route-denied','model-denied']) await run(kind,async()=>{
    await reset({credentialDispatchMaxWaitSecs:1},kind==='external-disabled'?{externalPoolsEnabled:false}:kind==='route-denied'?{externalPoolRouteMode:'deny_list',externalPoolRouteRules:['/v1']}:{})
    if(kind==='model-denied')for(const p of pools)await admin(`external-pools/${p.id}`,{supportedModels:['claude-opus-4']},'PUT')
    await control({errorRate:1,errorStatus:429});const s=await request();const c=await counts();assert.notEqual(s.status,200);assert.equal(c.external,0);assert(s.durationMs<5000);return {status:s.status,counts:c,durationMs:s.durationMs}
  })
  await run('slow-normal-response-survives-dispatch-deadline',async()=>{
    await reset({credentialDispatchMaxWaitSecs:1});await control({headerDelayMs:1500});const s=await request();success(s);const c=await counts();assert.equal(c.local,1);assert.equal(c.external,0);return {counts:c,metrics:metrics([s])}
  })
  await run('slow-local-failure-gets-one-no-wait-external-send',async()=>{
    await reset({credentialDispatchMaxWaitSecs:1});await control({headerDelayMs:1500,errorRate:1,errorStatus:429});const s=await request();success(s);const c=await counts();assert.equal(c.local,1);assert.equal(c.external,1);return {counts:c,metrics:metrics([s])}
  })
  await run('ten-second-budget-does-not-guarantee-twenty-retries',async()=>{
    await reset({credentialRetryMaxAttempts:20,credentialDispatchMaxWaitSecs:10},{localRetryHandoffEnabled:false});await control({headerDelayMs:1100,errorRate:1,errorStatus:429});const s=await request({timeoutMs:20000});const c=await counts();assert(c.local<20);assert(c.local+c.external<=10);assert(s.durationMs<15000);return {status:s.status,counts:c,durationMs:s.durationMs}
  })
  await run('stream-handoff-respects-distinct-stream-timeout',async()=>{
    await reset({credentialDispatchMaxWaitSecs:1},{externalPoolRequestTimeoutSecs:1,externalPoolStreamRequestTimeoutSecs:3});await control({headerDelayMs:1500,errorRate:1,errorStatus:429});const s=await request({stream:true});success(s,true);const c=await counts();assert.equal(c.local,1);assert.equal(c.external,1);return {counts:c,durationMs:s.durationMs}
  })
  await run('external-request-timeout-is-not-reset-by-late-local-handoff',async()=>{
    await reset({credentialDispatchMaxWaitSecs:1},{externalPoolRequestTimeoutSecs:1});await control({headerDelayMs:1500,errorRate:1,errorStatus:429});const s=await request();const c=await counts();assert.notEqual(s.status,200);assert.equal(c.external,0);return {status:s.status,counts:c,durationMs:s.durationMs}
  })
  await run('local-and-external-fail-bounded',async()=>{
    await reset();await control({errorRate:1,errorStatus:500});await externalControl({errorRate:1,errorStatus:503});const s=await request();const c=await counts();assert.notEqual(s.status,200);assert(c.local+c.external<=10);assert(c.local<=2,'transient handoff must not rescue back into local');return {status:s.status,counts:c}
  })
  await run('unhealthy-external-primary-fails-over-to-backup',async()=>{
    await reset();await control({errorRate:1,errorStatus:429});await control({errorRate:1,errorStatus:503},true);const s=await request();success(s);const c=await counts();assert(c.externalDetail.primary.failed>=1);assert(c.externalDetail.backup.ok>=1);assert(c.local+c.external<=10);return {counts:c,metrics:metrics([s])}
  })
  await run('full-external-pool-keeps-healthy-local-retry-capacity',async()=>{
    await reset({}, {externalDirectPolicyEnabled:true});
    for(const p of pools) await admin(`external-pools/${p.id}`,{maxConcurrentRequests:1},'PUT')
    await externalControl({streamChunks:60,chunkDelayMs:50})
    const held=[request({stream:true}),request({stream:true})];
    for(let i=0;i<50;i++){if((await counts()).external===2)break;await sleep(20)}
    assert.equal((await counts()).external,2)
    await configure({}, {externalDirectPolicyEnabled:false})
    await control({errorRate:1,errorStatus:500})
    const recovery=setTimeout(()=>control({errorRate:0}).catch(()=>{}),500)
    const s=await request();clearTimeout(recovery);success(s);(await Promise.all(held)).forEach(s=>success(s,true));const c=await counts();assert(c.local>=3);assert.equal(c.external,2);return {counts:c,metrics:metrics([s])}
  })
  await run('account-rpm-saturation-is-bounded',async()=>{
    await reset({credentialRpm:2,credentialDispatchMaxWaitSecs:1},{externalPoolsEnabled:false});const b=await burst(20,1);assert(b.samples.filter(s=>s.status===200).length<=18);const c=await counts();assert(c.local<=18);return {status:b.status,metrics:b.metrics,counts:c}
  })
  await run('one-bad-account-local-recovery',async()=>{
    await reset();await control({failTokens:['k1-test-access-1'],errorStatus:429});const b=await burst(20,5);b.samples.forEach(s=>success(s));const c=await counts();assert.equal(c.external,0);return {status:b.status,metrics:b.metrics,counts:c}
  })
  await run('burst-long-streams-and-external-overflow',async()=>{
    await reset({credentialMaxConcurrentRequests:1});await control({streamChunks:12,chunkDelayMs:80});const b=await burst(40,40,{stream:true});b.samples.forEach(s=>success(s,true));const c=await counts();assert(c.external>0);assert(c.localDetail.maxInFlight<=9);return {status:b.status,metrics:b.metrics,counts:c}
  })
  await run('queue-full-short-budget-no-external',async()=>{
    await reset({credentialMaxConcurrentRequests:1,dispatchGlobalMaxConcurrentRequests:2,dispatchMaxQueuedRequests:2,credentialDispatchMaxWaitSecs:1},{externalPoolsEnabled:false});await control({headerDelayMs:600});const b=await burst(24,24);assert(b.samples.some(s=>s.status===200));assert(b.samples.some(s=>s.status!==200));const c=await counts();assert(c.localDetail.maxInFlight<=2);assert.equal(c.external,0);return {status:b.status,metrics:b.metrics,counts:c}
  })
  await run('per-key-admission-queue-and-recovery',async()=>{
    await reset({requestAdmission:{rpm:0,maxConcurrentRequests:2,maxQueuedRequests:2,queueTimeoutMs:150},credentialDispatchMaxWaitSecs:2});await control({headerDelayMs:400});const b=await burst(20,20);assert(b.samples.some(s=>s.status!==200));await sleep(500);success(await request());return {status:b.status,metrics:b.metrics}
  })
  await run('client-cancel-releases-stream-slots',async()=>{
    await reset({credentialMaxConcurrentRequests:1});await control({streamChunks:100,chunkDelayMs:50});const b=await burst(9,9,{stream:true,abortMs:250});assert(b.samples.every(s=>s.status==='aborted'));await control(QUIET);await sleep(1000);const after=await burst(9,9);after.samples.forEach(s=>success(s));return {cancelled:b.status,recovery:after.status}
  })
  await run('recovery-after-429-burst',async()=>{
    await reset();await control({errorRate:1,errorStatus:429});const failed=await burst(30,15);failed.samples.forEach(s=>success(s));await control(QUIET);await sleep(1500);const recovered=await burst(30,10);recovered.samples.forEach(s=>success(s));return {during:failed.status,after:recovered.status,counts:await counts(),metrics:recovered.metrics}
  })
  const soakSecs=Number(process.env.KIRO_HANDOFF_SOAK_SECS||0)
  if(soakSecs>0)await run(`soak-${soakSecs}s`,async()=>{
    await reset();const samples=[],until=Date.now()+soakSecs*1000;let lastPhase=-1
    while(Date.now()<until){const phase=Math.floor((Date.now()-(until-soakSecs*1000))/30000)%3;if(phase!==lastPhase){await control({...QUIET,errorRate:phase===1?.25:0,errorStatus:429,headerDelayMs:100});lastPhase=phase}const b=await burst(24,8,{stream:true});samples.push(...b.samples.map(({text,...s})=>s));resourceSample();await sleep(300)}
    assert(samples.every(s=>s.status===200));await control(QUIET);await sleep(5000);return {requests:samples.length,metrics:metrics(samples),counts:await counts()}
  })
  await run('final-idle-resource-recovery',async()=>{await reset();await sleep(10000);resourceSample();const state=await admin('credentials');assert.equal(state.globalInFlightRequests,0);assert.equal(state.queuedRequests,0);return {inFlight:state.globalInFlightRequests,queue:state.queuedRequests}})
} finally {save()}
if(results.some(r=>!r.passed))process.exitCode=1
