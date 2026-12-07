import assert from 'node:assert/strict';
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { createMockApi } from './responses.mjs';
import { buildFixtures, MOCK_SOURCE } from './fixtures.mjs';
import { validateDto } from './dto-schema.mjs';
import { sourceModule, sourceRepo } from './source-defaults.mjs';
import { browserCase } from './server.mjs';

const checked=[];
function check(name,run){run();checked.push(name)}
const fresh=()=>createMockApi(buildFixtures(new Date('2026-12-05T06:00:00.000Z')));
check('case selector uses current browser page without mutating product code',()=>{
 assert.equal(browserCase({headers:{referer:'http://127.0.0.1:39486/ui/usage?platform=gemini&g6case=cleanup-claude'}}),'cleanup-claude');
 assert.equal(browserCase({headers:{referer:'invalid'}}),'normal');
});
check('hidden listed=false survives the actual source form payload and mock persistence',()=>{
 const api=fresh(),context={case:'hidden-model'};
 const before=api.handle('GET','/api/admin/model-capabilities?platform=gemini',{},context).data.models[0];
 assert.equal(before.listed,false);
 const {formFromModel,buildManualPayload}=sourceModule('ui/src/features/models/model-form.ts');
 const pricing=api.state.prices.find(item=>item.platform==='gemini').pricing;
 const form=formFromModel('gemini',before,pricing);
 assert.equal(form.listed,false);
 assert.equal(typeof buildManualPayload,'function');
 const payload=buildManualPayload(form,'gemini');
 assert.equal(payload.listed,false);
 const saved=api.handle('POST','/api/admin/model-capabilities/manual',payload,context);
 assert.equal(saved.status,200);
 assert.equal(saved.data.platform,'gemini');
 assert.equal(api.handle('GET','/api/admin/model-capabilities?platform=gemini',{},context).data.models[0].listed,false);
 assert.equal(api.state.prices.find(item=>item.platform==='gemini').pricing.cacheReadInputTokenCostAboveThreshold,0);
});
check('hidden fixture never masks an accidental listed=true save on refetch',()=>{
 const api=fresh(),context={case:'hidden-model'};
 const model=api.handle('GET','/api/admin/model-capabilities?platform=gemini',{},context).data.models[0];
 api.handle('POST','/api/admin/model-capabilities/manual',{...model,listed:true},context);
 assert.equal(api.handle('GET','/api/admin/model-capabilities?platform=gemini',{},context).data.models[0].listed,true);
});
check('persisted Claude cleanup remains Claude while the page filters Gemini',()=>{
 const api=fresh(),context={case:'cleanup-claude'};
 const status=api.handle('GET','/api/admin/usage-records/cleanup/status?platform=gemini',{},context).data;
 assert.equal(status.platform,'claude');assert.equal(status.status,'paused');assert.equal(status.processedRows,8);
 assert.deepEqual(validateDto('UsageCleanupStatusResponse',status),[]);
 const {cleanupTaskScope}=sourceModule('ui/src/features/usage/usage-cleanup-scope.ts');
 const scope=cleanupTaskScope(status,'gemini');
 assert.equal(scope.label,'Claude');assert(scope.notice.includes('此任务属于Claude，当前筛选为Gemini'));
 const resumed=api.handle('POST','/api/admin/usage-records/cleanup/resume',{jobId:status.jobId},context).data;
 assert.equal(resumed.platform,'claude');assert.equal(resumed.status,'completed');
});
check('history gap is exact structured HTTP409 for Gemini statistics while records and None remain available',()=>{
 const api=fresh(),context={case:'history-gap'};
 for(const path of ['/usage-summary','/usage-dashboard/overview/summary','/usage-dashboard/overview/series','/usage-dashboard/overview/rankings','/usage-dashboard/account-risk']){
  const response=api.handle('GET','/api/admin'+path+'?platform=gemini',{},context);
  assert.equal(response.status,409);
  assert.deepEqual(validateDto('UsagePlatformHistoryIncomplete',response.data),[]);
  assert.deepEqual(Object.keys(response.data).sort(),['availableFrom','code','platform','sampleScope']);
  assert.equal(response.data.code,'platform_statistics_history_incomplete');assert.equal(response.data.platform,'gemini');
 }
 assert.equal(api.handle('GET','/api/admin/usage-records?platform=gemini',{},context).status,200);
 assert.equal(api.handle('GET','/api/admin/usage-summary',{},context).status,200);
 const {analysisError}=sourceModule('ui/src/features/shared/analysis-platform.ts');
 assert(analysisError({response:{status:409,data:{code:'platform_statistics_history_incomplete'}}}).includes('平台历史汇总覆盖不足'));
 assert.equal(analysisError({response:{status:409,data:{code:'other_conflict'}}}),undefined);
});
check('normal Some responses carry current platform coverage metadata',()=>{
 const api=fresh();
 for(const platform of ['claude','gemini'])for(const path of ['/usage-summary','/usage-dashboard/overview/summary','/usage-dashboard/account-risk']){
  const response=api.handle('GET','/api/admin'+path+'?platform='+platform);
  assert.equal(response.status,200);assert.equal(response.data.platform,platform);
  assert.deepEqual(validateDto('UsagePlatformCoverage',response.data.coverage),[]);
 }
});
const dist=readFileSync(`${sourceRepo}/ui/dist/index.html`);
const result={source:MOCK_SOURCE,status:'passed',mode:'pure in-process fixtures and current source DTO/form helpers; no server, browser, Cargo or external requests',checks:checked.length,checked,distIndexSha256:createHash('sha256').update(dist).digest('hex')};
writeFileSync(new URL('./final-selfcheck-result.json',import.meta.url),JSON.stringify(result,null,2)+'\n');
console.log(JSON.stringify(result));
