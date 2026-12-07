import {Button,Select,SelectContent,SelectItem,SelectTrigger,SelectValue} from '@/components/ui'
import {Callout,Field} from '@/components/patterns'
import type {CacheStrategyCatalog,Platform,RouteConfig} from '@/types/routes'
import {PLATFORM_LABELS,routeBindingSummary,strategyBindingError} from '../cache-policies/platform-strategies'
import {ROUTE_PLATFORMS,routeModelsEndpoint,routePlatform,routePlatformEndpoint,setRoutePlatform} from './route-platforms'
import {Copy} from 'lucide-react'
import {toast} from 'sonner'

/**
 * 路由绑定的平台：一条路由只有一个。入口协议、模型列表、模型规则和可选的缓存策略都按它来。
 * `savedPlatform` 是已保存的平台，用来在改绑时提醒保存后的影响。
 */
export function RoutePlatformEditor({value,savedPlatform,onChange,catalog}:{value:RouteConfig;savedPlatform?:Platform;onChange:(next:RouteConfig)=>void;catalog?:CacheStrategyCatalog}) {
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
        <p className="text-xs text-muted-foreground">一条路由只绑定一个平台：入口协议、返回的模型列表、模型规则和可选的缓存策略都按这个平台来；两个平台有同名模型时，这条路由也只调度这个平台的账号。</p>
        {catalog&&<p className="text-xs text-muted-foreground" data-testid="route-binding-summary">当前绑定：<span className={bindingError?'font-medium text-destructive':'font-medium text-foreground'}>{routeBindingSummary(catalog,platform,strategy)}</span>{bindingError&&<span className="text-destructive">。{bindingError}</span>}</p>}
      </div>
      <Field label="绑定平台" htmlFor="route-platform" className="w-full sm:w-52">
        <Select value={platform} onValueChange={next=>onChange(setRoutePlatform(value,next as Platform))}>
          <SelectTrigger id="route-platform"><SelectValue/></SelectTrigger>
          <SelectContent>{ROUTE_PLATFORMS.map(item=><SelectItem key={item.value} value={item.value}>{item.label}</SelectItem>)}</SelectContent>
        </Select>
      </Field>
    </div>
    {savedPlatform!==undefined&&savedPlatform!==platform&&<div data-testid="route-platform-change"><Callout tone="warning">平台从 {PLATFORM_LABELS[savedPlatform]} 改成了 {PLATFORM_LABELS[platform]}，保存后生效：这条路由只接 {PLATFORM_LABELS[platform]} 协议的请求，原来按 {PLATFORM_LABELS[savedPlatform]} 协议接入的客户端会收到 404；模型规则和账号规则请按 {PLATFORM_LABELS[platform]} 的模型名、账号重新核对。</Callout></div>}
    <div className="grid gap-2">{endpoints.map(([label,endpoint])=>
      <div key={label} className="flex min-w-0 items-center gap-2 rounded-md bg-muted/30 p-2">
        <span className="w-16 shrink-0 text-xs text-muted-foreground">{label}</span>
        <code className="min-w-0 flex-1 break-all text-xs">{endpoint}</code>
        <Button variant="ghost" size="icon-xs" aria-label={`复制${label}接口地址`} onClick={()=>void navigator.clipboard.writeText(endpoint).then(()=>toast.success('接口地址已复制'),()=>toast.error('复制失败'))}><Copy/></Button>
      </div>)}
    </div>
  </section>
}
