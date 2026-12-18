import http from 'node:http';
import { randomUUID } from 'node:crypto';
import { writeFileSync } from 'node:fs';
import { B2_POLICY, PLATFORMS, phaseMetrics, partitionSnapshot, saturated, drained, comparePhases, correlateArrivals } from './lib/mixed-platform-contract.mjs';
import { processSample, resourceSummary } from './lib/process-sample.mjs';
import { resolveLoadTarget } from './validation-target.mjs';
import { createB2JsonClient, accountRestoreEvidence } from './lib/b2-management.mjs';

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
/**
 * 一条路由只属于一个平台，平台由前缀决定：Claude 流量走已有的 /claude/cc，Gemini 流量走本次运行临时建在 /gemini 下的路由。
 * 路由键（配置里的 prefix）就是请求地址的前缀。
 */
export function b2RoutePrefixes(runId, instanceMode = 'disposable') {
  if (instanceMode === 'project') return { claude: `/claude/b2-${runId}`, gemini: `/gemini/b2-${runId}` };
  return { claude: '/claude/cc', gemini: `/gemini/b2-${runId}` };
}
export function b2RequestPath(platform, prefixes, model) {
  if (!PLATFORMS.includes(platform)) throw new Error('B2 request requires a known platform');
  return platform === 'gemini'
    ? `${prefixes.gemini}/v1beta/models/${model}:generateContent`
    : `${prefixes.claude}/v1/messages`;
}
/** 测试期间的路由表：/claude/cc 改成无缓存的 Claude 路由，另在 /gemini 下加一条无缓存的 Gemini 路由；其余路由原样保留。 */
export function b2Routes(originalRoutes, prefixes, runId, testAccounts) {
  if (testAccounts) {
    if (PLATFORMS.some((p) => !testAccounts[p]?.id)) throw new Error('B2 requires scoped account IDs');
    if (originalRoutes.some((r) => Object.values(prefixes).includes(r.prefix))) throw new Error('B2 route already exists');
    return [...originalRoutes, ...PLATFORMS.map((platform) => ({
      prefix: prefixes[platform], name: `B2 ${runId} ${platform}`, enabled: true,
      cachePolicy: { cacheType: 'no_cache' }, features: {}, promptInjection: {},
      accountRule: { mode: 'allow_list', rules: [String(testAccounts[platform].id)] },
      modelRule: { mode: 'allow_all', rules: [] },
    }))];
  }
  const cc = originalRoutes.find((r) => r.prefix === prefixes.claude);
  if (!cc) throw new Error('matrix requires existing /claude/cc route');
  const policy = { enabled: true, cachePolicy: { cacheType: 'no_cache' }, features: {}, promptInjection: {},
    accountRule: { mode: 'allow_all', rules: [] }, modelRule: { mode: 'allow_all', rules: [] } };
  const { platform: _platform, ...claudeRoute } = cc;
  return [
    ...originalRoutes.map((r) => r.id === cc.id ? { ...claudeRoute, ...policy } : r),
    { id: 0, prefix: prefixes.gemini, name: `B2 ${runId} gemini`, ...policy, platform: 'gemini' },
  ];
}
export function b2RequestHeaders(platform, apiKey, body) {
  if (!PLATFORMS.includes(platform)) throw new Error('B2 request requires a known platform');
  return { 'content-type': 'application/json', 'content-length': Buffer.byteLength(body),
    [platform === 'gemini' ? 'x-goog-api-key' : 'x-api-key']: apiKey };
}
function localUrl(value) {
  const url = new URL(value);
  if (url.protocol !== 'http:' || !['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname)
      || !url.port || url.port === '9022' || url.username || url.password || url.pathname !== '/') {
    throw new Error('B2 requires an explicit loopback HTTP origin outside protected port 9022');
  }
  return url;
}

export function validateB2Storage(writer, ready) {
  if (writer?.accepting !== true || writer.postgresEnabled !== true || typeof writer.redisEnabled !== 'boolean') {
    throw new Error('B2 requires an accepting PostgreSQL usage writer and explicit observability Redis state');
  }
  if (ready?.status !== 'ready' || ['postgres', 'redis', 'redisRuntimeEvents'].some((name) => ready.checks?.[name] !== true)) {
    throw new Error('B2 requires ready real PostgreSQL, business Redis and Redis runtime events');
  }
  return { postgresEnabled: writer.postgresEnabled, observabilityRedisEnabled: writer.redisEnabled,
    accepting: writer.accepting, readinessChecks: ready.checks };
}

export function preSetupDrainSnapshot(body, ready, upstream) {
  if (!Array.isArray(body?.accounts)) throw new Error('cleanup: missing account status list');
  for (const [name, summary] of [['summary', body.summary], ...PLATFORMS.map((p) => [`byPlatform.${p}`, body.byPlatform?.[p]])]) {
    for (const field of ['globalInFlight', 'queuedRequests', 'inFlightTotal']) {
      if (!Number.isFinite(summary?.[field]) || summary[field] < 0) throw new Error(`cleanup: missing numeric ${name}.${field}`);
    }
  }
  if (body.accounts.some((row) => !Number.isFinite(row.inFlight) || row.inFlight < 0)) throw new Error('cleanup: missing numeric account inFlight');
  if (!Number.isFinite(ready?.dispatch?.pendingRedisReleases) || ready.dispatch.pendingRedisReleases < 0
      || !Number.isFinite(upstream?.held) || upstream.held < 0
      || PLATFORMS.some((p) => !Number.isFinite(upstream.active?.[p]) || upstream.active[p] < 0)) {
    throw new Error('cleanup: missing release or upstream activity evidence');
  }
  const empty = [body.summary, ...PLATFORMS.map((p) => body.byPlatform[p])]
    .every((summary) => summary.globalInFlight === 0 && summary.queuedRequests === 0 && summary.inFlightTotal === 0)
    && body.accounts.every((row) => row.inFlight === 0) && ready.dispatch.pendingRedisReleases === 0
    && upstream.held === 0 && PLATFORMS.every((p) => upstream.active[p] === 0);
  return { empty, summary: body.summary, byPlatform: body.byPlatform,
    accountInFlight: body.accounts.map((row) => ({ id: row.account?.id, inFlight: row.inFlight })),
    pendingRedisReleases: ready.dispatch.pendingRedisReleases, upstreamActive: upstream.active, held: upstream.held };
}

export async function runMixedPlatformIsolation(args) {
  resolveLoadTarget(args);
  const base = localUrl(args.baseUrl), mock = localUrl(args.poolMock);
  if (!args.adminKey) throw new Error('B2 requires --admin-key');
  const runId = randomUUID().replaceAll('-', '').slice(0, 16);
  const projectMode = args.instanceMode === 'project';
  const prefixes = b2RoutePrefixes(runId, args.instanceMode);
  const stable = (value) => JSON.stringify(value, (_, node) => node && typeof node === 'object' && !Array.isArray(node)
    ? Object.fromEntries(Object.entries(node).sort(([a], [b]) => a.localeCompare(b))) : node);
  const agent = new http.Agent({ keepAlive: true, maxSockets: 16 });
  const controllers = new Set(), blockers = [];
  const evidence = { scenario: 'mixed_platform_isolation', policy: B2_POLICY, runId,
    sources: { service: 'real candidate', storage: 'real isolated PostgreSQL and Redis required by matrix', upstream: 'local controlled protocol mock',
      schedulingLatency: 'same-host client Date.now() to upstream mock arrival; includes gateway and loopback HTTP, excludes mock response delay' },
    phases: [], requests: [], observations: [], managementOperations: [], cleanup: {}, problems: [], verdict: 'FAIL' };
  const accounts = {}, temporaryIds = [], disabledIds = [];
  let originalRuntime, originalRoutes, originalMock, originalAccounts, setupComplete = false;
  let managementPhase = 'setup', managementStep = 'capture_original';
  const sample = () => processSample(args.targetPid, { downstreamPort: base.port, upstreamPort: mock.port });
  const resources = [sample()];
  const json = createB2JsonClient({ base, adminKey: args.adminKey, operations: evidence.managementOperations,
    context: () => ({ phase: managementPhase, step: managementStep }) });
  const admin = (path, method, body) => json(base, `/api/admin/${path}`, method, body);
  const control = (body) => json(mock, '/__mixed_control', body ? 'POST' : 'GET', body);
  async function observe(label) {
    managementStep = label;
    const [body, ready, upstream] = await Promise.all([admin('accounts/status'), json(base, '/readyz'), control()]);
    const partitions = Object.fromEntries(PLATFORMS.map((p) => [p, partitionSnapshot(body, p, accounts[p].id, { scoped: projectMode })]));
    const row = { atMs: Date.now(), label, partitions, pendingRedisReleases: ready.dispatch?.pendingRedisReleases, upstreamActive: upstream.active, held: upstream.held };
    evidence.observations.push(row);
    return row;
  }
  async function waitFor(label, predicate, timeout = B2_POLICY.observationTimeoutMs) {
    const end = Date.now() + timeout;
    let consecutive = 0;
    while (Date.now() < end) {
      const row = await observe(label);
      consecutive = predicate(row) ? consecutive + 1 : 0;
      if (consecutive >= B2_POLICY.saturationSamples) return row;
      await sleep(B2_POLICY.pollMs);
    }
    throw new Error(`${label}: observation deadline exceeded`);
  }
  const allDrained = (row) => PLATFORMS.every((p) => drained(row.partitions[p]) && row.upstreamActive[p] === 0)
    && row.pendingRedisReleases === 0 && row.held === 0;
  function send(platform, phase, index) {
    const marker = `B2_${runId}_${platform}_${phase}_${index}`;
    const model = platform === 'gemini' ? 'b2-gemini-synthetic' : 'sonnet';
    const path = b2RequestPath(platform, prefixes, model);
    const data = JSON.stringify(platform === 'gemini'
      ? { contents: [{ role: 'user', parts: [{ text: marker }] }], generationConfig: { maxOutputTokens: 32 } }
      : { model, max_tokens: 32, stream: false, messages: [{ role: 'user', content: marker }] });
    const startedAtMs = Date.now(), start = performance.now(), controller = new AbortController();
    controllers.add(controller);
    let cancel;
    const promise = new Promise((resolve) => {
      let finished = false;
      const finish = (result) => {
        if (finished) return;
        finished = true;
        controllers.delete(controller);
        const row = { marker, platform, phase, startedAtMs, totalMs: performance.now() - start, ...result };
        evidence.requests.push(row);
        resolve(row);
      };
      const req = http.request(new URL(path, base), { method: 'POST', agent, signal: controller.signal,
        headers: b2RequestHeaders(platform, args.apiKey, data) }, (res) => {
        const ttfbMs = performance.now() - start;
        let text = '';
        res.setEncoding('utf8');
        res.on('data', (chunk) => { if (text.length < 8192) text += chunk; });
        res.on('end', () => {
          let value;
          try { value = JSON.parse(text); } catch {}
          const validBody = platform === 'gemini' ? Array.isArray(value?.candidates) && value.candidates.some((c) => c.finishReason === 'STOP')
            : value?.type === 'message' && value.stop_reason === 'end_turn';
          finish({ status: res.statusCode, ttfbMs, validBody, requestId: res.headers['request-id'] || res.headers['x-request-id'] || null });
        });
        res.on('error', (error) => finish({ status: 'read_error', validBody: false, error: error.code }));
      });
      const timer = setTimeout(() => controller.abort(), B2_POLICY.requestTimeoutMs);
      req.once('close', () => clearTimeout(timer));
      req.on('error', (error) => finish({ status: controller.signal.aborted ? 'cancelled' : 'connection_error', validBody: false, error: error.code }));
      cancel = () => controller.abort();
      req.end(data);
    });
    return { marker, promise, cancel: () => cancel() };
  }
  async function phase(platform, name, blockedPlatform) {
    const requests = [], started = Date.now(), problems = [];
    let observedTargetInFlight = false;
    let sampling = true;
    const sampler = (async () => {
      while (sampling) {
        const row = await observe(`${platform}_${name}`);
        if (row.partitions[platform].globalInFlight === 1 && row.partitions[platform].queuedRequests === 0) observedTargetInFlight = true;
        if (blockedPlatform && (!saturated(row.partitions[blockedPlatform]) || row.held !== 1 || row.upstreamActive[blockedPlatform] !== 1)) problems.push('other platform lost observed saturation during measurement');
        if (!blockedPlatform && !drained(row.partitions[PLATFORMS.find((p) => p !== platform)])) problems.push('baseline has other-platform traffic');
        await sleep(B2_POLICY.pollMs);
      }
    })().catch((error) => { problems.push(`status observation failed: ${error.message}`); });
    try {
      for (let i = 0; i < B2_POLICY.requestsPerPhase; i += 1) requests.push(await send(platform, name, i).promise);
    } finally { sampling = false; await sampler; }
    const upstream = await control();
    correlateArrivals(requests.filter((r) => r.status === 200), upstream.arrivals);
    const metrics = phaseMetrics(requests);
    if (!observedTargetInFlight) problems.push('target platform was never observed in flight');
    if (metrics.okRate < B2_POLICY.okRateMin) problems.push(`ok rate ${metrics.okRate} < ${B2_POLICY.okRateMin}`);
    if (requests.some((r) => !r.requestId)) problems.push('missing service request id');
    const result = { phase: `${platform}_${name}`, platform, blockedPlatform, concurrency: 1, durationMs: Date.now() - started,
      total: metrics.total, byStatus: metrics.byStatus, okRate: metrics.okRate * 100, p95: metrics.totalMs.p95,
      metrics, problems, verdict: problems.length ? 'FAIL' : 'PASS' };
    evidence.phases.push(result);
    evidence.problems.push(...problems.map((x) => `${result.phase}: ${x}`));
    return result;
  }
  async function releaseBlockers(label) {
    for (const request of blockers) request.cancel();
    await Promise.all(blockers.splice(0).map((r) => r.promise));
    await control({ holdPlatforms: [], release: true });
    return waitFor(label, allDrained, B2_POLICY.drainTimeoutMs);
  }
  async function drainBeforeSetup() {
    for (const controller of controllers) controller.abort();
    await Promise.all(blockers.splice(0).map((request) => request.promise));
    const deadline = Date.now() + B2_POLICY.drainTimeoutMs;
    let consecutive = 0;
    while (Date.now() < deadline) {
      const [body, ready, upstream] = await Promise.all([admin('accounts/status'), json(base, '/readyz'), control()]);
      const row = { atMs: Date.now(), label: 'final_before_setup_drained', ...preSetupDrainSnapshot(body, ready, upstream) };
      evidence.observations.push(row);
      consecutive = row.empty ? consecutive + 1 : 0;
      if (consecutive >= B2_POLICY.saturationSamples) return row;
      await sleep(B2_POLICY.pollMs);
    }
    throw new Error('cleanup before setup: real partition/account/upstream drain deadline exceeded');
  }
  try {
    [originalRuntime, originalRoutes, originalAccounts, originalMock] = await Promise.all([
      admin('config/runtime'), admin('routes'), admin('accounts'), control(),
    ]);
    if (originalMock.held || Object.values(originalMock.active).some(Boolean)) throw new Error('mixed mock already active');
    managementStep = 'storage_ready';
    const [storage, ready] = await Promise.all([admin('usage-writer-stats'), json(base, '/readyz')]);
    evidence.storage = validateB2Storage(storage, ready);
    managementStep = 'idle_before_setup';
    const before = await admin('accounts/status');
    if (before.summary.globalInFlight !== 0 || before.summary.queuedRequests !== 0) throw new Error('service must be idle before B2 setup');
    for (const account of projectMode ? [] : originalAccounts.accounts) {
      managementStep = `disable_account_${account.id}`;
      if (account.enabled) { await admin(`accounts/${account.id}/enabled`, 'POST', { enabled: false }); disabledIds.push(account.id); }
    }
    for (const platform of PLATFORMS) {
      managementStep = `create_${platform}_account`;
      const response = await admin('accounts', 'POST', { platform, name: `B2-${runId}-${platform}`, baseUrl: mock.origin,
        apiKey: `b2-local-${runId}-${platform}`, authType: platform === 'gemini' ? 'x_goog_api_key' : 'x_api_key',
        enabled: true, priority: 0, maxConcurrentRequests: 1, usageProjectionMode: 'pass_through', preOutputStreamRetryMode: 'disabled',
        modelMappingMode: 'passthrough', supportedModels: [], routeMode: 'allow_all', routeRules: [] });
      accounts[platform] = response; temporaryIds.push(response.id);
    }
    managementStep = 'configure_routes';
    await admin('routes', 'PUT', b2Routes(originalRoutes, prefixes, runId, projectMode ? accounts : undefined));
    managementStep = 'configure_runtime';
    const configured = await admin('config/runtime', 'PUT', { accounts: { ...originalRuntime.accounts, enabled: true, capacityMode: 'wait',
      globalMaxConcurrentRequests: 1, maxQueuedRequests: 2, dispatchMaxWaitSecs: 60,
      requestTimeoutSecs: 60, streamRequestTimeoutSecs: 60, qualityAwareSchedulingEnabled: false,
      samePoolRetryCount: 0, retryOnNetworkError: false, retryOnProtocolError: false,
      platforms: { claude: { globalMaxConcurrentRequests: 1, maxQueuedRequests: 2 }, gemini: { globalMaxConcurrentRequests: 1, maxQueuedRequests: 2 } } },
      requestAdmission: { rpm: 0, maxConcurrentRequests: 0, maxQueuedRequests: 0, queueTimeoutMs: 0 } });
    for (const platform of PLATFORMS) {
      const capacity = configured.accounts.platforms?.[platform];
      if (capacity?.globalMaxConcurrentRequests !== 1 || capacity?.maxQueuedRequests !== 2) throw new Error(`${platform}: runtime capacity override not applied`);
    }
    evidence.config = { perAccountConcurrency: 1, platformGlobalMax: 1, platformQueueMax: 2, mockResponseDelayMs: 150, testedEndpoints: PLATFORMS.map((p) => b2RequestPath(p, prefixes, p === 'gemini' ? 'b2-gemini-synthetic' : 'sonnet')) };
    managementStep = 'configure_mock';
    await control({ holdPlatforms: [], release: true, reset: true, headerDelayMs: 150 });
    setupComplete = true;
    managementPhase = 'measurement';
    await waitFor('setup_drained', allDrained);
    for (const platform of PLATFORMS) {
      for (let i = 0; i < B2_POLICY.warmupRequests; i += 1) {
        const warmup = await send(platform, 'warmup', i).promise;
        if (warmup.status !== 200 || !warmup.validBody) throw new Error(`${platform}: warmup failed`);
      }
      await waitFor(`${platform}_prebaseline_drained`, allDrained);
      const baseline = await phase(platform, 'baseline');
      await waitFor(`${platform}_baseline_drained`, allDrained);
      const other = PLATFORMS.find((p) => p !== platform);
      await control({ holdPlatforms: [other] });
      blockers.push(send(other, `${platform}_held`, 0));
      await waitFor(`${other}_slot_held`, (row) => row.partitions[other].globalInFlight === 1 && row.upstreamActive[other] === 1 && row.held === 1);
      blockers.push(send(other, `${platform}_queued`, 1), send(other, `${platform}_queued`, 2));
      await waitFor(`${other}_fully_saturated`, (row) => saturated(row.partitions[other]) && drained(row.partitions[platform]) && row.held === 1);
      const loaded = await phase(platform, 'other_saturated', other);
      const comparison = comparePhases(baseline.metrics, loaded.metrics);
      loaded.comparison = { baseline: baseline.phase, policy: B2_POLICY, problems: comparison };
      loaded.problems.push(...comparison);
      evidence.problems.push(...comparison.map((x) => `${loaded.phase}: ${x}`));
      if (comparison.length) loaded.verdict = 'FAIL';
      await releaseBlockers(`${other}_released`);
      const recovery = await phase(platform, 'recovery');
      const recoveryComparison = comparePhases(baseline.metrics, recovery.metrics);
      recovery.comparison = { baseline: baseline.phase, problems: recoveryComparison };
      recovery.problems.push(...recoveryComparison);
      evidence.problems.push(...recoveryComparison.map((x) => `${recovery.phase}: ${x}`));
      if (recoveryComparison.length) recovery.verdict = 'FAIL';
      await waitFor(`${platform}_recovery_drained`, allDrained);
      resources.push(sample());
    }
  } catch (error) {
    evidence.problems.push(String(error.stack || error));
  } finally {
    managementPhase = 'drain';
    managementStep = 'final_drain';
    try {
      evidence.cleanup.drainMode = setupComplete ? 'configured_partitions' : 'incomplete_setup_status';
      if (setupComplete) await releaseBlockers('final_drained');
      else await drainBeforeSetup();
      evidence.cleanup.partitionDrain = true;
    } catch (error) { evidence.cleanup.partitionDrain = false; evidence.problems.push(`drain: ${error.message}`); }
    for (const controller of controllers) controller.abort();
    managementPhase = 'restore';
    managementStep = 'restore_original_state';
    const cleanupErrors = [];
    for (const id of temporaryIds) try { await admin(`accounts/${id}`, 'DELETE'); } catch (error) { cleanupErrors.push(`delete temporary ${id}: ${error.message}`); }
    if (originalRoutes) try { await admin('routes', 'PUT', originalRoutes); } catch (error) { cleanupErrors.push(`routes restore: ${error.message}`); }
    if (originalRuntime) try { await admin('config/runtime', 'PUT', { accounts: originalRuntime.accounts, requestAdmission: originalRuntime.requestAdmission }); } catch (error) { cleanupErrors.push(`runtime restore: ${error.message}`); }
    for (const id of disabledIds) try { await admin(`accounts/${id}/enabled`, 'POST', { enabled: true }); } catch (error) { cleanupErrors.push(`account restore ${id}: ${error.message}`); }
    if (originalMock && setupComplete) try { await control({ holdPlatforms: originalMock.holdPlatforms, headerDelayMs: originalMock.headerDelayMs, release: true }); } catch (error) { cleanupErrors.push(`mock restore: ${error.message}`); }
    try {
      managementStep = 'verify_original_state';
      const [runtime, routes, current, upstream] = await Promise.all([admin('config/runtime'), admin('routes'), admin('accounts'), control()]);
      if (originalRuntime && stable(runtime.accounts) !== stable(originalRuntime.accounts)) cleanupErrors.push('runtime accounts restore mismatch');
      if (originalRuntime && stable(runtime.requestAdmission) !== stable(originalRuntime.requestAdmission)) cleanupErrors.push('admission restore mismatch');
      if (originalRoutes && stable(routes) !== stable(originalRoutes)) cleanupErrors.push('routes restore mismatch');
      if (current.accounts.some((a) => temporaryIds.includes(a.id))) cleanupErrors.push('temporary accounts remain');
      if (originalAccounts) {
        const population = accountRestoreEvidence(originalAccounts.accounts, current.accounts);
        evidence.cleanup.accountPopulation = population;
        if (!population.restored) cleanupErrors.push('original account ID population or enabled state changed');
      }
      if (upstream.held || Object.values(upstream.active).some(Boolean)) cleanupErrors.push('mock requests still active');
      evidence.upstreamArrivals = upstream.arrivals;
      evidence.cleanup.restored = cleanupErrors.length === 0;
    } catch (error) { evidence.cleanup.restored = false; cleanupErrors.push(`restore verification: ${error.message}`); }
    evidence.cleanup.errors = cleanupErrors;
    evidence.problems.push(...cleanupErrors);
    agent.destroy();
    resources.push(sample());
    evidence.resources = resourceSummary(resources);
    if (resources.some((row) => row && !row.alive)) evidence.problems.push('candidate service exited');
    evidence.verdict = evidence.problems.length ? 'FAIL' : 'PASS';
    if (args.out) writeFileSync(args.out, JSON.stringify(evidence, null, 2));
  }
  console.log(`mixed_platform_isolation: ${evidence.verdict}; phases=${evidence.phases.length}; problems=${evidence.problems.length}`);
  process.exitCode = evidence.verdict === 'PASS' ? 0 : 1;
  return evidence;
}
