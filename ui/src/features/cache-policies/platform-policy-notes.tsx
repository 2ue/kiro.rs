import {Badge} from '@/components/ui'
const CLAUDE_ONLY_PARAMETERS = [
  ['reportedUsage.cacheCreation','缓存创建字段整形'],
  ['reportedUsage.finalCacheCreation* / stableSegment.finalCacheCreation*','写入上限与扣减'],
  ['creationControl / prefixToolPlus.creationFrequency','写入频次与额度'],
  ['prefixToolPlus.shaping.cacheCreation','Plus 写入倍数与上下限'],
  ['hitShaping.minCacheCreationTokens / minCreationRatio','命中率整形的最小写入量与比例'],
  ['cacheTtl.account / cacheTtl.channel','下游写入时长与 TTL 拆分'],
  ['cachePoint / stableSegment.honorExplicitCacheControl / defaultTtlSecs / extendedTtlSecs','显式缓存标记与 TTL'],
] as const
export function PlatformPolicyNotes() {
  return <aside className="space-y-2 rounded-lg border p-3 text-xs text-muted-foreground"><Badge className="border bg-transparent text-foreground">平台适用范围</Badge><p>输入、输出、缓存读取整形、命中率、output 放大及成本下限适用于 Claude / Gemini；Gemini 成本下限仅补 input、cacheRead。</p><dl className="grid gap-1 sm:grid-cols-2">{CLAUDE_ONLY_PARAMETERS.map(([field,label])=><div key={field} title={field}>{label} <span className="font-medium text-foreground">仅 Claude</span></div>)}</dl><p>Gemini 不输出缓存写入和 TTL 字段，以上参数保留给同一路由的 Claude 入口。</p></aside>
}
