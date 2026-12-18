import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { B2_POLICY, phaseMetrics, partitionSnapshot, saturated, drained, comparePhases, correlateArrivals } from './lib/mixed-platform-contract.mjs';
import { createMixedPlatformMock, mixedMarker } from './lib/mixed-platform-mock.mjs';
import { validateB2Storage, preSetupDrainSnapshot, b2RequestHeaders, b2RoutePrefixes, b2RequestPath, b2Routes } from './mixed-platform-isolation.mjs';

test('B2 gives each platform its own single-platform route and keeps unrelated routes untouched', () => {
  const prefixes = b2RoutePrefixes('0123456789abcdef');
  // Route keys as stored in the config start with the platform and are the request address prefix.
  assert.deepEqual(prefixes, { claude: '/claude/cc', gemini: '/gemini/b2-0123456789abcdef' });
  assert.equal(b2RequestPath('claude', prefixes, 'sonnet'), '/claude/cc/v1/messages');
  assert.equal(b2RequestPath('gemini', prefixes, 'b2-gemini-synthetic'),
    '/gemini/b2-0123456789abcdef/v1beta/models/b2-gemini-synthetic:generateContent');
  assert.throws(() => b2RequestPath('unknown', prefixes, 'm'), /known platform/);

  const original = [
    { id: 1, prefix: '/claude', name: '/claude', enabled: true, cachePolicy: { cacheType: 'current_high_cache' } },
    // /claude/cc may carry an explicit platform field.
    { id: 2, prefix: '/claude/cc', name: '/claude/cc', enabled: false, platform: 'claude', cachePolicy: { cacheType: 'prefix_tool' },
      modelRule: { mode: 'allow_list', rules: ['x'] } },
    { id: 7, prefix: '/gemini/team', name: 'team', enabled: true, platform: 'gemini' },
  ];
  const snapshot = structuredClone(original);
  const routes = b2Routes(original, prefixes, '0123456789abcdef');
  assert.deepEqual(original, snapshot);
  assert.equal(routes.length, 4);
  assert.deepEqual(routes[0], original[0]);
  assert.deepEqual(routes[2], original[2]);
  const policy = { enabled: true, cachePolicy: { cacheType: 'no_cache' }, features: {}, promptInjection: {},
    accountRule: { mode: 'allow_all', rules: [] }, modelRule: { mode: 'allow_all', rules: [] } };
  // The Claude route carries no platform field at all; the Gemini route says so explicitly.
  assert.deepEqual(routes[1], { id: 2, prefix: '/claude/cc', name: '/claude/cc', ...policy });
  assert.deepEqual(routes[3], { id: 0, prefix: prefixes.gemini, name: 'B2 0123456789abcdef gemini', ...policy, platform: 'gemini' });
  assert.throws(() => b2Routes([original[0]], prefixes, 'x'), /existing \/claude\/cc route/);
});

test('B2 sends each protocol its accepted downstream key header without mixing platforms', () => {
  const key = 'synthetic-b2-test-key', body = JSON.stringify({ marker: '合成' });
  assert.deepEqual(b2RequestHeaders('gemini', key, body), {
    'content-type': 'application/json', 'content-length': Buffer.byteLength(body), 'x-goog-api-key': key,
  });
  assert.deepEqual(b2RequestHeaders('claude', key, body), {
    'content-type': 'application/json', 'content-length': Buffer.byteLength(body), 'x-api-key': key,
  });
  assert.throws(() => b2RequestHeaders('unknown', key, body), /known platform/);
});

test('project B2 uses scoped routes and preserves every original route', () => {
  const prefixes = b2RoutePrefixes('project-run', 'project');
  assert.deepEqual(prefixes, { claude: '/claude/b2-project-run', gemini: '/gemini/b2-project-run' });
  const original = [{ id: 4, prefix: '/claude/cc', enabled: true }];
  const accounts = { claude: { id: 11 }, gemini: { id: 12 } };
  const routes = b2Routes(original, prefixes, 'project-run', accounts);
  assert.deepEqual(routes.slice(0, 1), original);
  assert.equal(routes.length, 3);
  assert.deepEqual(routes[1].accountRule, { mode: 'allow_list', rules: ['11'] });
  assert.deepEqual(routes[2].accountRule, { mode: 'allow_list', rules: ['12'] });
  assert.throws(() => b2Routes(original, prefixes, 'project-run', { claude: accounts.claude }), /scoped account IDs/);
  assert.throws(() => b2Routes(routes, prefixes, 'project-run', accounts), /already exists/);
});

