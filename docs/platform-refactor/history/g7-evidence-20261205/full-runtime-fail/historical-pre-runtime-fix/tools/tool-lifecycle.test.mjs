import test from 'node:test';
import assert from 'node:assert/strict';
import { createDrainWindow } from './lib/overload-drain.mjs';
import { createB2JsonClient, accountRestoreEvidence } from './lib/b2-management.mjs';

const emptySample = (at, patch = {}) => ({ startedAtMs: at, completedAtMs: at + 10,
  ready: 200, mockReady: 200, openArrivals: 0, clientInFlight: 0,
  queued: 0, globalInFlight: 0, pendingReleases: 0, upstreamInFlight: 0, ...patch });

test('overload drain requires five actual post-drain empty observations within its original deadline', () => {
  const drain = createDrainWindow(1000, 91_000);
  drain.observe(emptySample(900, { completedAtMs: 1100 }));
  for (const at of [2000, 4000, 6000, 8000]) drain.observe(emptySample(at));
  assert.equal(drain.result().completedWithinDeadline, false);
  drain.observe(emptySample(10_000));
  assert.equal(drain.result().completedWithinDeadline, true);
  assert.equal(drain.result().completedAtMs, 10_010);
});

test('overload drain never accepts missing evidence, live business or a completion after the deadline', () => {
  for (const patch of [{ ready: 'down' }, { mockReady: 'down' }, { openArrivals: 1 }, { clientInFlight: 1 },
    { queued: null }, { queued: 1 }, { globalInFlight: undefined }, { globalInFlight: 1 },
    { pendingReleases: 1 }, { upstreamInFlight: 1 }]) {
    const drain = createDrainWindow(1000, 91_000);
    for (const at of [2000, 3000, 4000, 5000]) drain.observe(emptySample(at));
    drain.observe(emptySample(6000, patch));
    assert.equal(drain.result().consecutiveEmpty, 0, JSON.stringify(patch));
  }
  const drain = createDrainWindow(1000, 91_000);
  for (const at of [87_000, 88_000, 89_000, 90_000]) drain.observe(emptySample(at));
  drain.observe(emptySample(90_999));
  assert.equal(drain.result().completedWithinDeadline, false);
  for (let at = 92_000; at <= 98_000; at += 1000) drain.observe(emptySample(at));
  assert.equal(drain.result().completedWithinDeadline, false);
});

test('B2 management logs phase and path with 30s setup/restore, while observation requests keep 5s', async () => {
  const base = new URL('http://127.0.0.1:19381'), operations = [], calls = [];
  let phase = 'setup';
  const json = createB2JsonClient({ base, adminKey: 'secret-do-not-log', operations,
    context: () => ({ phase, step: 'original_state' }), fetchImpl: async (url, options) => {
      calls.push({ url: String(url), options });
      return { status: 200, ok: true, json: async () => ({ restored: true }) };
    } });
  for (phase of ['setup', 'measurement', 'drain', 'restore']) {
    assert.deepEqual(await json(base, '/api/admin/config/runtime', 'PUT', { apiKey: 'private-body' }), { restored: true });
  }
  assert.deepEqual(operations.map((operation) => operation.timeoutMs), [30_000, 5000, 5000, 30_000]);
  assert.equal(calls.length, 4);
  assert.equal(calls[0].options.headers['x-api-key'], 'secret-do-not-log');
  for (const operation of operations) {
    assert.equal(operation.path, '/api/admin/config/runtime');
    assert.equal(operation.method, 'PUT');
    assert.equal(operation.outcome, 'success');
    assert.equal(operation.status, 200);
    assert.ok(Number.isFinite(operation.durationMs));
  }
  assert.doesNotMatch(JSON.stringify(operations), /secret-do-not-log|private-body|apiKey/);
});

test('B2 failed POST is attempted once and errors identify the setup step, method and path', async () => {
  const base = new URL('http://127.0.0.1:19381');
  for (const failure of ['timeout', 'http', 'invalid_json']) {
    const operations = [];
    let attempts = 0;
    const json = createB2JsonClient({ base, adminKey: 'private', operations,
      context: () => ({ phase: 'setup', step: 'create_gemini_account' }), fetchImpl: async () => {
        attempts += 1;
        if (failure === 'timeout') throw new DOMException('private upstream text', 'TimeoutError');
        return { status: failure === 'http' ? 503 : 200, ok: failure !== 'http',
          json: async () => { throw new SyntaxError('private response body'); } };
      } });
    await assert.rejects(json(base, '/api/admin/accounts', 'POST', { apiKey: 'private' }), (error) => {
      assert.match(error.message, /setup\/create_gemini_account: POST \/api\/admin\/accounts:/);
      assert.match(error.message, /deadline 30000ms/);
      assert.doesNotMatch(error.message, /private/);
      return true;
    });
    assert.equal(attempts, 1);
    assert.equal(operations.length, 1);
    assert.equal(operations[0].outcome, 'error');
    assert.ok(Number.isFinite(operations[0].durationMs));
  }
});

test('B2 restore compares the actual active ID population both ways and keeps enabled state', () => {
  const original = [{ id: 1, enabled: true }, { id: 2, enabled: false }];
  assert.equal(accountRestoreEvidence(original, [...original].reverse()).restored, true);
  assert.deepEqual(accountRestoreEvidence(original, [original[0]]).missingIds, [2]);
  assert.deepEqual(accountRestoreEvidence(original, [...original, { id: 3, enabled: true }]).unexpectedIds, [3]);
  assert.deepEqual(accountRestoreEvidence(original, [{ id: 1, enabled: false }, original[1]]).enabledChangedIds, [1]);
  assert.equal(accountRestoreEvidence(original, [original[0], original[0], original[1]]).restored, false);
  assert.throws(() => accountRestoreEvidence(original, undefined), /actual account lists/);
});
