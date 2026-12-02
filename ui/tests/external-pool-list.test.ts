import assert from 'node:assert/strict'
import { test } from 'node:test'
import type { ExternalPool, ExternalPoolStatus } from '../src/types/api.ts'
import { DEFAULT_FILTERS, filterPools, poolState, runPoolBatch, sortPools, supportsModel, toggleSelection } from '../src/features/external-pools/external-pool-list.ts'

const pool = (id: number, values: Partial<ExternalPool> = {}): ExternalPool => ({ id, name: `账号${id}`, baseUrl: 'https://example.test', enabled: true, autoDisabled: false, maxConcurrentRequests: 10, priority: 100, supportedModels: [], authType: 'bearer', createdAt: '2026-01-01T00:00:00Z', updatedAt: '2026-01-01T00:00:00Z', ...values } as ExternalPool)
const status = (p: ExternalPool, values: Partial<ExternalPoolStatus> = {}): ExternalPoolStatus => ({ pool: p, inFlight: 0, cooldownRemainingSecs: 0, dispatchable: true, transientFailureStreak: 0, transientFailureTtlSecs: 0, ...values })

test('missing runtime data stays unknown, expired auto-disable does not hide a ready account', () => {
  const p = pool(1, { autoDisabled: true, autoDisabledUntil: '2026-01-01T00:00:00Z' })
  assert.equal(poolState(p, undefined, Date.parse('2026-02-01')), 'unknown')
  assert.equal(poolState(p, status(p), Date.parse('2026-02-01')), 'ready')
  assert.equal(poolState(pool(2, { autoDisabled: true })), 'auto_disabled')
  assert.equal(poolState(pool(3, { enabled: false }), status(p)), 'disabled')
})

test('search intersects words and exact IDs; models respect allow/deny lists and unrestricted accounts', () => {
  const a = pool(1, { name: '生产 A', notes: '北京', supportedModels: ['Claude-Sonnet'], modelFilterMode: 'allowlist' })
  const b = pool(12, { name: '生产 B', supportedModels: ['claude-sonnet'], modelFilterMode: 'denylist' })
  const c = pool(3)
  assert.deepEqual(filterPools([a, b, c], new Map(), { ...DEFAULT_FILTERS, keyword: '生产 #1 北京' }).map(p => p.id), [1])
  assert.equal(supportsModel(a, ' claude-sonnet '), true)
  assert.equal(supportsModel(b, 'claude-sonnet'), false)
  assert.deepEqual(filterPools([a, b, c], new Map(), { ...DEFAULT_FILTERS, model: 'claude-sonnet' }).map(p => p.id), [1, 3])
})

test('omitted model lists from the API remain searchable and unrestricted in either filter mode', () => {
  const omitted = pool(1, { name: '未限制模型' })
  delete omitted.supportedModels
  const empty = pool(2)
  const nullList = { ...pool(3), supportedModels: null } as unknown as ExternalPool
  const restricted = pool(4, { supportedModels: ['claude-sonnet'], modelFilterMode: 'allowlist' })
  const accounts = [omitted, empty, nullList, restricted]
  for (const modelFilterMode of ['allowlist', 'denylist'] as const) {
    omitted.modelFilterMode = modelFilterMode
    assert.equal(supportsModel(omitted, 'claude-opus'), true)
    assert.deepEqual(filterPools(accounts, new Map(), DEFAULT_FILTERS).map(p => p.id), [1, 2, 3, 4])
    assert.deepEqual(filterPools(accounts, new Map(), { ...DEFAULT_FILTERS, keyword: '未限制 #1' }).map(p => p.id), [1])
    assert.deepEqual(filterPools(accounts, new Map(), { ...DEFAULT_FILTERS, model: '__unrestricted__' }).map(p => p.id), [1, 2, 3])
    assert.deepEqual(filterPools(accounts, new Map(), { ...DEFAULT_FILTERS, model: 'claude-opus' }).map(p => p.id), [1, 2, 3])
  }
})

test('runtime filters use intersection and unknown status is separate from blocked', () => {
  const a = pool(1), b = pool(2), c = pool(3)
  const statuses = new Map([[1, status(a, { cooldownRemainingSecs: 4, transientFailureStreak: 2, dispatchable: false })], [2, status(b, { transientFailureStreak: 1 })]])
  assert.deepEqual(filterPools([a, b, c], statuses, { ...DEFAULT_FILTERS, runtime: ['cooldown', 'failing'] }).map(p => p.id), [1])
  assert.deepEqual(filterPools([a, b, c], statuses, { ...DEFAULT_FILTERS, dispatch: 'unknown' }).map(p => p.id), [3])
  assert.deepEqual(filterPools([a, b, c], statuses, { ...DEFAULT_FILTERS, dispatch: 'blocked' }).map(p => p.id), [1])
})

test('sorts dates and states with deterministic ties; missing metrics remain last in either direction', () => {
  const a = pool(1, { createdAt: '2026-01-01' }), b = pool(2, { createdAt: '2026-03-01' }), c = pool(3, { enabled: false })
  const statuses = new Map([[1, status(a, { inFlight: 5 })], [2, status(b, { inFlight: 2 })]])
  assert.deepEqual(sortPools([a, b, c], statuses, 'createdAt', 'desc').map(p => p.id), [2, 1, 3])
  assert.deepEqual(sortPools([a, b, c], statuses, 'inFlight', 'asc').map(p => p.id), [2, 1, 3])
  assert.deepEqual(sortPools([a, b, c], statuses, 'inFlight', 'desc').map(p => p.id), [1, 2, 3])
  assert.deepEqual(sortPools([c, b, a], statuses, 'status', 'asc').map(p => p.id), [1, 2, 3])
})

test('page selection preserves selections outside current page and handles partial selection', () => {
  assert.deepEqual(toggleSelection([1, 9], [1, 2]), [1, 9, 2])
  assert.deepEqual(toggleSelection([1, 2, 9], [1, 2]), [9])
})

test('batch limits concurrency, deduplicates IDs, continues after failure and reports every completion', async () => {
  let active = 0, peak = 0
  const progress: number[] = []
  const result = await runPoolBatch([1, 2, 3, 4, 5, 2], async id => {
    peak = Math.max(peak, ++active)
    await new Promise(resolve => setTimeout(resolve, 3))
    active--
    if (id === 2) throw new Error('拒绝更新')
  }, completed => progress.push(completed))
  assert.equal(peak, 3)
  assert.deepEqual(result.succeeded.sort(), [1, 3, 4, 5])
  assert.deepEqual(result.failed, [{ id: 2, message: '拒绝更新' }])
  assert.deepEqual(progress, [1, 2, 3, 4, 5])
})
