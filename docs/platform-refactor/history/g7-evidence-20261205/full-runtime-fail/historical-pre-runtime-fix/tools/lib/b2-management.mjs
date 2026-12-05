export function createB2JsonClient({ base, adminKey, operations, context, fetchImpl = fetch }) {
  return async function json(origin, path, method = 'GET', body) {
    const { phase, step } = context();
    const timeoutMs = ['setup', 'restore'].includes(phase) ? 30_000 : 5000;
    const started = performance.now();
    const operation = { phase, step, target: origin === base ? 'service' : 'mock', method, path,
      startedAtMs: Date.now(), timeoutMs, outcome: 'pending' };
    operations.push(operation);
    try {
      const response = await fetchImpl(new URL(path, origin), { method,
        headers: { 'content-type': 'application/json', ...(origin === base ? { 'x-api-key': adminKey } : {}) },
        ...(body === undefined ? {} : { body: JSON.stringify(body) }), signal: AbortSignal.timeout(timeoutMs) });
      operation.status = response.status;
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data = await response.json();
      operation.outcome = 'success';
      return data;
    } catch (error) {
      operation.outcome = 'error';
      operation.errorName = error.name || 'Error';
      const detail = `${operation.status ? `HTTP ${operation.status} ` : ''}${operation.errorName}`;
      throw new Error(`${phase}/${step}: ${method} ${path}: ${detail} (deadline ${timeoutMs}ms)`, { cause: error });
    } finally {
      operation.durationMs = performance.now() - started;
    }
  };
}

export function accountRestoreEvidence(original, current) {
  if (!Array.isArray(original) || !Array.isArray(current)) throw new Error('restore requires actual account lists');
  const ids = (accounts) => accounts.map((account) => account.id).sort((a, b) => a - b);
  const originalIds = ids(original), currentIds = ids(current);
  const originalSet = new Set(originalIds), currentSet = new Set(currentIds);
  const currentById = new Map(current.map((account) => [account.id, account]));
  const missingIds = originalIds.filter((id) => !currentSet.has(id));
  const unexpectedIds = currentIds.filter((id) => !originalSet.has(id));
  const duplicateIds = originalSet.size !== original.length || currentSet.size !== current.length;
  const enabledChangedIds = original.filter((prior) => currentById.get(prior.id)?.enabled !== prior.enabled)
    .map((account) => account.id);
  return { originalIds, currentIds, missingIds, unexpectedIds, duplicateIds, enabledChangedIds,
    restored: !missingIds.length && !unexpectedIds.length && !duplicateIds && !enabledChangedIds.length };
}
