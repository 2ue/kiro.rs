import { canonicalModelId } from '../../lib/model-identity.ts'
import type { ExternalPool, ExternalPoolStatus } from '@/types/api'

export type PoolState = 'ready' | 'disabled' | 'auto_disabled' | 'cooldown' | 'full' | 'blocked' | 'unknown'
export type PoolSort = 'priority' | 'createdAt' | 'updatedAt' | 'status' | 'name' | 'id' | 'inFlight' | 'errorRate' | 'ttft'
export type SortOrder = 'asc' | 'desc'
export type RuntimeFlag = 'auto_disabled' | 'cooldown' | 'full' | 'probation' | 'failing'
export type StatusMap = ReadonlyMap<number, ExternalPoolStatus>

export interface PoolFilters {
  keyword: string
  enabled: 'all' | 'enabled' | 'disabled'
  dispatch: 'all' | 'ready' | 'blocked' | 'unknown'
  runtime: RuntimeFlag[]
  model: string
  auth: 'all' | ExternalPool['authType']
}

export const DEFAULT_FILTERS: PoolFilters = { keyword: '', enabled: 'all', dispatch: 'all', runtime: [], model: '', auth: 'all' }
export const SORT_OPTIONS: { value: PoolSort; label: string }[] = [
  { value: 'priority', label: '优先级' }, { value: 'createdAt', label: '添加时间' },
  { value: 'updatedAt', label: '更新时间' }, { value: 'status', label: '账号状态' },
  { value: 'name', label: '名称' }, { value: 'id', label: 'ID' },
  { value: 'inFlight', label: '并发占用' }, { value: 'errorRate', label: '质量错误率' }, { value: 'ttft', label: '首字延迟' },
]
export const RUNTIME_OPTIONS: { value: RuntimeFlag; label: string }[] = [
  { value: 'auto_disabled', label: '自动禁用' }, { value: 'cooldown', label: '冷却中' },
  { value: 'full', label: '并发已满' }, { value: 'probation', label: '观察期' }, { value: 'failing', label: '近期失败' },
]
export const STATE_LABELS: Record<PoolState, string> = {
  ready: '可调度', disabled: '已停用', auto_disabled: '自动禁用', cooldown: '冷却中', full: '并发已满', blocked: '不可调度', unknown: '状态未知',
}

export function autoDisabledNow(pool: ExternalPool, now = Date.now()): boolean {
  if (!pool.autoDisabled) return false
  const until = pool.autoDisabledUntil ? Date.parse(pool.autoDisabledUntil) : NaN
  return !Number.isFinite(until) || until > now
}

export function runtimeFlags(pool: ExternalPool, status?: ExternalPoolStatus, now = Date.now()): Set<RuntimeFlag> {
  const flags = new Set<RuntimeFlag>()
  if (autoDisabledNow(pool, now)) flags.add('auto_disabled')
  if ((status?.cooldownRemainingSecs ?? 0) > 0) flags.add('cooldown')
  if (status && status.inFlight >= Math.max(1, pool.maxConcurrentRequests)) flags.add('full')
  if (status?.quality?.inProbation) flags.add('probation')
  if ((status?.transientFailureStreak ?? 0) > 0) flags.add('failing')
  return flags
}

export function poolState(pool: ExternalPool, status?: ExternalPoolStatus, now = Date.now()): PoolState {
  if (!pool.enabled) return 'disabled'
  const flags = runtimeFlags(pool, status, now)
  if (flags.has('auto_disabled')) return 'auto_disabled'
  if (flags.has('cooldown')) return 'cooldown'
  if (flags.has('full')) return 'full'
  if (!status) return 'unknown'
  return status.dispatchable ? 'ready' : 'blocked'
}

export function supportsModel(pool: ExternalPool, model: string): boolean {
  const models = pool.supportedModels ?? []
  if (!models.length) return true
  const matched = models.some(item => canonicalModelId(item) === canonicalModelId(model))
  return pool.modelFilterMode === 'denylist' ? !matched : matched
}

