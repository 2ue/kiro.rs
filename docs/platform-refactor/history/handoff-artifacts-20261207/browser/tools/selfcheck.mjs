import assert from 'node:assert/strict';
import { writeFileSync } from 'node:fs';
import { createMockApi } from './responses.mjs';
import { buildFixtures, MOCK_SOURCE, PAGE_PATHS } from './fixtures.mjs';
import { validateDto } from './dto-schema.mjs';
const api=createMockApi(buildFixtures(new Date('2026-12-04T06:00:00.000Z')));
const checked=[]; const errors=[];
const routes=[
 ['/config/export','ConfigPackage'],
 ['/config/runtime','RuntimeConfig'],['/accounts','AccountsListResponse'],['/accounts/status','AccountsStatusResponse'],
 ['/model-capabilities','ModelCapabilitiesStatus'],['/model-pricing','ModelPricingStatus'],
 ['/usage-records','UsageRecordsResult'],['/usage-records-paged','UsageRecordsPageResult'],['/usage-summary','UsageSummary'],['/usage-writer-stats','UsageRecorderStats'],
 ['/usage-dashboard/overview','UsageOverviewResponse'],['/usage-dashboard/overview/summary','UsageOverviewSummaryResponse'],['/usage-dashboard/overview/series','UsageOverviewSeriesResponse'],['/usage-dashboard/overview/rankings','UsageOverviewRankingsResponse'],
 ['/usage-dashboard','UsageDashboardResponse'],['/usage-dashboard/windows','UsageDashboardWindowsResponse'],['/usage-dashboard/series','UsageDashboardSeriesResponse'],['/usage-dashboard/top','UsageDashboardTopResponse'],['/usage-dashboard/breakdown','UsageDashboardBreakdownResponse'],['/usage-dashboard/account-billing','UsageDashboardAccountBillingResponse'],
 ['/usage-dashboard/account-risk','UsageAccountRiskResponse'],['/usage-dashboard/account-latency','UsageAccountLatencyResponse'],['/usage-dashboard/route-latency','UsageRouteLatencyResponse'],
 ['/audit-logs','AdminAuditLogPage'],['/audit-logs/account-summary','AccountEventSummaryResponse'],
 ['/route-scenarios','RouteScenarioListResponse'],['/route-scenarios/options','RouteScenarioOptions'],['/route-scenarios/current','RouteScenarioContent'],['/route-scenarios/1/preview','RouteScenarioPreview'],
 ['/security/keys','AccessKeysResponse'],['/security/request-keys/usage-limits','RequestKeyUsageLimitsResponse'],['/usage-records/cleanup/status','UsageCleanupStatusResponse'],['/accounts/2/quality-history','AccountQualityHistoryResponse'],['/accounts/2/effective','AccountEffective'],['/routes/effective?id=1','RouteEffective'],['/prompt-injection/catalog','PromptInjectionCatalog'],
];
for(const [path,dto]of routes)for(const platform of ['all','claude','gemini']){
 const result=api.handle('GET',`/api/admin${path}${path.includes('?')?'&':'?'}platform=${platform}`);assert.equal(result.status,200,path);
 const issues=validateDto(dto,result.data);errors.push(...issues.map(x=>`${path} [${platform}] ${x}`));checked.push({path,dto,platform,issues:issues.length});
}
const invalid=api.handle('GET','/api/admin/accounts?platform=bad');assert.equal(invalid.status,400);
assert.equal(api.handle('GET','/api/admin/not-implemented').status,404);
assert.equal(api.handle('POST','/api/admin/not-implemented').status,404);
const all=api.handle('GET','/api/admin/usage-records').data.records;
const gemini=api.handle('GET','/api/admin/usage-records?platform=gemini').data.records;
const claude=api.handle('GET','/api/admin/usage-records?platform=claude').data.records;
assert.equal(all.length,gemini.length+claude.length);
assert(gemini.every(r=>r.platform==='gemini'&&r.cacheCreationInputTokens===0&&r.cacheCreation5mInputTokens===0&&r.cacheCreation1hInputTokens===0));
assert(gemini.every(r=>r.rawUpstreamUsage.thoughtsTokenCount===60&&r.rawUpstreamUsage.promptTokensDetails.length===2));
assert.equal(gemini[0].accountBilling.rawUsage.outputTokens,gemini[0].rawUpstreamUsage.candidatesTokenCount+gemini[0].rawUpstreamUsage.thoughtsTokenCount);
const prices=api.handle('GET','/api/admin/model-pricing?platform=gemini').data.models;
assert(prices.every(r=>r.pricing.cacheCreationInputTokenCost===0&&r.pricing.cacheCreation1hInputTokenCost===0&&r.pricing.cacheReadInputTokenCostAboveThreshold===0));
assert.equal(api.state.runtime.accounts.platforms.gemini.globalMaxConcurrentRequests,0);
assert.equal(api.state.runtime.accounts.platforms.claude.maxQueuedRequests,undefined);
const seriesA=api.handle('GET','/api/admin/usage-dashboard/overview/series?platform=claude').data.series;
const seriesB=api.handle('GET','/api/admin/usage-dashboard/overview/series?platform=gemini').data.series;
assert.deepEqual(seriesA.map(p=>p.bucketStart),seriesB.map(p=>p.bucketStart));
const fixture=api.handle('GET','/api/admin/config/export').data;
assert.equal(fixture.formatVersion,2);assert(fixture.accounts.every(a=>['gemini','claude'].includes(a.platform)));
const summaryAll=api.handle('GET','/api/admin/usage-summary').data.totalRequests;
assert.equal(summaryAll,api.handle('GET','/api/admin/usage-summary?platform=claude').data.totalRequests+api.handle('GET','/api/admin/usage-summary?platform=gemini').data.totalRequests);
assert.equal(PAGE_PATHS.length,13);
const mutationChecks=[
 ['POST','/prompt-injection/preview',{},'PromptInjectionPreviewResponse'],
 ['POST','/usage-records/cleanup/preview',{platform:'gemini'},'UsageCleanupPreviewResponse'],
 ['POST','/usage-records/cleanup/start',{platform:'gemini'},'UsageCleanupStatusResponse'],
 ['POST','/usage-records/cleanup/cancel',{},'UsageCleanupStatusResponse'],
 ['POST','/usage-records/cleanup/resume',{jobId:'synthetic-g6-cleanup'},'UsageCleanupStatusResponse'],
 ['POST','/config/import?dry_run=true',fixture,'TransferReport'],
 ['POST','/model-capabilities/discover?platform=gemini',{},'ModelCatalogDiscoverResponse'],
 ['POST','/model-capabilities/adopt',{platform:'gemini',models:[]},'ModelCatalogAdoptResponse'],
 ['PATCH','/model-capabilities/gemini-g6-synthetic/listed?platform=gemini',{listed:false},'ModelCapabilityItem'],
 ['POST','/accounts/2/supported-models/discover',{},'SupportedModelsResponse'],
 ['POST','/accounts/2/test',{model:'gemini-g6-synthetic'},'AccountTestResponse'],
 ['POST','/accounts/1/copy',{targetPlatform:'gemini'},'Account'],
 ['POST','/route-scenarios/1/apply',{},'RouteScenarioApplyResponse'],
];
for(const [method,path,body,dto] of mutationChecks){
 const result=api.handle(method,`/api/admin${path}`,body);assert.equal(result.status,200,path);
 const issues=validateDto(dto,result.data);errors.push(...issues.map(x=>`${method} ${path} ${x}`));checked.push({method,path,dto,issues:issues.length});
}
assert.equal(api.handle('GET','/api/admin/accounts?platform=gemini').data.accounts.every(a=>a.platform==='gemini'),true);
const geminiCleanup=api.handle('POST','/api/admin/usage-records/cleanup/start',{platform:'gemini'}).data;
assert.equal(geminiCleanup.platform,'gemini');
assert.equal(api.handle('GET','/api/admin/usage-records/cleanup/status').data.platform,'gemini');
assert.equal(api.handle('POST','/api/admin/usage-records/cleanup/resume',{jobId:'wrong'}).status,404);
const configPackage=await import('./source-defaults.mjs').then(m=>m.sourceModule('ui/src/api/config-package.ts'));
assert.equal(configPackage.parseConfigPackage(fixture).formatVersion,2);
assert.deepEqual(configPackage.configPlatformCounts(fixture).counts,{claude:{accounts:1,modelPricing:1,manualModels:1},gemini:{accounts:1,modelPricing:1,manualModels:1}});
writeFileSync(new URL('./transfer-fixture-v2.json',import.meta.url),JSON.stringify(fixture,null,2)+'\n');
const version1=structuredClone(fixture);version1.formatVersion=1;for(const collection of ['accounts','modelPricing','manualModels'])for(const item of version1[collection])delete item.platform;
configPackage.parseConfigPackage(version1);
assert.equal(configPackage.configPlatformCounts(version1).legacyDefaults,6);
writeFileSync(new URL('./transfer-fixture-v1.json',import.meta.url),JSON.stringify(version1,null,2)+'\n');
const routeArray=api.handle('GET','/api/admin/routes').data;
assert(Array.isArray(routeArray)&&routeArray.length===5);
routeArray.forEach(route=>errors.push(...validateDto('RouteConfig',route)));
assert.equal(api.handle('POST','/api/admin/config/import?dry_run=true',version1).data.defaultedClaudeEntries,6);
assert.equal(api.handle('POST','/api/admin/config/import?dry_run=true',{formatVersion:1}).status,400);
assert.equal(api.handle('GET','/api/admin/route-scenarios/999/preview').status,404);
assert.equal(api.handle('POST','/api/admin/route-scenarios/999/apply').status,404);
assert.equal(api.handle('POST','/api/admin/accounts/999/test',{}).status,404);
const stable=createMockApi(buildFixtures(new Date('2026-12-04T06:00:00.000Z')));
const get=(path)=>stable.handle('GET','/api/admin'+path).data;
const allSeries=get('/usage-dashboard/overview/series').series;
const claudeSeries=get('/usage-dashboard/overview/series?platform=claude').series;
const geminiSeries=get('/usage-dashboard/overview/series?platform=gemini').series;
for(let i=0;i<allSeries.length;i++)for(const key of ['requests','inputTokens','outputTokens','cacheReadInputTokens','cacheCreationInputTokens'])assert.equal(allSeries[i].all[key],claudeSeries[i].all[key]+geminiSeries[i].all[key],`series additive ${i} ${key}`);
assert.equal(allSeries.reduce((count,item)=>count+item.all.requests,0),all.length);
assert(get('/usage-dashboard/account-risk?platform=gemini').rawCache.minReadTokens>0);
assert.equal(get('/usage-records?source=missing').total,0);
assert.equal(get('/usage-records?minCacheRead=999999').total,0);
assert.equal(get('/usage-records?conversationId=g6-conversation-gemini').total,6);
assert.equal(get('/usage-records?route=/cc').total,12);
assert.equal(get('/usage-records?route=/ha').total,0);
assert.equal(get('/audit-logs?success=false').records.length,0);
assert.equal(get('/audit-logs?actions=missing').records.length,0);
assert.equal(get('/audit-logs?account=Gemini').records.length,2);
assert.equal(get('/audit-logs?objectType=missing').records.length,0);
assert.equal(get('/audit-logs?q=Gemini').records.length,2);
const badAccount=structuredClone(get('/accounts').accounts[0]);delete badAccount.platform;
assert(validateDto('Account',badAccount).some(issue=>issue.includes('platform')));
const badCatalog=structuredClone(get('/prompt-injection/catalog'));badCatalog.items[0].category='not-a-category';
assert(validateDto('PromptInjectionCatalog',badCatalog).length>0);
const badSummary=structuredClone(get('/usage-summary'));badSummary.totalRequests='not-a-number';
assert(validateDto('UsageSummary',badSummary).length>0);
const result={source:MOCK_SOURCE,mode:'offline pure construction and source TypeScript required-field validation; no sockets/browser/services',checks:checked.length,checked,errors,pages:PAGE_PATHS,upstreamCalls:0};
writeFileSync(new URL('./selfcheck-result.json',import.meta.url),JSON.stringify(result,null,2)+'\n');
console.log(JSON.stringify({checks:checked.length,errors:errors.length,firstErrors:errors.slice(0,50)}));
if(errors.length)process.exitCode=1;
