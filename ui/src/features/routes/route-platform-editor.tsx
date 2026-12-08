import {Button} from '@/components/ui'
import {PlatformBadge} from '@/features/shared/platform-filter'
import type {CacheStrategyCatalog,RouteConfig} from '@/types/routes'
import {PLATFORM_LABELS,routeBindingSummary,strategyBindingError} from '../cache-policies/platform-strategies'
import {routeModelsEndpoint,routePlatform,routePlatformEndpoint} from './route-platforms'
import {PLATFORM_ADDRESS_PREFIX} from './route-utils'
import {Copy} from 'lucide-react'
import {toast} from 'sonner'

/**
 * 路由的平台：由地址前缀决定（/claude、/gemini），创建后不能改，这里只展示。
 * 入口协议、模型列表、模型规则和可选的缓存策略都按它来。
 */
export function RoutePlatformEditor({value,catalog}:{value:RouteConfig;catalog?:CacheStrategyCatalog}) {
  const platform=routePlatform(value)
  const strategy=value.cachePolicy.cacheType??'current_high_cache'
  const bindingError=catalog?strategyBindingError(catalog,platform,strategy):null
  const endpoints:Array<[string,string]>=[
    ['生成',routePlatformEndpoint(value.prefix,platform)],
    ['模型列表',routeModelsEndpoint(value.prefix,platform)],
  ]
  return <section className="space-y-4 rounded-xl border bg-card p-5">
    <div className="flex flex-wrap items-start justify-between gap-x-6 gap-y-3">
      <div className="min-w-0 flex-1 space-y-1.5">
        <h2 className="font-semibold">平台</h2>
        <p className="text-xs text-muted-foreground">平台由地址前缀决定，创建后不能改：{PLATFORM_ADDRESS_PREFIX[platform]} 下的路由只接 {PLATFORM_LABELS[platform]} 协议的请求，返回的模型列表、模型规则和可选的缓存策略都按这个平台来；两个平台有同名模型时，这条路由也只调度这个平台的账号。要换平台请新建路由。</p>
        {catalog&&<p className="text-xs text-muted-foreground" data-testid="route-binding-summary">当前策略：<span className={bindingError?'font-medium text-destructive':'font-medium text-foreground'}>{routeBindingSummary(catalog,platform,strategy)}</span>{bindingError&&<span className="text-destructive">。{bindingError}</span>}</p>}
      </div>
      <div className="flex shrink-0 items-center gap-2" data-testid="route-platform">
        <span className="text-xs text-muted-foreground">所属平台</span>
        <PlatformBadge platform={platform} />
      </div>
    </div>
    <div className="grid gap-2">{endpoints.map(([label,endpoint])=>
      <div key={label} className="flex min-w-0 items-center gap-2 rounded-md bg-muted/30 p-2">
        <span className="w-16 shrink-0 text-xs text-muted-foreground">{label}</span>
        <code className="min-w-0 flex-1 break-all text-xs">{endpoint}</code>
        <Button variant="ghost" size="icon-xs" aria-label={`复制${label}接口地址`} onClick={()=>void navigator.clipboard.writeText(endpoint).then(()=>toast.success('接口地址已复制'),()=>toast.error('复制失败'))}><Copy/></Button>
      </div>)}
    </div>
  </section>
}
