import { buildFixtures, MOCK_SOURCE, selectPlatform, aggregate, billing, windowFor, PLATFORMS } from './fixtures.mjs';
import { sourceModule } from './source-defaults.mjs';
const { parseConfigPackage, configPlatformCounts } = sourceModule('ui/src/api/config-package.ts');
const clone=(x)=>structuredClone(x);
const numeric=(value,fallback)=>Number.isFinite(Number(value))&&Number(value)>0?Math.floor(Number(value)):fallback;
const ok=(data)=>({status:200,data});
const fail=(status,error)=>({status,data:{error,message:error,mockSource:MOCK_SOURCE}});
export function createMockApi(initial=buildFixtures()) {
 const state=clone(initial); const calls=[];
 const selected=(rows,platform)=>selectPlatform(rows,platform);
 function filterRecords(q,platform) {
  const accountId=q.get('accountId')||q.get('poolId');
  const route=q.get('route');
  const matchesRoute=r=>!route||r.endpoint.startsWith(route==='/'?'/v1/':route.replace(/\/$/,'')+'/v1');
  const min=(r,key,value)=>!q.has(key)||value>=Number(q.get(key));
  const since=q.get('since')||q.get('from'),until=q.get('until')||q.get('to');
  return selected(state.records,platform).filter(r=>
   (!accountId||r.accountId===Number(accountId))&&
   (!q.get('requestApiKeyId')||r.requestApiKeyId===q.get('requestApiKeyId'))&&
   (!q.get('q')||JSON.stringify(r).toLowerCase().includes(q.get('q').toLowerCase()))&&matchesRoute(r)&&
   (!q.get('requestId')||r.id===q.get('requestId'))&&
   (!q.get('conversationId')||r.conversationId===q.get('conversationId'))&&
   (!q.get('routeKind')||r.routeKind===q.get('routeKind'))&&
   (!q.get('model')||r.model.includes(q.get('model')))&&
   (!q.get('status')||r.status===q.get('status'))&&
   (!q.get('source')||r.usageSource===q.get('source'))&&
   (!q.get('stream')||String(r.stream)===q.get('stream'))&&
   (!q.get('endpoint')||r.endpoint===q.get('endpoint'))&&
   min(r,'minCacheRead',r.cacheReadInputTokens)&&min(r,'minFirstTokenLatencyMs',r.firstTokenLatencyMs??0)&&
   (!since||r.createdAt>=since)&&(!until||r.createdAt<until));
 }
 function overview(q,platform) {
  const rows=filterRecords(q,platform),m=aggregate(rows),b=billing(rows),range=windowFor(q,state.generatedAt),a=selected(state.accounts,platform);
  const ranks=(key,label)=>Object.entries(Object.groupBy(rows,key)).map(([k,rs])=>{const mt=aggregate(rs);return {key:k,label:label(k,rs),...mt,requests:mt.requests,originalCostUsd:mt.originalCostUsd,accountCostUsd:rs.reduce((n,r)=>n+r.accountCostUsd,0)}});
  const topModels=ranks(r=>r.model,k=>k),topAccounts=ranks(r=>String(r.accountId),(_,rs)=>rs[0].accountName),topKeys=ranks(r=>r.requestApiKeyId,k=>k),topPaths=ranks(r=>r.endpoint,k=>k),topErrors=ranks(r=>r.errorType||'success',k=>k);
  const pools=a.map(account=>{const rs=rows.filter(r=>r.accountId===account.id),metric=aggregate(rs),bill=billing(rs);return {poolId:account.id,poolName:account.name,metrics:metric,...bill,accountCostUsd:bill.rawCostUsd*account.costMultiplier,attemptRequests:rs.length,attemptErrorRequests:rs.filter(r=>r.status!=='success').length,attemptErrorRate:metric.errorRate,attemptAverageDurationMs:metric.averageDurationMs}});
  const seriesMetrics=(rs)=>{const mt=aggregate(rs),bill=billing(rs);return {requests:mt.requests,successRequests:mt.successRequests,errorRequests:mt.errorRequests,averageDurationMs:mt.averageDurationMs,inputTokens:mt.inputTokens,uncachedInputTokens:mt.uncachedInputTokens,outputTokens:mt.outputTokens,cacheReadInputTokens:mt.cacheReadInputTokens,cacheCreationInputTokens:mt.cacheCreationInputTokens,estimatedCostUsd:mt.estimatedCostUsd,originalCostUsd:mt.originalCostUsd,rawCostUsd:bill.rawCostUsd,billableCostUsd:bill.billableCostUsd,profitUsd:bill.profitUsd}};
  const series=Array.from({length:8},(_,i)=>{const bucketStart=new Date(Date.parse(range.from)+(Date.parse(range.to)-Date.parse(range.from))*i/8).toISOString();const start=Date.parse(bucketStart),end=Date.parse(range.from)+(Date.parse(range.to)-Date.parse(range.from))*(i+1)/8;const rs=rows.filter(row=>Date.parse(row.createdAt)>=start&&Date.parse(row.createdAt)<end),metrics=seriesMetrics(rs);return {bucketStart,label:bucketStart.slice(11,16),metrics,all:metrics,external:metrics,accounts:a.map(acc=>({key:String(acc.id),metrics:seriesMetrics(rs.filter(r=>r.accountId===acc.id))})),routes:[{key:'/cc',metrics}]}});
  const routeRows=[{route:'/cc',endpoints:[...new Set(rows.map(r=>r.endpoint))].sort(),metrics:m,...b,accountCostUsd:rows.reduce((n,r)=>n+r.accountCostUsd,0)}];
  return {generatedAt:state.generatedAt,timezone:q.get('timezone')||'Asia/Shanghai',range,totals:m,billing:{...b,pools,accountCostUsd:rows.reduce((n,r)=>n+r.accountCostUsd,0),rawTokens:m.inputTokens},accountCostUsd:rows.reduce((n,r)=>n+r.accountCostUsd,0),rawTokens:m.inputTokens,series,topModels,topAccounts,topKeys,topPaths,topErrors,routes:routeRows};
 }
 function summary(q,platform) {
  const rows=filterRecords(q,platform),m=aggregate(rows),b=billing(rows),all=overview(q,platform);
  return {totalRequests:m.requests,successRequests:m.successRequests,errorRequests:m.errorRequests,highCacheRequests:m.requests,totalInputTokens:m.inputTokens,totalOutputTokens:m.outputTokens,totalCacheReadInputTokens:m.cacheReadInputTokens,totalCacheCreationInputTokens:m.cacheCreationInputTokens,totalEstimatedCostUsd:m.estimatedCostUsd,totalOriginalCostUsd:m.originalCostUsd,pricedRequests:m.requests,unpricedRequests:0,localPromptCacheRequests:0,localPromptCacheInputTokens:0,localPromptCacheReadInputTokens:0,localPromptCacheCreationInputTokens:0,simulatedRequests:0,upstreamMetadataRequests:m.requests,accountBilling:b,realtime:{windowSeconds:60,requests:m.requests,successRequests:m.successRequests,errorRequests:m.errorRequests,rpm:m.requests,successRpm:m.successRequests,errorRpm:m.errorRequests,inputTpm:m.inputTokens,outputTpm:m.outputTokens,totalTpm:m.inputTokens+m.outputTokens,billableTpm:m.uncachedInputTokens+m.cacheReadInputTokens+m.cacheCreationInputTokens+m.outputTokens},topAccounts:all.topAccounts.map(r=>({key:r.key,label:r.label,requests:r.requests,cacheReadInputTokens:r.cacheReadInputTokens,cacheCreationInputTokens:r.cacheCreationInputTokens,estimatedCostUsd:r.estimatedCostUsd,originalCostUsd:r.originalCostUsd})),topConversations:[]};
 }
 function status(platform) {
  const accounts=selected(state.accounts,platform).map((a)=>({account:a,inFlight:a.platform==='gemini'?1:2,dispatchedTotal:a.platform==='gemini'?136:210,cooldownRemainingSecs:0,transientFailureStreak:0,transientFailureTtlSecs:0,dispatchable:a.enabled&&!a.autoDisabled,quality:{recentErrorRate:a.platform==='gemini'?0:0.03,ttftEwmaMs:220,latencyEwmaMs:1400,sampleCount:30,scoringActive:true,inProbation:false,probationRemainingSecs:0,probationLevel:0,recoveryProgress:1}}));
  const summarize=(rows)=>({total:rows.length,enabled:rows.filter(r=>r.account.enabled).length,dispatchable:rows.filter(r=>r.dispatchable).length,inCooldown:0,autoDisabled:0,inFlightTotal:rows.reduce((n,r)=>n+r.inFlight,0),globalInFlight:rows.reduce((n,r)=>n+r.inFlight,0),queuedRequests:0});
  return {accounts,summary:summarize(accounts),byPlatform:Object.fromEntries(PLATFORMS.filter(p=>!platform||p===platform).map(p=>[p,summarize(accounts.filter(a=>a.account.platform===p))]))};
 }
 function auditRows(q,platform) {
  const actions=(q.get('actions')||'').split(',').filter(Boolean);
  const contains=(value,needle)=>String(value??'').toLowerCase().includes(needle.toLowerCase());
  return selected(state.audit,platform).filter(row=>
   (q.get('accountEvents')!=='true'||row.detail.accountEvent)&&
   (!q.get('objectType')||row.objectType===q.get('objectType'))&&
   (!q.get('objectId')||row.objectId===q.get('objectId'))&&
   (!q.get('accountId')||row.objectId===q.get('accountId'))&&
   (!q.get('account')||row.objectId===q.get('account')||contains(row.detail.accountLabel,q.get('account')))&&
   (!q.get('q')||contains(JSON.stringify(row),q.get('q')))&&
   (!q.get('accountEvent')||row.detail.accountEvent===q.get('accountEvent'))&&
   (!q.get('actor')||row.actor===q.get('actor'))&&
   (!q.get('accountSource')||row.detail.accountSource===q.get('accountSource'))&&
   (!q.get('action')||row.action===q.get('action'))&&(!actions.length||actions.includes(row.action))&&
   (!q.has('success')||String(row.success)===q.get('success'))&&
   (!q.get('since')||row.createdAt>=q.get('since'))&&(!q.get('until')||row.createdAt<q.get('until')));
 }
 function risk(q,platform) {
  const rows=filterRecords(q,platform),m=aggregate(rows),b=billing(rows),range=windowFor(q,state.generatedAt);
  const cache=(raw)=>{const reads=rows.map(r=>raw?r.accountBilling.rawUsage.cacheReadInputTokens:r.cacheReadInputTokens),writes=rows.map(r=>raw?r.accountBilling.rawUsage.cacheCreationInputTokens:r.cacheCreationInputTokens),sum=xs=>xs.reduce((n,x)=>n+x,0);return {minReadTokens:reads.length?Math.min(...reads):0,maxReadTokens:Math.max(0,...reads),avgReadTokens:reads.length?sum(reads)/reads.length:0,totalReadTokens:sum(reads),minWriteTokens:writes.length?Math.min(...writes):0,maxWriteTokens:Math.max(0,...writes),avgWriteTokens:writes.length?sum(writes)/writes.length:0,totalWriteTokens:sum(writes),readWarningCount:0,writeWarningCount:0,eitherWarningCount:0,readCriticalCount:0,writeCriticalCount:0,eitherCriticalCount:0}};
  const group=(key,label,rs)=>{const mt=aggregate(rs),bill=billing(rs);return {key,label,records:rs.length,successRecords:mt.successRequests,warningRecords:0,criticalRecords:0,outputZeroRecords:0,rawReadMax:Math.max(0,...rs.map(r=>r.accountBilling.rawUsage.cacheReadInputTokens)),rawWriteMax:Math.max(0,...rs.map(r=>r.accountBilling.rawUsage.cacheCreationInputTokens)),reportedReadMax:Math.max(0,...rs.map(r=>r.cacheReadInputTokens)),reportedWriteMax:Math.max(0,...rs.map(r=>r.cacheCreationInputTokens)),rawCostUsd:bill.rawCostUsd,reportedCostUsd:bill.reportedCostUsd,targetCostUsd:bill.rawCostUsd*1.1,profitUsd:bill.profitUsd,totalLossUsd:0,totalTargetGapUsd:0,belowRawCount:0,belowTargetCount:0}};
  return {generatedAt:state.generatedAt,timezone:q.get('timezone')||'Asia/Shanghai',window:{key:range.key,label:'最近24小时（合成）',from:range.from,to:range.to},thresholds:{warningTokens:800000,criticalTokens:1000000,costFloorEnabled:true,costFloorMarginPercent:10,costTargetMultiplier:1.1},filters:{poolId:q.has('accountId')?Number(q.get('accountId')):undefined,endpoint:q.get('endpoint')||undefined,model:q.get('model')||undefined},totals:{records:rows.length,successRecords:m.successRequests,errorRecords:m.errorRequests,streamRecords:rows.filter(r=>r.stream).length,nonStreamRecords:rows.filter(r=>!r.stream).length,pricedRecords:rows.length,unpricedRecords:0,rawUsageRecords:rows.length,reportedUsageRecords:rows.length,missingAccountBillingRecords:0,outputZeroRecords:0},rawCache:cache(true),reportedCache:cache(false),cost:{rawCostUsd:b.rawCostUsd,reportedCostUsd:b.reportedCostUsd,targetCostUsd:b.rawCostUsd*1.1,profitUsd:b.profitUsd,totalLossUsd:0,totalTargetGapUsd:0,maxLossUsd:0,maxTargetGapUsd:0,maxRawCostUsd:0.02,maxReportedCostUsd:0.025,belowRawCount:0,belowTargetCount:0,costFloorAppliedRecords:rows.length,minCostRatio:1.25,avgCostRatio:1.25,maxCostRatio:1.25},buckets:[{key:'small',label:'0–10万',minTokens:0,maxTokens:100000,rawReadCount:rows.length,rawWriteCount:platform==='gemini'?0:rows.filter(r=>r.cacheCreationInputTokens>0).length,reportedReadCount:rows.length,reportedWriteCount:platform==='gemini'?0:rows.filter(r=>r.cacheCreationInputTokens>0).length}],byPool:selected(state.accounts,platform).map(a=>group(String(a.id),a.name,rows.filter(r=>r.accountId===a.id))),byPath:[group('/cc','/cc',rows)],byModel:[...new Set(rows.map(r=>r.model))].map(model=>group(model,model,rows.filter(r=>r.model===model))),samples:rows.map(r=>({id:r.id,createdAt:r.createdAt,endpoint:r.endpoint,stream:r.stream,model:r.model,status:r.status,accountId:r.accountId,accountName:r.accountName,pricingModel:r.pricingModel,usageProjectionMode:r.accountBilling.usageProjectionMode,accountBillingPresent:true,costFloorApplied:true,rawInputTokens:r.accountBilling.rawUsage.inputTokens,rawOutputTokens:r.accountBilling.rawUsage.outputTokens,rawCacheReadInputTokens:r.accountBilling.rawUsage.cacheReadInputTokens,rawCacheCreationInputTokens:r.accountBilling.rawUsage.cacheCreationInputTokens,reportedInputTokens:r.billableInputTokens,reportedOutputTokens:r.outputTokens,reportedCacheReadInputTokens:r.cacheReadInputTokens,reportedCacheCreationInputTokens:r.cacheCreationInputTokens,rawCostUsd:r.originalCostUsd,reportedCostUsd:r.estimatedCostUsd,targetCostUsd:r.originalCostUsd*1.1,lossUsd:0,targetGapUsd:0,costRatio:1.25,riskReasons:[]}))};
 }
 function catalogStatus(rows,platform,price=false) {
  const group=p=>({available:true,source:'synthetic-g6',...(price?{sourceUrl:'https://synthetic.invalid/not-fetched'}:{}),modelCount:rows.filter(r=>r.platform===p).length,lastSyncedAt:state.generatedAt,models:rows.filter(r=>r.platform===p)});
  return {available:true,source:'synthetic-g6',...(price?{sourceUrl:'https://synthetic.invalid/not-fetched'}:{}),modelCount:selected(rows,platform).length,lastSyncedAt:state.generatedAt,models:selected(rows,platform),byPlatform:Object.fromEntries(PLATFORMS.filter(p=>!platform||p===platform).map(p=>[p,group(p)]))};
 }
 function cleanupStatus(platform) {return {platform,status:'idle',phase:'idle',includeSummary:false,batchSize:1000,maxBatches:10,pauseMsBetweenBatches:0,processedRows:0,lastBatchRows:0,batches:0,redisDeletedKeys:0,redisDeleteCommands:0,redisMaxCommandKeys:0,redisScanPasses:0,redisUsedDelFallback:false,redisPassLimitReached:false,cancelRequested:false}}
 function handleBase(method,rawUrl,body={}) {
  const url=new URL(rawUrl,'http://127.0.0.1'),q=url.searchParams,path=url.pathname.replace(/^\/api\/admin/,'');
  calls.push({method,path,query:Object.fromEntries(q),source:MOCK_SOURCE});
  const platform=q.get('platform')||undefined;
  if(platform&&!PLATFORMS.includes(platform)&&platform!=='all')return fail(400,'Unknown platform');
  if(body?.targetPlatform&&!PLATFORMS.includes(body.targetPlatform))return fail(400,'Unknown target platform');
  if(body?.platform&&!PLATFORMS.includes(body.platform))return fail(400,'Unknown body platform');
  const p=platform==='all'?undefined:platform;
  if(method==='GET') {
   if(path==='/config/runtime')return ok(clone(state.runtime));
   if(path==='/system/version')return ok({version:'g6-synthetic-mock'});
   if(path==='/prompt-injection/catalog')return ok(clone(state.catalog));
   if(path==='/accounts')return ok({accounts:selected(state.accounts,p)});
   if(path==='/accounts/status')return ok(status(p));
   if(path==='/routes')return ok(clone(state.routes));
   if(path==='/routes/effective') {const route=state.routes.find(r=>r.id===Number(q.get('id'))||r.prefix===q.get('prefix'));if(!route)return fail(404,'Route not found');return ok({prefix:route.prefix,cachePolicy:{policy:{...state.runtime.cachePolicy.prefixToolPlus,...route.cachePolicy,reportedUsage:state.runtime.reportedUsage.default,creationControl:state.runtime.promptCacheCreationControl,cacheTtl:{account:'force_5m'}}},features:{...state.runtime.routeFeatures.defaults,...route.features},injections:{items:state.runtime.promptInjection.defaults,texts:state.runtime.promptInjection.texts},accountRule:route.accountRule,modelRule:route.modelRule,platforms:{claude:{enabled:route.platforms.claude.enabled,modelRule:route.modelRule,ignoredParameters:[]},gemini:{enabled:route.platforms.gemini.enabled,modelRule:route.platforms.gemini.modelRule||route.modelRule,ignoredParameters:['features.thinkingTrigger','injections','cachePolicy.policy.creationControl','cachePolicy.policy.cacheTtl.account','cachePolicy.policy.reportedUsage.cacheCreation']}},sources:{'cachePolicy.policy.cacheType':'route'}})};
   if(path==='/model-capabilities')return ok(catalogStatus(state.models,p));
   if(path==='/model-pricing')return ok(catalogStatus(state.prices,p,true));
   if(path==='/usage-records'||path==='/usage-records-paged') {const rows=filterRecords(q,p),page=numeric(q.get('page'),1),limit=Math.min(numeric(q.get('limit'),20),1000);return ok(path.endsWith('-paged')?{page,limit,hasNext:rows.length>page*limit,records:rows.slice((page-1)*limit,page*limit)}:{total:rows.length,records:rows.slice(0,limit)})};
   if(path==='/usage-summary')return ok(summary(q,p));
   if(path==='/usage-writer-stats')return ok({inMemoryLimit:5000,inMemoryRecords:state.records.length,redisEnabled:false,redisQueueEnabled:false,redisQueueCapacity:0,redisQueueAvailable:0,droppedRedisRecords:0,postgresEnabled:false,writerQueueEnabled:false,writerQueueCapacity:0,writerQueueAvailable:0,droppedPersistRecords:0});
   if(path.startsWith('/usage-dashboard/overview')) {const all=overview(q,p);if(path==='/usage-dashboard/overview')return ok(all);if(path==='/usage-dashboard/overview/summary')return ok({generatedAt:all.generatedAt,timezone:all.timezone,range:all.range,totals:{all:all.totals,external:all.totals},external:billing(filterRecords(q,p))});if(path==='/usage-dashboard/overview/series')return ok({generatedAt:all.generatedAt,timezone:all.timezone,range:all.range,series:all.series,seriesGroups:{accounts:selected(state.accounts,p).map(a=>({key:String(a.id),label:a.name})),routes:[{key:'/cc',label:'/cc'}]}});if(path==='/usage-dashboard/overview/rankings')return ok({generatedAt:all.generatedAt,timezone:all.timezone,range:all.range,totalRequests:all.totals.requests,totalErrors:all.totals.errorRequests,topModels:all.topModels,topAccounts:all.topAccounts,topKeys:all.topKeys,topPaths:all.topPaths,topErrors:all.topErrors})};
   if(['/usage-dashboard','/usage-dashboard/windows','/usage-dashboard/series','/usage-dashboard/top','/usage-dashboard/breakdown','/usage-dashboard/account-billing'].includes(path)) {
    const rows=filterRecords(q,p),m=aggregate(rows),b=billing(rows),ov=overview(q,p),sum=summary(q,p),windowKey=q.get('windowKey')||'today';
    const statusBreakdown=[{key:'success',label:'成功',requests:m.successRequests,ratio:m.requests?m.successRequests/m.requests:0},{key:'error',label:'错误',requests:m.errorRequests,ratio:m.requests?m.errorRequests/m.requests:0}],usageSourceBreakdown=[{key:'upstream_metadata',label:'上游usage',requests:m.requests,ratio:m.requests?1:0}];
    const accountBillingByPool=ov.billing.pools.map(pool=>({poolId:pool.poolId,poolName:pool.poolName,...billing(rows.filter(row=>row.accountId===pool.poolId))}));
    const dashSummary={...sum,errorRate:m.errorRate,streamRequests:rows.filter(r=>r.stream).length,nonStreamRequests:rows.filter(r=>!r.stream).length,billableInputTokens:m.uncachedInputTokens,cacheReadRatio:m.inputTokens?m.cacheReadInputTokens/m.inputTokens:0,averageDurationMs:m.averageDurationMs,p95DurationMs:2200,statusBreakdown,usageSourceBreakdown,accountBillingByPool};
    const windows=['today','yesterday','last24h','last7d'].map(key=>({key,label:key,from:ov.range.from,to:ov.range.to,summary:dashSummary}));
    const point=(point)=>({key:point.bucketStart,label:point.label,from:point.bucketStart,to:ov.range.to,requests:point.all.requests,successRequests:point.all.successRequests,errorRequests:point.all.errorRequests,totalInputTokens:point.all.inputTokens,billableInputTokens:point.all.uncachedInputTokens,totalOutputTokens:point.all.outputTokens,totalEstimatedCostUsd:point.all.estimatedCostUsd,totalOriginalCostUsd:point.all.originalCostUsd});
    const series={hourly24h:ov.series.map(point),daily7d:ov.series.map(point)};
    const topRow=(row)=>({key:row.key,label:row.label,requests:row.requests,errorRequests:row.errorRequests,totalInputTokens:row.inputTokens,billableInputTokens:row.uncachedInputTokens,totalOutputTokens:row.outputTokens,totalCacheReadInputTokens:row.cacheReadInputTokens,totalCacheCreationInputTokens:row.cacheCreationInputTokens,totalEstimatedCostUsd:row.estimatedCostUsd,totalOriginalCostUsd:row.originalCostUsd});
    const top={windowKey,models:ov.topModels.map(topRow),accounts:ov.topAccounts.map(topRow),endpoints:ov.topPaths.map(topRow),errors:ov.topErrors.map(topRow),modelsTotal:ov.topModels.length,accountsTotal:ov.topAccounts.length,endpointsTotal:ov.topPaths.length,errorsTotal:ov.topErrors.length,modelsTruncated:false,accountsTruncated:false,endpointsTruncated:false,errorsTruncated:false,orderBy:'requests',errorsOrderBy:'requests'};
    const base={generatedAt:state.generatedAt,timezone:'Asia/Shanghai'};
    if(path==='/usage-dashboard')return ok({...base,windows,series,top});
    if(path.endsWith('/windows'))return ok({...base,windows});
    if(path.endsWith('/series'))return ok({...base,series});
    if(path.endsWith('/top'))return ok({...base,top});
    if(path.endsWith('/breakdown'))return ok({...base,windowKey,statusBreakdown,usageSourceBreakdown});
    return ok({...base,windowKey,accountBillingByPool});
   }
   if(path==='/usage-dashboard/account-risk')return ok(risk(q,p));
   if(path==='/usage-dashboard/account-latency'||path==='/usage-dashboard/route-latency'){const range=windowFor(q,state.generatedAt),base={samples:6,p50DurationMs:1400,p95DurationMs:2100,p99DurationMs:2300,firstTokenSamples:4,p50FirstTokenLatencyMs:230,p95FirstTokenLatencyMs:310,p99FirstTokenLatencyMs:350};return ok({generatedAt:state.generatedAt,timezone:'Asia/Shanghai',range,...(path.includes('account-')?{accounts:selected(state.accounts,p).map(a=>({accountId:a.id,accountName:a.name,...base}))}:{routes:[{route:'/cc',...base}]})})};
   if(path==='/audit-logs') {const rows=auditRows(q,p),page=numeric(q.get('page'),1),limit=numeric(q.get('limit'),20);return ok({page,limit,hasNext:rows.length>page*limit,records:rows.slice((page-1)*limit,page*limit)})};
   if(path==='/audit-logs/account-summary') {const rows=auditRows(q,p);return ok({hours:numeric(q.get('hours'),24),since:q.get('since')||new Date(Date.parse(state.generatedAt)-86400000).toISOString(),until:q.get('until')||state.generatedAt,accountSource:q.get('accountSource')||null,items:Object.entries(Object.groupBy(rows,r=>r.detail.accountEvent)).map(([event,rs])=>({event,events:rs.length,accounts:new Set(rs.map(r=>r.objectId)).size}))})};
   if(path==='/route-scenarios')return ok({scenarios:clone(state.scenarios),activeScenarioId:1,activeInSync:true});
   if(path==='/route-scenarios/options')return ok({routes:state.routes.map(r=>r.prefix),externalAccounts:state.accounts.map(a=>({id:a.id,platform:a.platform,label:a.name,routeMode:a.routeMode,routeRules:a.routeRules}))});
   if(path==='/route-scenarios/current')return state.scenarios[0]?ok(clone(state.scenarios[0].content)):fail(404,'Scenario not found');
   if(/^\/route-scenarios\/\d+\/preview$/.test(path)){if(!state.scenarios.some(s=>s.id===Number(path.split('/')[2])))return fail(404,'Scenario not found');return ok({changes:[{kind:'external_account',id:2,platform:'gemini',label:'Gemini 合成账号',before:'不限制',after:'仅允许 /cc'}],unchanged:1,missingAccounts:[],unknownRoutes:[],uncoveredExternalRoutes:[],uncoveredExternalRoutesByPlatform:{claude:[],gemini:[]},availableExternalAccountsByPlatform:Object.fromEntries(PLATFORMS.map(platform=>[platform,state.accounts.filter(a=>a.platform===platform).map(a=>({id:a.id,platform,label:a.name,routeMode:a.routeMode,routeRules:a.routeRules}))])),availableExternalAccountsByRoute:{claude:{'/cc':[1]},gemini:{'/cc':[2]}},availabilityDefinition:'enabled_and_not_auto_disabled; temporary_cooldown_and_capacity_not_evaluated'});}
   if(path==='/security/keys')return ok(clone(state.security));
   if(path==='/security/request-keys/usage-limits')return ok({timezone:'Asia/Shanghai',items:[{keyId:'g6-key',enabled:true,statuses:[{metric:'cost_usd',period:'daily',limit:25,used:3.5,exceeded:false,resetsAt:new Date(Date.parse(state.generatedAt)+86400000).toISOString()}],rejectedRequests24h:0}]});
   if(path==='/config/export')return ok({...clone(state.bundle),runtimeConfig:clone(state.runtime),accounts:state.accounts.map(account=>({...clone(account),apiKey:'<redacted>'})),routeScenarios:clone(state.scenarios),modelPricing:clone(state.prices),manualModels:clone(state.models),requestApiKeys:clone(state.security.requestApiKeys)});
   if(path==='/usage-records/cleanup/status')return ok(state.cleanup||cleanupStatus(p));
   const accountPath=path.match(/^\/accounts\/(\d+)\/(effective|quality-history)$/);
   if(accountPath){const a=state.accounts.find(a=>a.id===Number(accountPath[1]));if(!a)return fail(404,'Account not found');if(accountPath[2]==='effective'){const capacity=state.runtime.accounts.platforms[a.platform]||{};return ok({id:a.id,platform:a.platform,parameters:{...state.runtime.accounts,...a.overrides,globalMaxConcurrentRequests:capacity.globalMaxConcurrentRequests??state.runtime.accounts.globalMaxConcurrentRequests,maxQueuedRequests:capacity.maxQueuedRequests??state.runtime.accounts.maxQueuedRequests,preOutputStreamRetryMode:a.platform==='gemini'?'enabled':'early_commit'},capacityPartition:{platform:a.platform,globalMaxConcurrentRequests:capacity.globalMaxConcurrentRequests??16,maxQueuedRequests:capacity.maxQueuedRequests??32},sources:{globalMaxConcurrentRequests:'platform'}})};return ok({accountId:a.id,hours:24,since:q.get('from')||windowFor(q,state.generatedAt).from,until:q.get('to')||state.generatedAt,bucketSecs:3600,points:Array.from({length:12},(_,i)=>({sampledAt:new Date(Date.parse(state.generatedAt)-(11-i)*3600000).toISOString(),recentErrorRate:i%4*0.01,ttftEwmaMs:200+i*10,latencyEwmaMs:1100+i*50,sampleCount:20+i}))})};
  }
  if(method==='PUT'&&path==='/config/runtime'){state.runtime={...state.runtime,...clone(body)};return ok(state.runtime)}
  if(method==='PUT'&&path==='/routes'){if(!Array.isArray(body))return fail(400,'Routes body must be array');state.routes=clone(body);return ok(state.routes)}
  if(method==='POST'&&path==='/prompt-injection/preview')return ok({endpoint:body.endpoint||'/cc/v1/messages',items:[],features:{thinkingModelName:false,thinkingTrigger:'off',channelLeakGuard:false,modelDrivenWebSearch:false},externalSystem:['G6 synthetic preview'],tools:[]});
  if(method==='POST'&&path==='/model-pricing/sync')return ok(catalogStatus(state.prices,p,true));
  if(method==='POST'&&path==='/model-capabilities/discover'){const target=p||'claude';return ok({platform:target,source:'synthetic-g6',sourceUrl:'https://synthetic.invalid',fetchedAt:state.generatedAt,candidates:selected(state.models,target).map(m=>({...m,inCatalog:true,hasPricing:true}))})}
  if(method==='POST'&&path==='/model-capabilities/adopt')return ok({platform:body.platform||'claude',added:[],skipped:body.models||[],status:catalogStatus(state.models,body.platform||'claude')});
  if(method==='POST'&&path==='/model-capabilities/manual'){const target=body.platform||'claude';const item={platform:target,...clone(body),displayName:body.displayName||body.model,listed:body.listed??true,source:'manual'},index=state.models.findIndex(m=>m.platform===target&&m.model===body.model);if(index<0)state.models.push(item);else state.models[index]=item;return ok({platform:target,success:true,message:'合成模型已保存',model:body.model})}
  if(method==='PATCH'&&/^\/model-capabilities\/.+\/listed$/.test(path)){const model=decodeURIComponent(path.split('/')[2]),item=state.models.find(m=>m.model===model&&m.platform===(p||'claude'));if(!item)return fail(404,'Model not found');item.listed=body.listed;return ok(item)}
  if(method==='POST'&&path==='/usage-records/cleanup/preview')return ok({mode:body.mode||'soft_delete',includeSummary:!!body.includeSummary,cutoffAt:body.cutoffBefore||state.generatedAt,matchedRows:filterRecords(new URLSearchParams(),body.platform).length});
  if(method==='POST'&&(path==='/usage-records/cleanup/start'||path==='/usage-records/clear')){state.cleanup={...cleanupStatus(body.platform),jobId:'synthetic-g6-cleanup',status:'paused',phase:'postgres',mode:body.mode||'soft_delete',includeSummary:!!body.includeSummary,stopReason:'synthetic_mock_paused',matchedRows:filterRecords(new URLSearchParams(),body.platform).length};return ok(state.cleanup)}
  if(method==='POST'&&path==='/usage-records/cleanup/cancel'){state.cleanup={...(state.cleanup||cleanupStatus(p)),status:'cancelled',cancelRequested:true};return ok(state.cleanup)}
  if(method==='POST'&&path==='/usage-records/cleanup/resume'){if(body.jobId!==state.cleanup?.jobId)return fail(404,'Cleanup job not found');state.cleanup={...state.cleanup,status:'completed',phase:'complete',processedRows:state.cleanup.matchedRows};return ok(state.cleanup)}
  if(method==='POST'&&path==='/config/import'){try{const bundle=parseConfigPackage(body);return ok({dryRun:q.get('dry_run')!=='false',unchanged:['accounts','modelPricing','manualModels'].reduce((count,key)=>count+bundle[key].length,0),defaultedClaudeEntries:configPlatformCounts(bundle).legacyDefaults,changes:[]});}catch(error){return fail(400,String(error.message||error))}}
  if(method==='POST'&&/^\/route-scenarios\/\d+\/apply$/.test(path)){if(!state.scenarios.some(s=>s.id===Number(path.split('/')[2])))return fail(404,'Scenario not found');return ok({total:state.accounts.length,success:state.accounts.length,failed:0,skipped:0,items:state.accounts.map(a=>({kind:'external_account',id:a.id,label:a.name,success:true}))})}
  if(method==='POST'&&/^\/accounts\/\d+\/test$/.test(path)){if(!state.accounts.some(a=>a.id===Number(path.split('/')[2])))return fail(404,'Account not found');return ok({ok:true,status:200,message:'合成本地测试响应，无上游调用',response:'G6 synthetic response',model:body.model})}
  if(method==='POST'&&/^\/accounts\/\d+\/copy$/.test(path)){const source=state.accounts.find(a=>a.id===Number(path.split('/')[2]));if(!source)return fail(404,'Account not found');const target=body.targetPlatform||source.platform,a={...clone(source),id:Math.max(...state.accounts.map(a=>a.id))+1,name:body.name||`${source.name} 副本`,platform:target,enabled:!!body.enabled};const resetFields=target!==source.platform?['authType','headerProfile','appendBetaQuery','supportedModels','modelMappingRules']:[];if(resetFields.length)Object.assign(a,{authType:target==='gemini'?'x_goog_api_key':'bearer',headerProfile:'generic',appendBetaQuery:false,supportedModels:[],modelMappingRules:[]});state.accounts.push(a);return ok({...a,resetFields})}
  if(method==='POST'&&/^\/accounts\/\d+\/enabled$/.test(path)){const a=state.accounts.find(a=>a.id===Number(path.split('/')[2]));if(!a)return fail(404,'Account not found');a.enabled=!!body.enabled;return ok(a)}
  if(method==='PUT'&&/^\/accounts\/\d+$/.test(path)){const a=state.accounts.find(a=>a.id===Number(path.split('/')[2]));if(!a)return fail(404,'Account not found');if(body.platform&&body.platform!==a.platform)return fail(400,'Account platform is immutable');Object.assign(a,clone(body));return ok(a)}
  if(method==='DELETE'&&/^\/model-capabilities\/manual\/.+$/.test(path)){const model=decodeURIComponent(path.split('/').slice(3).join('/')),platform=p||'claude';const index=state.models.findIndex(item=>item.platform===platform&&item.model===model);if(index<0)return fail(404,'Model not found');state.models.splice(index,1);return ok({platform,success:true,message:'合成模型已删除',model})}
  if(method==='POST'&&path==='/accounts'){const platform=body.platform||'claude',template=state.accounts.find(a=>a.platform===platform);if(!template)return fail(400,'Unknown account platform');const account={...clone(template),...clone(body),id:Math.max(...state.accounts.map(a=>a.id))+1,platform,createdAt:state.generatedAt,updatedAt:state.generatedAt};state.accounts.push(account);return ok(account)}
  if(method==='DELETE'&&/^\/accounts\/\d+$/.test(path)){const index=state.accounts.findIndex(a=>a.id===Number(path.split('/')[2]));if(index<0)return fail(404,'Account not found');state.accounts.splice(index,1);return ok({success:true,message:'合成账号已删除'})}
  if(method==='POST'&&/^\/accounts\/\d+\/(auto-disabled|cooldown)\/clear$/.test(path)){const account=state.accounts.find(a=>a.id===Number(path.split('/')[2]));if(!account)return fail(404,'Account not found');account.autoDisabled=false;return ok(account)}
  if(method==='POST'&&(path==='/accounts/supported-models/discover'||/^\/accounts\/\d+\/(supported-models(?:\/(?:sync|discover))?|models\/promote)$/.test(path))){const account=state.accounts.find(a=>a.id===Number(path.split('/')[2]));if(path!=='/accounts/supported-models/discover'&&!account)return fail(404,'Account not found');const platform=body.platform||account?.platform||'claude';if(account&&Array.isArray(body.supportedModels))account.supportedModels=clone(body.supportedModels);const models=account?.supportedModels||selected(state.models,platform).map(m=>m.model);return ok({platform,supportedModels:models,modelFilterMode:body.modelFilterMode||account?.modelFilterMode||'allowlist',count:models.length})}
  if(method==='POST'&&path==='/route-scenarios'){const scenario={...clone(body),id:Math.max(...state.scenarios.map(s=>s.id),0)+1,revision:1,createdAt:state.generatedAt,updatedAt:state.generatedAt};state.scenarios.push(scenario);return ok(scenario)}
  if(method==='PUT'&&/^\/route-scenarios\/\d+$/.test(path)){const scenario=state.scenarios.find(s=>s.id===Number(path.split('/')[2]));if(!scenario)return fail(404,'Scenario not found');Object.assign(scenario,clone(body),{revision:scenario.revision+1});return ok(scenario)}
  if(method==='DELETE'&&/^\/route-scenarios\/\d+$/.test(path)){const index=state.scenarios.findIndex(s=>s.id===Number(path.split('/')[2]));if(index<0)return fail(404,'Scenario not found');state.scenarios.splice(index,1);return ok({success:true,message:'合成场景已删除'})}
  if(method==='PUT'&&path==='/security/admin-key'){state.security.adminApiKey=body.adminApiKey||state.security.adminApiKey;return ok(clone(state.security))}
  if(method==='POST'&&path==='/security/request-keys'){state.security.requestApiKeys.push({id:`g6-key-${state.security.requestApiKeys.length+1}`,apiKey:body.apiKey||'synthetic-g6-extra-key',maskedApiKey:'synthetic…extra',primary:false,name:body.name||'合成附加Key',enabled:body.enabled??true,allowedRoutes:body.allowedRoutes||[],usageLimits:body.usageLimits||[]});return ok(clone(state.security))}
  if(method==='PUT'&&/^\/security\/request-keys\/[^/]+$/.test(path)){const key=state.security.requestApiKeys.find(k=>k.id===decodeURIComponent(path.split('/')[3]));if(!key)return fail(404,'Request key not found');Object.assign(key,clone(body));return ok(clone(state.security))}
  if(method==='DELETE'&&/^\/security\/request-keys\/[^/]+$/.test(path)){const index=state.security.requestApiKeys.findIndex(k=>k.id===decodeURIComponent(path.split('/')[3]));if(index<0)return fail(404,'Request key not found');if(state.security.requestApiKeys.length===1)return fail(400,'Cannot delete final request key');state.security.requestApiKeys.splice(index,1);return ok(clone(state.security))}
  if(method==='POST'&&/^\/security\/request-keys\/[^/]+\/usage-limits\/reset$/.test(path))return ok({success:true,message:'合成额度已重置'});
  return fail(404,`Unimplemented synthetic API: ${method} ${path}`);
 }
 function handle(method,rawUrl,body={},context={}) {
  const url=new URL(rawUrl,'http://127.0.0.1'),path=url.pathname.replace(/^\/api\/admin/,''),platform=url.searchParams.get('platform');
  const selectedCase=context.case||url.searchParams.get('g6case')||'normal';
  if(!['normal','hidden-model','cleanup-claude','history-gap'].includes(selectedCase))return fail(400,'Unknown G6 browser case');
  if(selectedCase==='hidden-model'&&method==='GET'&&path==='/model-capabilities'&&!state.finalHiddenInitialized) {
   const model=state.models.find(item=>item.platform==='gemini'&&item.model==='gemini-g6-synthetic');
   model.listed=false;
   state.finalHiddenInitialized=true;
  }
  if(selectedCase==='cleanup-claude'&&method==='GET'&&path==='/usage-records/cleanup/status'&&!state.cleanup) {
   state.cleanup={...cleanupStatus('claude'),jobId:'g6-final-persisted-claude',status:'paused',phase:'postgres',mode:'soft_delete',includeSummary:false,cutoffAt:state.generatedAt,matchedRows:24,processedRows:8,remainingRows:16,batches:1,lastBatchRows:8,batchSize:8,maxBatches:1,maxRows:24,stopReason:'max_batches',startedAt:state.generatedAt,updatedAt:state.generatedAt};
  }
  const statistics=path==='/usage-summary'||path==='/usage-dashboard'||path.startsWith('/usage-dashboard/');
  if(selectedCase==='history-gap'&&method==='GET'&&statistics&&PLATFORMS.includes(platform)) {
   calls.push({method,path,query:Object.fromEntries(url.searchParams),source:MOCK_SOURCE,status:409,case:selectedCase});
   return {status:409,data:{code:'platform_statistics_history_incomplete',platform,availableFrom:new Date(Date.parse(state.generatedAt)-2*3600000).toISOString(),sampleScope:path.includes('latency')||path.includes('risk')?'retained_detail':'platform_rollup'}};
  }
  const result=handleBase(method,rawUrl,body);
  if(result.status===200&&method==='GET'&&statistics&&PLATFORMS.includes(platform)) {
   Object.assign(result.data,{platform,coverage:{platform,generation:7,totalsExact:true,exactFrom:'1970-01-01T00:00:00Z',detailAvailableFrom:'1970-01-01T00:00:00Z',r6SourceExact:true,source:'synthetic_g6_final_exact'}});
   if(path.includes('latency')||path.includes('risk'))Object.assign(result.data,{sampleScope:'retained_detail',detailAvailableFrom:'1970-01-01T00:00:00Z'});
  }
  if(result.status===200&&method==='POST'&&path==='/model-capabilities/manual'&&body.pricing) {
   const p=body.platform||'claude',price=body.pricing;
   const pricing={inputCostPerToken:price.inputCostPerMillion/1e6,outputCostPerToken:price.outputCostPerMillion/1e6,cacheCreationInputTokenCost:p==='gemini'?0:(price.cacheCreationInputCostPerMillion??price.inputCostPerMillion*1.25)/1e6,cacheCreation1hInputTokenCost:p==='gemini'?0:(price.cacheCreation1hInputCostPerMillion??0)/1e6,cacheReadInputTokenCost:(price.cacheReadInputCostPerMillion??price.inputCostPerMillion*0.1)/1e6,tierThresholdTokens:price.tierThresholdTokens,inputCostPerTokenAboveThreshold:price.inputCostPerMillionAboveThreshold==null?undefined:price.inputCostPerMillionAboveThreshold/1e6,outputCostPerTokenAboveThreshold:price.outputCostPerMillionAboveThreshold==null?undefined:price.outputCostPerMillionAboveThreshold/1e6,cacheReadInputTokenCostAboveThreshold:price.cacheReadInputCostPerMillionAboveThreshold==null?undefined:price.cacheReadInputCostPerMillionAboveThreshold/1e6};
   const index=state.prices.findIndex(item=>item.platform===p&&item.model===body.model),item={platform:p,model:body.model,source:'manual',pricing};
   if(index<0)state.prices.push(item);else state.prices[index]=item;
  }
  if(result.status===200&&path==='/usage-records/cleanup/preview')Object.assign(result.data,{platform:body.platform});
  return result;
 }
 return {state,calls,handle};
}