test('project B2 scopes account population while retaining real platform activity', () => {
  const body = { accounts: [
    { account: { id: 7, platform: 'gemini', enabled: true }, inFlight: 1 },
    { account: { id: 9, platform: 'gemini', enabled: true }, inFlight: 0 },
  ], byPlatform: { gemini: { globalInFlight: 1, queuedRequests: 2, inFlightTotal: 1 } } };
  assert.throws(() => partitionSnapshot(body, 'gemini', 7), /unexpected enabled/);
  assert.equal(saturated(partitionSnapshot(body, 'gemini', 7, { scoped: true })), true);
  body.byPlatform.gemini.globalInFlight = 2;
  body.byPlatform.gemini.inFlightTotal = 2;
  const busy = partitionSnapshot(body, 'gemini', 7, { scoped: true });
  assert.equal(busy.globalInFlight, 2);
  assert.equal(saturated(busy), false);
  assert.equal(drained(busy), false);
  assert.throws(() => partitionSnapshot(body, 'gemini', 8, { scoped: true }), /unexpected enabled/);
});

test('B2 validates PostgreSQL writer and actual business Redis readiness separately from optional observability', () => {
  const writer = { accepting: true, postgresEnabled: true, redisEnabled: false };
  const ready = { status: 'ready', checks: { postgres: true, redis: true, redisRuntimeEvents: true } };
  assert.equal(validateB2Storage(writer, ready).observabilityRedisEnabled, false);
  assert.equal(validateB2Storage({ ...writer, redisEnabled: true }, ready).observabilityRedisEnabled, true);
  assert.throws(() => validateB2Storage({ ...writer, postgresEnabled: false }, ready), /PostgreSQL usage writer/);
  assert.throws(() => validateB2Storage({ ...writer, accepting: false }, ready), /accepting/);
  assert.throws(() => validateB2Storage({ ...writer, redisEnabled: undefined }, ready), /explicit observability/);
  for (const field of ['postgres', 'redis', 'redisRuntimeEvents']) {
    assert.throws(() => validateB2Storage(writer, { ...ready, checks: { ...ready.checks, [field]: false } }), /real PostgreSQL, business Redis/);
  }
});

test('B2 incomplete setup drain uses real aggregate, partitions, all account activity and release evidence', () => {
  const empty = { globalInFlight: 0, queuedRequests: 0, inFlightTotal: 0 };
  const body = { summary: empty, byPlatform: { claude: empty, gemini: empty }, accounts: [] };
  const ready = { dispatch: { pendingRedisReleases: 0 } };
  const upstream = { active: { claude: 0, gemini: 0 }, held: 0 };
  assert.equal(preSetupDrainSnapshot(body, ready, upstream).empty, true);
  assert.equal(preSetupDrainSnapshot({ ...body, accounts: [{ account: { id: 10 }, inFlight: 1 }] }, ready, upstream).empty, false);
  assert.equal(preSetupDrainSnapshot({ ...body, byPlatform: { ...body.byPlatform, gemini: { ...empty, queuedRequests: 1 } } }, ready, upstream).empty, false);
  assert.equal(preSetupDrainSnapshot(body, { dispatch: { pendingRedisReleases: 1 } }, upstream).empty, false);
  assert.equal(preSetupDrainSnapshot(body, ready, { ...upstream, held: 1 }).empty, false);
  assert.throws(() => preSetupDrainSnapshot({ ...body, byPlatform: {} }, ready, upstream), /missing numeric/);
  assert.throws(() => preSetupDrainSnapshot(body, { dispatch: {} }, upstream), /missing release/);
});

test('B2 requires actual scoped global/queue/account saturation and drain', () => {
  const body = { accounts: [{ account: { id: 7, platform: 'gemini', enabled: true }, inFlight: 1 }],
    byPlatform: { gemini: { globalInFlight: 1, queuedRequests: 2, inFlightTotal: 1 } } };
  assert.equal(saturated(partitionSnapshot(body, 'gemini', 7)), true);
  assert.equal(saturated({ globalInFlight: 1, queuedRequests: 1, inFlightTotal: 1, accountInFlight: 1 }), false);
  assert.equal(saturated({ globalInFlight: 2, queuedRequests: 2, inFlightTotal: 1, accountInFlight: 1 }), false);
  assert.throws(() => partitionSnapshot({ accounts: body.accounts, summary: body.byPlatform.gemini }, 'gemini', 7), /missing byPlatform/);
  assert.throws(() => partitionSnapshot(body, 'gemini', 8), /unexpected enabled/);
  assert.equal(drained({ globalInFlight: 0, queuedRequests: 0, inFlightTotal: 0, accountInFlight: 0 }), true);
  assert.equal(drained({ globalInFlight: 0, queuedRequests: 0, inFlightTotal: 1, accountInFlight: 0 }), false);
});

