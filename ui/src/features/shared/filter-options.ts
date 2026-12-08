// 筛选下拉的选项怎么拼：清单 / 配置里有的 + 用量里出现过的 + 当前值。只有纯逻辑，`node --test` 可以直接加载。

export interface FilterOption {
  value: string
  label: string
}

/** 用量排行里无法归类的那一行，不是一个能筛的值。 */
const UNKNOWN = 'unknown'

/** 合并几组名字：去掉空的和 unknown，不分大小写去重（保留先出现的写法），按名字排序。 */
export function mergeNames(...groups: ReadonlyArray<readonly string[]>): string[] {
  const seen = new Map<string, string>()
  for (const name of groups.flat()) {
    const text = name.trim()
    if (!text || text.toLowerCase() === UNKNOWN) continue
    const key = text.toLowerCase()
    if (!seen.has(key)) seen.set(key, text)
  }
  return [...seen.values()].sort((left, right) => left.localeCompare(right))
}

/** 模型筛选的选项：模型清单 + 用量里出现过的模型。 */
export function modelFilterNames(catalog: readonly string[], seen: readonly string[] = []): string[] {
  return mergeNames(catalog, seen)
}

/** 入口路径筛选的选项：用量里出现过的入口路径。 */
export function endpointFilterNames(seen: readonly string[]): string[] {
  return mergeNames(seen)
}

/** 请求渠道 ID 在界面上的短写法：前 12 位。 */
export function shortKeyId(id: string): string {
  return id.slice(0, 12)
}

/**
 * 请求渠道筛选的选项：配置里的调用 Key 用“名称 · ID 前 12 位”，停用的标出来；
 * 用量里出现过、但配置里已经没有的 Key 只剩 ID，标成“已删除”。值都是完整的渠道 ID。
 */
export function requestKeyOptions(
  keys: ReadonlyArray<{ id: string; name: string; enabled: boolean }>,
  seenIds: readonly string[] = [],
): FilterOption[] {
  const options: FilterOption[] = keys.map((key) => ({
    value: key.id,
    label: `${key.name || '未命名'} · ${shortKeyId(key.id)}${key.enabled ? '' : '（停用）'}`,
  }))
  const known = new Set(keys.map((key) => key.id))
  for (const id of mergeNames(seenIds)) {
    if (!known.has(id)) options.push({ value: id, label: `${shortKeyId(id)}（已删除）` })
  }
  return options
}

/** 账号筛选的选项：“#ID 名称”，值是账号 ID 的字符串；按 ID 排序。 */
export function accountOptions(accounts: ReadonlyArray<{ id: number; name: string; enabled: boolean }>): FilterOption[] {
  return [...accounts]
    .sort((left, right) => left.id - right.id)
    .map((account) => ({ value: String(account.id), label: `#${account.id} ${account.name}${account.enabled ? '' : '（停用）'}` }))
}
