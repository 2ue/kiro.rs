/** 入口页里引用的入口脚本，例如 assets/index-AbCd1234.js；找不到（开发模式的入口页）返回 null。 */
export function entryScriptOf(html: string): string | null {
  return html.match(/assets\/index-[\w-]+\.js/)?.[0] ?? null
}
