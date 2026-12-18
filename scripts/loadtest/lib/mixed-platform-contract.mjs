export const B2_POLICY = Object.freeze({
  source: 'B2 isolation policy v1: existing scheduler normal ok_rate_min=0.99; latency comparison adds 150ms local mock budget plus 2x baseline host jitter allowance',
  globalMax: 1, queueMax: 2, requestsPerPhase: 20, warmupRequests: 3,
  okRateMin: 0.99, maxOkRateDrop: 0.01, p95Ratio: 2, p95SlackMs: 150,
  pollMs: 100, saturationSamples: 3, observationTimeoutMs: 10_000,
  requestTimeoutMs: 15_000, drainTimeoutMs: 10_000,
});

export const PLATFORMS = ['claude', 'gemini'];
export function percentile(values, p) {
  const sorted = values.filter(Number.isFinite).sort((a, b) => a - b);
  return sorted.length ? sorted[Math.max(0, Math.ceil(sorted.length * p / 100) - 1)] : null;
}
export function phaseMetrics(requests) {
  const ok = requests.filter((r) => r.status === 200 && r.validBody);
  const summary = (field) => Object.fromEntries([50, 95, 99].map((p) => [`p${p}`, percentile(ok.map((r) => r[field]), p)]));
  return { total: requests.length, okRate: requests.length ? ok.length / requests.length : 0,
    byStatus: requests.reduce((out, r) => { out[r.status] = (out[r.status] || 0) + 1; return out; }, {}),
    arrivalMs: summary('arrivalMs'), ttfbMs: summary('ttfbMs'), totalMs: summary('totalMs') };
}
export function partitionSnapshot(body, platform, accountId, { scoped = false } = {}) {
  const summary = body.byPlatform?.[platform];
  if (!summary || !Array.isArray(body.accounts)) throw new Error(`missing byPlatform.${platform} status contract`);
  const rows = body.accounts.filter((r) => r.account.platform === platform && r.account.enabled
    && (!scoped || r.account.id === accountId));
  if (rows.length !== 1 || rows[0].account.id !== accountId) throw new Error(`${platform}: unexpected enabled account population`);
  for (const field of ['globalInFlight', 'queuedRequests', 'inFlightTotal']) {
    if (!Number.isFinite(summary[field])) throw new Error(`${platform}: missing numeric ${field}`);
  }
  return { globalInFlight: summary.globalInFlight, queuedRequests: summary.queuedRequests,
    inFlightTotal: summary.inFlightTotal, accountInFlight: rows[0].inFlight };
}
export function saturated(snapshot) {
  return snapshot.globalInFlight === B2_POLICY.globalMax && snapshot.queuedRequests === B2_POLICY.queueMax
    && snapshot.inFlightTotal === B2_POLICY.globalMax && snapshot.accountInFlight === B2_POLICY.globalMax;
}
export function drained(snapshot) {
  return snapshot.globalInFlight === 0 && snapshot.queuedRequests === 0
    && snapshot.inFlightTotal === 0 && snapshot.accountInFlight === 0;
}
export function comparePhases(baseline, measured) {
  const problems = [];
  for (const [label, phase] of [['baseline', baseline], ['measured', measured]]) {
    if (phase.total !== B2_POLICY.requestsPerPhase) problems.push(`${label}: incomplete requests`);
    if (phase.okRate < B2_POLICY.okRateMin) problems.push(`${label}: ok rate < ${B2_POLICY.okRateMin}`);
    for (const field of ['arrivalMs', 'ttfbMs', 'totalMs']) if (!Number.isFinite(phase[field].p95)) problems.push(`${label}: missing ${field}`);
  }
  if (measured.okRate < baseline.okRate - B2_POLICY.maxOkRateDrop) problems.push('success rate dropped beyond baseline allowance');
  for (const field of ['arrivalMs', 'ttfbMs', 'totalMs']) {
    const limit = baseline[field].p95 * B2_POLICY.p95Ratio + B2_POLICY.p95SlackMs;
    if (measured[field].p95 > limit) problems.push(`${field} p95 ${measured[field].p95} > baseline budget ${limit}`);
  }
  return problems;
}
export function correlateArrivals(requests, arrivals) {
  const byMarker = new Map();
  for (const row of arrivals) {
    if (byMarker.has(row.marker)) throw new Error(`duplicate upstream arrival ${row.marker}`);
    byMarker.set(row.marker, row);
  }
  for (const request of requests) {
    const arrival = byMarker.get(request.marker);
    if (!arrival || arrival.platform !== request.platform) throw new Error(`missing/wrong platform arrival ${request.marker}`);
    const elapsed = arrival.arrivedAtMs - request.startedAtMs;
    if (!Number.isFinite(elapsed) || elapsed < 0) throw new Error(`invalid same-host arrival timestamp ${request.marker}`);
    request.arrivalMs = elapsed;
  }
}
