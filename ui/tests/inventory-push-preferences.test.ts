import assert from 'node:assert/strict'
import { test } from 'node:test'
import { DEFAULT_QUICK_PUSH_COUNT, INVENTORY_PUSH_PREFERENCES_KEY, loadPushPreferences, normalizePushPreferences, quickPushIds, quickPushQuery, savePushPreferences } from '../src/features/inventory/inventory-push-preferences.ts'
import type { CredentialParameterDefaults } from '../src/features/credentials/credential-dialogs.tsx'

const defaults: CredentialParameterDefaults = { disabled: 'false', priority: '', fast: '', maxConcurrentRequests: '', rpm: '', region: '', authRegion: '', apiRegion: '', machineId: '', endpoint: '', proxyMode: 'single', proxyResourceId: '', proxyResourceIds: [], proxyUrl: '', proxyUsername: '', proxyPassword: '', enableOverageAfterImport: false, tags: [] }
const memory = () => {
  const data = new Map<string, string>()
  return { getItem: (key: string) => data.get(key) ?? null, setItem: (key: string, value: string) => { data.set(key, value) } }
}

test('first use selects 200 and keeps origin parameters; saved scheduling and proxy options survive reload', () => {
  const storage = memory()
  const initial = loadPushPreferences(defaults, storage)
  assert.equal(initial.count, DEFAULT_QUICK_PUSH_COUNT)
  assert.equal(initial.restoreOrigin, true)
  const saved = { ...initial, count: 50, restoreOrigin: false, autoDiscover: true, defaults: { ...defaults, priority: '12', maxConcurrentRequests: '6', rpm: '20', proxyMode: 'round_robin' as const, proxyResourceIds: ['3', '7'], tags: ['补充号池'] } }
  assert.equal(savePushPreferences(saved, storage), true)
  assert.deepEqual(loadPushPreferences(defaults, storage), saved)
})

test('broken or incompatible preferences reset safely and browser storage failures do not throw', () => {
  const storage = memory()
  storage.setItem(INVENTORY_PUSH_PREFERENCES_KEY, '{broken')
  assert.equal(loadPushPreferences(defaults, storage).count, 200)
  const restored = normalizePushPreferences({ count: -1, defaults: { priority: 12, tags: [1], proxyMode: 'not-a-mode' } }, defaults)
  assert.equal(restored.count, 200)
  assert.deepEqual(restored.defaults, defaults)
  const denied = { getItem() { throw new Error('denied') }, setItem() { throw new Error('full') } }
  assert.equal(loadPushPreferences(defaults, denied).count, 200)
  assert.equal(savePushPreferences(restored, denied), false)
})

test('quick push forces stored state while preserving the active group, search, quota and ordering', () => {
  assert.deepEqual(quickPushQuery({ status: 'invalid', group: '批次A', q: '北京', quota: 'remaining' }, { sort: 'remaining', order: 'desc' }), { status: 'stored', group: '批次A', q: '北京', quota: 'remaining', sort: 'remaining', order: 'desc' })
  assert.deepEqual(quickPushIds({ ids: [9, 3, 9, 5, 1], total: 5, truncated: false }, 3), [9, 3, 5])
  assert.deepEqual(quickPushIds({ ids: [4], total: 1, truncated: false }, 200), [4])
})

