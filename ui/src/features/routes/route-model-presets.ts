// 路由“模型规则”的快捷标签：按系列的通配写法，以及点一下加入 / 移除一条规则。只有纯逻辑，`node --test` 可以直接加载。

export interface SeriesWildcard {
  /** 写进规则的通配写法，例如 `claude-opus-*`。 */
  pattern: string
  /** 已知的名字里有几个以这个前缀开头。 */
  count: number
}

/**
 * 把已知的模型名按前两段分组（claude-opus、gemini-4 …），一个系列至少有 2 个名字才给出 `前两段-*`。
 * 前缀带上末尾的横杠：`gemini-3-*` 不会把 gemini-3.8-flash 算进去。
 */
export function seriesWildcards(names: readonly string[]): SeriesWildcard[] {
  const counts = new Map<string, number>()
  for (const name of new Set(names.map((item) => item.trim().toLowerCase()).filter(Boolean))) {
    const parts = name.split('-')
    if (parts.length < 3 || !parts[0] || !parts[1]) continue
    const prefix = `${parts[0]}-${parts[1]}-`
    counts.set(prefix, (counts.get(prefix) ?? 0) + 1)
  }
  return [...counts.entries()]
    .filter(([, count]) => count >= 2)
    .map(([prefix, count]) => ({ pattern: `${prefix}*`, count }))
    .sort((left, right) => left.pattern.localeCompare(right.pattern))
}

/** 和后端同一个口径：名字一模一样，或规则以 `*` 结尾时按前缀，单独一个 `*` 匹配任何名字；不分大小写。 */
export function ruleMatches(rule: string, model: string): boolean {
  const pattern = rule.trim().toLowerCase()
  const name = model.trim().toLowerCase()
  if (!pattern || !name) return false
  if (pattern === '*') return true
  if (pattern.endsWith('*')) return name.startsWith(pattern.slice(0, -1))
  return pattern === name
}

/** 规则里有没有这一条（不分大小写，不看首尾空格）。 */
export function hasRule(rules: readonly string[], value: string): boolean {
  const key = value.trim().toLowerCase()
  return key !== '' && rules.some((rule) => rule.trim().toLowerCase() === key)
}

/** 规则里已经把这个名字算进去的那条通配写法；没有返回 null。 */
export function coveringWildcard(rules: readonly string[], model: string): string | null {
  return rules.map((rule) => rule.trim()).find((rule) => rule.endsWith('*') && ruleMatches(rule, model)) ?? null
}

/** 点一下标签：规则里已经有就去掉，没有就加在最后；空行和重复的顺手去掉。 */
export function toggleRule(rules: readonly string[], value: string): string[] {
  const target = value.trim()
  const kept = [...new Set(rules.map((rule) => rule.trim()).filter(Boolean))]
  if (!target) return kept
  if (hasRule(kept, target)) return kept.filter((rule) => rule.toLowerCase() !== target.toLowerCase())
  return [...kept, target]
}