test('B2 latency and success verdict compares baseline with explicit fixed budgets', () => {
  const records = Array.from({ length: 20 }, (_, i) => ({ status: 200, validBody: true, arrivalMs: i + 1, ttfbMs: i + 151, totalMs: i + 152 }));
  const baseline = phaseMetrics(records);
  assert.equal(B2_POLICY.requestsPerPhase, 20);
  assert.deepEqual(baseline.arrivalMs, { p50: 10, p95: 19, p99: 20 });
  assert.deepEqual(comparePhases(baseline, baseline), []);
  const slow = phaseMetrics(records.map((r) => ({ ...r, arrivalMs: r.arrivalMs + 1000 })));
  assert.match(comparePhases(baseline, slow).join(' '), /arrivalMs p95/);
  const errors = phaseMetrics(records.map((r, i) => i === 0 ? { ...r, status: 529, validBody: false } : r));
  assert.match(comparePhases(baseline, errors).join(' '), /ok rate|success rate/);
  assert.match(comparePhases(baseline, phaseMetrics([])).join(' '), /incomplete|missing/);
});

test('B2 arrival evidence binds exact marker and platform, duplicate/missing evidence fails', () => {
  const requests = [{ marker: 'B2_fixed_claude', platform: 'claude', startedAtMs: 100 }];
  correlateArrivals(requests, [{ marker: 'B2_fixed_claude', platform: 'claude', arrivedAtMs: 117 }]);
  assert.equal(requests[0].arrivalMs, 17);
  assert.throws(() => correlateArrivals(requests, []), /missing/);
  assert.throws(() => correlateArrivals(requests, [{ marker: 'B2_fixed_claude', platform: 'gemini', arrivedAtMs: 117 }]), /wrong platform/);
  assert.throws(() => correlateArrivals(requests, [{ marker: 'B2_fixed_claude', platform: 'claude', arrivedAtMs: 99 }]), /invalid/);
  assert.throws(() => correlateArrivals([], [{ marker: 'duplicate' }, { marker: 'duplicate' }]), /duplicate/);
});

test('B2 mock control is isolated from existing Anthropic control and recognizes both request forms', () => {
  assert.equal(mixedMarker({ messages: [{ content: 'B2_run_claude_baseline_0' }] }), 'B2_run_claude_baseline_0');
  assert.equal(mixedMarker({ contents: [{ parts: [{ text: 'B2_run_gemini_held_0' }] }] }), 'B2_run_gemini_held_0');
  assert.equal(mixedMarker({ messages: [{ content: 'ordinary old scenario' }] }), undefined);
  const mock = createMixedPlatformMock();
  assert.deepEqual(mock.snapshot().active, { claude: 0, gemini: 0 });
  assert.equal(mock.snapshot().headerDelayMs, 150);
  assert.deepEqual(mock.patch({ holdPlatforms: ['gemini'] }).holdPlatforms, ['gemini']);
  assert.deepEqual(mock.patch({ holdPlatforms: [], release: true, reset: true }).holdPlatforms, []);
  assert.throws(() => mock.patch({ holdPlatforms: ['unknown'] }), /invalid mixed/);
  assert.throws(() => mock.patch({ headerDelayMs: 60000 }), /outside/);
});

test('held requests release or close without leaving mock active counters; Gemini response has thinking usage', async () => {
  class Response extends EventEmitter {
    destroyed = false;
    writeHead(status, headers) { this.status = status; this.headers = headers; }
    end(body) { this.body = JSON.parse(body); this.emit('close'); }
    destroy() { this.destroyed = true; this.emit('close'); }
  }
  const mock = createMixedPlatformMock();
  mock.patch({ headerDelayMs: 0, holdPlatforms: ['gemini'] });
  const response = new Response();
  const pending = mock.respond({}, response, { contents: [{ parts: [{ text: 'B2_test_gemini_held' }] }] }, 'gemini', 'synthetic');
  assert.equal(mock.snapshot().held, 1);
  assert.deepEqual(mock.snapshot().active, { claude: 0, gemini: 1 });
  assert.throws(() => mock.patch({ reset: true }), /cannot reset active/);
  mock.patch({ holdPlatforms: [], release: true });
  await pending;
  assert.equal(response.status, 200);
  assert.equal(response.body.candidates[0].finishReason, 'STOP');
  assert.deepEqual(response.body.usageMetadata, { promptTokenCount: 30, cachedContentTokenCount: 10, candidatesTokenCount: 4, thoughtsTokenCount: 2, totalTokenCount: 36 });
  assert.equal(mock.snapshot().held, 0);
  assert.deepEqual(mock.snapshot().active, { claude: 0, gemini: 0 });
  mock.patch({ holdPlatforms: ['claude'] });
  const cancelled = new Response();
  const closed = mock.respond({}, cancelled, { model: 'sonnet', messages: [{ content: 'B2_test_claude_cancelled' }] }, 'claude', 'sonnet');
  cancelled.destroy();
  await closed;
  assert.equal(mock.snapshot().held, 0);
  assert.deepEqual(mock.snapshot().active, { claude: 0, gemini: 0 });
  assert.equal(mock.snapshot().arrivals[1].outcome, 'client_closed');
});
