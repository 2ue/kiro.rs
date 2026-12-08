// 下拉搜索的纯逻辑：匹配、什么时候显示搜索框、键盘移动高亮项。`node --test` 可以直接加载。
import type { ReactNode } from 'react'

/** 选项达到这个数才默认显示搜索框；更少时一眼能看全，直接敲字符也会唤出搜索框。 */
export const SEARCH_THRESHOLD = 8

export type Searchable = boolean | 'auto'

export function showsSearch(searchable: Searchable, optionCount: number): boolean {
  if (searchable === 'auto') return optionCount >= SEARCH_THRESHOLD
  return searchable
}

/** 关键字按空白拆开，每一段都要出现在文字里，不分大小写；空关键字匹配全部。 */
export function matchesQuery(text: string, query: string): boolean {
  const haystack = text.toLowerCase()
  return query
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
    .every((token) => haystack.includes(token))
}

/** 取出一段界面内容里的文字，用来搜索：字符串、数字、数组，以及带 children 的元素。 */
export function nodeText(node: ReactNode): string {
  if (node === null || node === undefined || typeof node === 'boolean') return ''
  if (typeof node === 'string' || typeof node === 'number' || typeof node === 'bigint') return String(node)
  if (Array.isArray(node)) return node.map(nodeText).join('')
  if (typeof node === 'object' && 'props' in node) return nodeText((node.props as { children?: ReactNode }).children)
  return ''
}

/** 上下键移动高亮项：到头后绕回另一端；当前没有高亮时，向下取第一项、向上取最后一项。 */
export function moveActive(values: readonly string[], current: string | null, step: 1 | -1 | 'first' | 'last'): string | null {
  if (values.length === 0) return null
  if (step === 'first') return values[0]
  if (step === 'last') return values[values.length - 1]
  const index = current === null ? -1 : values.indexOf(current)
  if (index < 0) return step === 1 ? values[0] : values[values.length - 1]
  return values[(index + step + values.length) % values.length]
}

/** 允许自填时，输入的内容能不能当作一个新值：非空，且和已有选项的值都不同（不分大小写）。 */
export function customCandidate(query: string, values: readonly string[]): string | null {
  const text = query.trim()
  if (!text) return null
  return values.some((value) => value.toLowerCase() === text.toLowerCase()) ? null : text
}