export function filterPools(pools: readonly ExternalPool[], statuses: StatusMap, filters: PoolFilters, now = Date.now()): ExternalPool[] {
  const terms = filters.keyword.trim().toLowerCase().split(/\s+/).filter(Boolean)
  return pools.filter(pool => {
    const status = statuses.get(pool.id)
    const state = poolState(pool, status, now)
    const models = pool.supportedModels ?? []
    const text = [pool.name, pool.id, pool.baseUrl, pool.notes, ...models, pool.autoDisabledReason, status?.skippedReason, status?.cooldownReason].join(' ').toLowerCase()
    if (!terms.every(term => /^#\d+$/.test(term) ? pool.id === Number(term.slice(1)) : text.includes(term))) return false
    if (filters.enabled !== 'all' && pool.enabled !== (filters.enabled === 'enabled')) return false
    if (filters.dispatch === 'ready' && state !== 'ready') return false
    if (filters.dispatch === 'blocked' && (state === 'ready' || state === 'unknown')) return false
    if (filters.dispatch === 'unknown' && state !== 'unknown') return false
    if (filters.runtime.length) {
      const flags = runtimeFlags(pool, status, now)
      if (!filters.runtime.every(flag => flags.has(flag))) return false
    }
    if (filters.model === '__unrestricted__' ? models.length > 0 : filters.model && !supportsModel(pool, filters.model)) return false
    return filters.auth === 'all' || pool.authType === filters.auth
  })
}

const stateOrder: Record<PoolState, number> = { ready: 0, full: 1, cooldown: 2, blocked: 3, auto_disabled: 4, disabled: 5, unknown: 6 }

export function sortPools(pools: readonly ExternalPool[], statuses: StatusMap, by: PoolSort, order: SortOrder, now = Date.now()): ExternalPool[] {
  const value = (pool: ExternalPool): string | number | undefined => {
    const status = statuses.get(pool.id)
    switch (by) {
      case 'createdAt': case 'updatedAt': { const parsed = Date.parse(pool[by]); return Number.isFinite(parsed) ? parsed : undefined }
      case 'status': return stateOrder[poolState(pool, status, now)]
      case 'inFlight': return status?.inFlight
      case 'errorRate': return status?.quality?.scoringActive ? status.quality.recentErrorRate : undefined
      case 'ttft': return status?.quality?.ttftEwmaMs
      default: return pool[by]
    }
  }
  return [...pools].sort((a, b) => {
    const left = value(a), right = value(b)
    if (left == null || right == null) return left == null && right == null ? a.id - b.id : left == null ? 1 : -1
    const difference = typeof left === 'string' && typeof right === 'string' ? left.localeCompare(right, 'zh-CN', { numeric: true }) : Number(left) - Number(right)
    return difference ? difference * (order === 'asc' ? 1 : -1) : a.id - b.id
  })
}

export function toggleSelection(selected: readonly number[], ids: readonly number[]): number[] {
  const next = new Set(selected)
  const remove = ids.length > 0 && ids.every(id => next.has(id))
  ids.forEach(id => remove ? next.delete(id) : next.add(id))
  return [...next]
}

export interface BatchResult { succeeded: number[]; failed: { id: number; message: string }[] }

export async function runPoolBatch(ids: readonly number[], action: (id: number) => Promise<unknown>, onProgress: (completed: number) => void): Promise<BatchResult> {
  const queue = [...new Set(ids)]
  const result: BatchResult = { succeeded: [], failed: [] }
  let cursor = 0, completed = 0
  await Promise.all(Array.from({ length: Math.min(3, queue.length) }, async () => {
    while (cursor < queue.length) {
      const id = queue[cursor++]
      try { await action(id); result.succeeded.push(id) }
      catch (error) { result.failed.push({ id, message: error instanceof Error ? error.message : String(error) }) }
      onProgress(++completed)
    }
  }))
  return result
}
