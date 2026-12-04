import type { Platform } from '../../types/routes'

export type AnalysisPlatform = Platform | 'all'
export function analysisPlatform(value: string | null | undefined): AnalysisPlatform {
  return value === 'claude' || value === 'gemini' ? value : 'all'
}
export function platformQuery(platform: AnalysisPlatform): Platform | undefined {
  return platform === 'all' ? undefined : platform
}
export function platformSearch(current: URLSearchParams, platform: AnalysisPlatform): URLSearchParams {
  const next = new URLSearchParams(current)
  if (platform === 'all') next.delete('platform')
  else next.set('platform', platform)
  for (const key of ['page', 'eventsPage', 'logsPage']) next.delete(key)
  return next
}
export function scopedLink(path: string, platform: AnalysisPlatform, params: Record<string, string> = {}): string {
  const search = new URLSearchParams(params)
  if (platform !== 'all') search.set('platform', platform)
  return `${path}${search.toString() ? `?${search}` : ''}`
}
export function platformLabel(platform?: Platform | null): string {
  return platform === 'claude' ? 'Claude' : platform === 'gemini' ? 'Gemini' : '未记录平台'
}
export function analysisError(error: unknown): string | undefined {
  const response = (error as { response?: { status?: number; data?: unknown } } | null)?.response
  const data = response?.data
  return response?.status === 409 && data !== null && typeof data === 'object' &&
    'code' in data && data.code === 'platform_statistics_history_incomplete'
    ? '所选范围的平台历史汇总覆盖不足，服务端已拒绝返回不完整统计。请缩短时间范围或等待精确汇总重建。'
    : undefined
}

export function rawUsageDisplay(value: unknown): string {
  return value == null ? '未记录原始 usage 对象' : (JSON.stringify(value, null, 2) ?? '未记录原始 usage 对象')
}
export function bucketSetsMatch(left: { bucketStart: string }[], right: { bucketStart: string }[]): boolean {
  return left.length === right.length && left.every((point, index) => point.bucketStart === right[index]?.bucketStart)
}
