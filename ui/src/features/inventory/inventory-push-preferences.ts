import type { CredentialParameterDefaults } from '../credentials/credential-dialogs'
import type { InventoryFilter, InventoryIdsResponse, InventorySortQuery } from '@/types/api'

export const INVENTORY_PUSH_PREFERENCES_KEY = 'inventoryPushPreferences.v1'
export const DEFAULT_QUICK_PUSH_COUNT = 200
export const MAX_QUICK_PUSH_COUNT = 5000

export interface InventoryPushPreferences {
  count: number
  defaults: CredentialParameterDefaults
  autoDiscover: boolean
  restoreOrigin: boolean
}

interface PreferenceStorage { getItem: (key: string) => string | null; setItem: (key: string, value: string) => void }

export function normalizePushPreferences(value: unknown, defaults: CredentialParameterDefaults): InventoryPushPreferences {
  const saved = value && typeof value === 'object' ? value as Partial<InventoryPushPreferences> : {}
  const parameters = { ...defaults }
  const input: Record<string, unknown> = saved.defaults && typeof saved.defaults === 'object' ? saved.defaults as unknown as Record<string, unknown> : {}
  for (const key of Object.keys(defaults) as (keyof CredentialParameterDefaults)[]) {
    const candidate = input[key]
    if (Array.isArray(defaults[key])) {
      if (Array.isArray(candidate) && candidate.every(item => typeof item === 'string')) Object.assign(parameters, { [key]: [...candidate] })
    } else if (typeof candidate === typeof defaults[key]) Object.assign(parameters, { [key]: candidate })
  }
  if (!['single', 'round_robin', 'direct_url', 'none', 'clear'].includes(parameters.proxyMode)) parameters.proxyMode = defaults.proxyMode
  const count = saved.count
  return {
    count: typeof count === 'number' && Number.isInteger(count) && count >= 1 && count <= MAX_QUICK_PUSH_COUNT ? count : DEFAULT_QUICK_PUSH_COUNT,
    defaults: parameters,
    autoDiscover: saved.autoDiscover === true,
    restoreOrigin: saved.restoreOrigin !== false,
  }
}

export function loadPushPreferences(defaults: CredentialParameterDefaults, storage?: PreferenceStorage): InventoryPushPreferences {
  try { return normalizePushPreferences(JSON.parse((storage ?? globalThis.localStorage)?.getItem(INVENTORY_PUSH_PREFERENCES_KEY) ?? 'null'), defaults) }
  catch { return normalizePushPreferences(null, defaults) }
}

export function savePushPreferences(preferences: InventoryPushPreferences, storage?: PreferenceStorage): boolean {
  try { const target = storage ?? globalThis.localStorage; if (!target) return false; target.setItem(INVENTORY_PUSH_PREFERENCES_KEY, JSON.stringify(preferences)); return true }
  catch { return false }
}

export function quickPushQuery(filter: InventoryFilter, sort: InventorySortQuery): InventoryFilter & InventorySortQuery {
  return { ...filter, ...sort, status: 'stored' }
}

export function quickPushIds(response: InventoryIdsResponse, count: number): number[] {
  return [...new Set(response.ids)].slice(0, count)
}

export function pushPreferenceSummary(preferences: InventoryPushPreferences): string {
  const { defaults } = preferences
  return [
    defaults.disabled === 'true' ? '入池后停用' : '入池后启用',
    preferences.restoreOrigin ? '回库账号恢复原参数' : '统一使用默认参数',
    defaults.priority ? `优先级 ${defaults.priority}` : null,
    defaults.maxConcurrentRequests ? `并发 ${defaults.maxConcurrentRequests}` : null,
    defaults.rpm ? `RPM ${defaults.rpm}` : null,
    defaults.proxyMode === 'round_robin' ? `${defaults.proxyResourceIds.length} 个代理轮换` : defaults.proxyMode === 'single' && defaults.proxyResourceId ? `代理 #${defaults.proxyResourceId}` : defaults.proxyMode === 'direct_url' ? '指定代理地址' : '保留现有代理，缺失用默认出口',
    preferences.autoDiscover ? '自动发现模型' : null,
  ].filter(Boolean).join(' · ')
}
