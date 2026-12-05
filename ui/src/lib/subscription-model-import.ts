import { canonicalModelId, parseModelIds } from './model-identity.ts'
import type { SubscriptionModelMetadata } from '../types/api.ts'

export interface SubscriptionModelImport {
  models: string[]
  metadata: Record<string, SubscriptionModelMetadata>
  errors: string[]
}

/** Plain IDs, tab-separated model/rate/window rows, or JSON model objects. */
export function parseSubscriptionModelImport(text: string): SubscriptionModelImport {
  const result: SubscriptionModelImport = { models: [], metadata: {}, errors: [] }
  const add = (raw: unknown, rate?: unknown, window?: unknown) => {
    if (typeof raw !== 'string' || !raw.trim() || /\s/.test(raw.trim())) {
      result.errors.push('型号必须为不含空格的 ID'); return
    }
    const model = canonicalModelId(raw)
    if (!result.models.includes(model)) result.models.push(model)
    const metadata: SubscriptionModelMetadata = {}
    if (rate !== undefined && rate !== null && String(rate).trim()) {
      const value = Number(String(rate).trim().replace(/x$/i, ''))
      if (!Number.isFinite(value) || value < 0) result.errors.push(`${model}: 倍率无效`)
      else metadata.rateMultiplier = String(value)
    }
    if (window !== undefined && window !== null && String(window).trim()) {
      const match = String(window).trim().match(/^(\d+(?:\.\d+)?)\s*([kKmM])?$/)
      const value = match ? Number(match[1]) * (match[2]?.toLowerCase() === 'm' ? 1_000_000 : match[2] ? 1000 : 1) : NaN
      if (!Number.isSafeInteger(value) || value <= 0 || value > 2_147_483_647) result.errors.push(`${model}: 窗口无效`)
      else metadata.maxInputTokens = value
    }
    if (Object.keys(metadata).length) result.metadata[model] = { ...result.metadata[model], ...metadata }
  }
  const value = text.trim()
  if (!value) return result
  if (value.startsWith('[') || value.startsWith('{')) {
    try {
      const parsed = JSON.parse(value)
      const rows = Array.isArray(parsed) ? parsed : parsed.models
      if (!Array.isArray(rows)) throw new Error('需要 JSON 数组或 models 数组')
      for (const row of rows) {
        if (typeof row === 'string') add(row)
        else if (row && typeof row === 'object') add(row.model, row.rateMultiplier, row.maxInputTokens)
        else result.errors.push('JSON 条目必须为型号或对象')
      }
    } catch (error) { result.errors.push(error instanceof Error ? error.message : 'JSON 无效') }
  } else {
    for (const line of value.split(/\r?\n/).map((line) => line.trim()).filter(Boolean)) {
      if (line.includes('\t')) {
        const [model, rate, window, ...extra] = line.split('\t')
        if (extra.length) result.errors.push('TSV 只支持型号、倍率、窗口三列')
        add(model, rate, window)
      } else parseModelIds(line).forEach((model) => add(model))
    }
  }
  return result
}
