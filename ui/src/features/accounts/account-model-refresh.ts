// 批量“从上游刷新模型”的纯逻辑：哪些账号处理、上游结果和现有名单差在哪。`node --test` 可以直接加载。
import type { Account } from '@/types/api'

export type RefreshSkipReason = 'unrestricted' | 'denylist'

/**
 * 批量刷新只处理“白名单非空”的账号。没有限制模型的账号写入名单后会从“不限制”变成“只接名单里的”，
 * 黑名单里放的是要排除的模型、和上游的模型列表不是一回事，这两种都不动，要改就单个去改。
 */
export function modelRefreshSkipReason(account: Pick<Account, 'supportedModels' | 'modelFilterMode'>): RefreshSkipReason | null {
  if (account.modelFilterMode === 'denylist') return 'denylist'
  if ((account.supportedModels ?? []).length === 0) return 'unrestricted'
  return null
}

export const REFRESH_SKIP_LABELS: Record<RefreshSkipReason, string> = {
  unrestricted: '没有限制模型，不处理',
  denylist: '黑名单模式，不处理',
}

export interface ModelRefreshDiff {
  /** 写入后的名单：上游返回的顺序，去掉空的和重复的。 */
  next: string[]
  added: string[]
  removed: string[]
}

/** 上游返回的列表和账号现有名单的差别；名字按原样精确比对（和调度时的比对口径一致）。 */
export function modelRefreshDiff(current: readonly string[], found: readonly string[]): ModelRefreshDiff {
  const next = [...new Set(found.map((model) => model.trim()).filter(Boolean))]
  const currentSet = new Set(current)
  const nextSet = new Set(next)
  return {
    next,
    added: next.filter((model) => !currentSet.has(model)),
    removed: current.filter((model) => !nextSet.has(model)),
  }
}
