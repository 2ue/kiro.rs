// 账号表单“映射规则”的逐行编辑：规则文本 ↔ 行。只有纯逻辑，`node --test` 可以直接加载。
import { joinModelMappingRules, parseModelMappingRules } from './account-utils.ts'

export interface MappingRow {
  source: string
  target: string
}

/** 文本里每行一条 `来源 -> 目标`（也认 =>、→、=），拆成行；写不全的行不要。 */
export function rowsFromText(text: string): MappingRow[] {
  return parseModelMappingRules(text).map((rule) => ({ source: rule.source, target: rule.target }))
}

/** 来源和目标都填了的行才算规则；没填完的行只留在界面上，不写进文本。 */
export function textFromRows(rows: readonly MappingRow[]): string {
  return joinModelMappingRules(rows.map((row) => ({ enabled: true, source: row.source, target: row.target, kind: 'alias' as const })))
}

function isComplete(row: MappingRow): boolean {
  return row.source.trim() !== '' && row.target.trim() !== ''
}

export function completeRowCount(rows: readonly MappingRow[]): number {
  return rows.filter(isComplete).length
}

/**
 * 追加规则：来源（不分大小写）已经有一条完整规则的跳过，没填全的不要。
 * 界面上空着的占位行去掉；来源相同但还没填完的行由新规则顶替。
 */
export function appendRows(rows: readonly MappingRow[], incoming: readonly MappingRow[]): { rows: MappingRow[]; added: number; skipped: number } {
  const complete = new Set(rows.filter(isComplete).map((row) => row.source.trim().toLowerCase()))
  const additions: MappingRow[] = []
  let skipped = 0
  for (const row of incoming) {
    const source = row.source.trim()
    const target = row.target.trim()
    if (!source || !target) continue
    const key = source.toLowerCase()
    if (complete.has(key)) {
      skipped += 1
      continue
    }
    complete.add(key)
    additions.push({ source, target })
  }
  const replaced = new Set(additions.map((row) => row.source.toLowerCase()))
  const kept = rows.filter((row) => {
    if (isComplete(row)) return true
    const source = row.source.trim().toLowerCase()
    if (!source && !row.target.trim()) return false
    return !replaced.has(source)
  })
  return { rows: [...kept, ...additions], added: additions.length, skipped }
}

/** 出现了不止一次的来源名（不分大小写），每个只报一次，按第一次出现的写法。 */
export function duplicateSources(rows: readonly MappingRow[]): string[] {
  const first = new Map<string, string>()
  const repeated = new Set<string>()
  for (const row of rows) {
    const source = row.source.trim()
    if (!source) continue
    const key = source.toLowerCase()
    if (first.has(key)) repeated.add(key)
    else first.set(key, source)
  }
  return [...repeated].map((key) => first.get(key)!)
}
