/** 入口页里引用的入口脚本，例如 assets/index-AbCd1234.js；找不到（开发模式的入口页）返回 null。 */
export function entryScriptOf(html: string): string | null {
  return html.match(/assets\/index-[\w-]+\.js/)?.[0] ?? null
}

/** 把构建时间显示成 `12-08 22:31`（本地时区）；不是合法时间时显示 —。 */
export function formatBuildTime(iso: string): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return '—'
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`
}
