import {Badge} from '@/components/ui'
import type {CacheStrategyCatalog,Platform} from '@/types/routes'
import {boundWithoutCacheWrite,platformListLabel,platformsWithoutCacheWrite} from './platform-strategies'
const CLAUDE_ONLY_PARAMETERS = [
  ['reportedUsage.cacheCreation','缓存创建字段整形'],
  ['reportedUsage.finalCacheCreation* / stableSegment.finalCacheCreation*','写入上限与扣减'],
  ['creationControl / prefixToolPlus.creationFrequency','写入频次与额度'],
  ['prefixToolPlus.shaping.cacheCreation','Plus 写入倍数与上下限'],
  ['hitShaping.minCacheCreationTokens / minCreationRatio','命中率整形的最小写入量与比例'],
  ['cacheTtl.account / cacheTtl.channel','下游写入时长与 TTL 拆分'],
  ['cachePoint / stableSegment.honorExplicitCacheControl / defaultTtlSecs / extendedTtlSecs','显式缓存标记与 TTL'],
] as const

function ClaudeOnlyList({suffix}:{suffix:string}) {
  return <dl className="grid gap-1 sm:grid-cols-2">{CLAUDE_ONLY_PARAMETERS.map(([field,label])=><div key={field} title={field}>{label} <span className="font-medium text-foreground">{suffix}</span></div>)}</dl>
}

/**
 * 缓存与 usage 参数的平台适用范围。传入路由绑定的平台时按绑定关系说明；
 * 不传（全局模板页）时给出两个平台的通用说明。
 */
export function PlatformPolicyNotes({platforms,catalog}:{platforms?:Platform[];catalog?:CacheStrategyCatalog}) {
  const shell='space-y-2 rounded-lg border p-3 text-xs text-muted-foreground'
  const badge=<Badge className="border bg-transparent text-foreground">平台适用范围</Badge>
  if (platforms && catalog) {
    if (platforms.length===0) {
      return <aside className={shell}>{badge}<p>这条路由没有打开任何平台入口，策略不会被用到。先在上面的“平台入口”里绑定平台。</p></aside>
    }
    if (boundWithoutCacheWrite(catalog,platforms)) {
      return <aside className={shell}>{badge}<p>这条路由只绑定 {platformListLabel(platforms)}：没有缓存写入。写入恒为 0 并计入 input；输入、输出、缓存读取整形、命中率、output 放大照常生效；成本下限只补 input、cacheRead。</p><ClaudeOnlyList suffix="不生效"/></aside>
    }
    const noWrite=platformsWithoutCacheWrite(catalog,platforms)
    if (noWrite.length===0) {
      return <aside className={shell}>{badge}<p>这条路由只绑定 {platformListLabel(platforms)}：缓存写入、写入频次、TTL 拆分与显式缓存标记等参数全部生效。</p></aside>
    }
    return <aside className={shell}>{badge}<p>这条路由同时绑定 {platformListLabel(platforms)}，两个平台共用下面这一个策略。输入、输出、缓存读取整形、命中率、output 放大及成本下限对两边都生效；{platformListLabel(noWrite)} 没有缓存写入，成本下限只补 input、cacheRead。想让两个平台用不同策略，请拆成两条各绑一个平台的路由。</p><ClaudeOnlyList suffix="仅 Claude"/></aside>
  }
  return <aside className={shell}>{badge}<p>输入、输出、缓存读取整形、命中率、output 放大及成本下限适用于 Claude / Gemini；Gemini 成本下限仅补 input、cacheRead。</p><ClaudeOnlyList suffix="仅 Claude"/><p>Gemini 不输出缓存写入和 TTL 字段，以上参数保留给同一路由的 Claude 入口。</p></aside>
}
