import {Badge,Button,Select,SelectContent,SelectItem,SelectTrigger,SelectValue,Switch,Textarea} from '@/components/ui'
import {Field} from '@/components/patterns'
import type {CacheStrategyCatalog,RouteConfig,RouteRule} from '@/types/routes'
import {routeBindingSummary,routeBoundPlatforms,strategyBindingError} from '../cache-policies/platform-strategies'
import {RULE_MODE_OPTIONS} from '@/lib/enum-labels'
import {resolveRoutePlatform} from '../cache-policies/route-policy-transfer'
import {ROUTE_PLATFORMS,platformRuleForEditing,routePlatformEndpoint,updateRoutePlatform} from './route-platforms'
import {Copy} from 'lucide-react'
import {toast} from 'sonner'

export function RoutePlatformEditor({value,onChange,catalog}:{value:RouteConfig;onChange:(next:RouteConfig)=>void;catalog?:CacheStrategyCatalog}) {
  const bound=routeBoundPlatforms(value)
  const strategy=value.cachePolicy.cacheType??'current_high_cache'
  const bindingError=catalog?strategyBindingError(catalog,bound,strategy):null
  return <section className="space-y-4 rounded-xl border bg-card p-5"><h2 className="font-semibold">平台入口</h2>{catalog&&<p className="text-xs text-muted-foreground" data-testid="route-binding-summary">这条路由绑定的平台决定它能挂哪些缓存策略。当前绑定：<span className={bindingError?'font-medium text-destructive':'font-medium text-foreground'}>{routeBindingSummary(catalog,bound,strategy)}</span>{bindingError&&<span className="text-destructive">。{bindingError}</span>}</p>}<p className="text-xs text-muted-foreground">平台模型规则不设置时继承通用规则；“全部允许”是显式覆盖。总入口停用时所有平台返回 404。</p>{ROUTE_PLATFORMS.map(platform=>{
    const effective=resolveRoutePlatform(value,platform.value)
    const own=platformRuleForEditing(value,platform.value)
    const endpoint=routePlatformEndpoint(value.prefix,platform.value)
    const setRule=(rule:RouteRule|null)=>onChange(updateRoutePlatform(value,platform.value,{modelRule:rule}))
    return <div key={platform.value} className="space-y-3 rounded-lg border p-4"><div className="flex items-center justify-between"><Badge className="border bg-transparent text-foreground">{platform.label}</Badge><Switch checked={effective.enabled} onCheckedChange={enabled=>onChange(updateRoutePlatform(value,platform.value,{enabled}))} aria-label={`启用 ${platform.label} 入口`}/></div><div className="flex min-w-0 items-center gap-2 rounded-md bg-muted/30 p-2"><code className="min-w-0 flex-1 break-all text-xs">{endpoint}</code><Button variant="ghost" size="icon-xs" aria-label={`复制 ${platform.label} 接口地址`} onClick={()=>void navigator.clipboard.writeText(endpoint).then(()=>toast.success('接口地址已复制'),()=>toast.error('复制失败'))}><Copy/></Button></div><Field label="平台模型规则"><Select value={own?.mode??'inherit'} onValueChange={mode=>setRule(mode==='inherit'?null:{mode:mode as RouteRule['mode'],rules:mode==='allow_all'?[]:own?.rules??[]})}><SelectTrigger><SelectValue/></SelectTrigger><SelectContent><SelectItem value="inherit">继承通用模型规则</SelectItem>{RULE_MODE_OPTIONS.map(option=><SelectItem key={option.value} value={option.value}>{option.label.replace('入口','模型')}</SelectItem>)}</SelectContent></Select></Field>{own&&own.mode!=='allow_all'&&<Textarea rows={4} className="font-mono text-xs" value={own.rules.join('\n')} onChange={event=>setRule({...own,rules:event.target.value.split('\n')})} placeholder={platform.value==='gemini'?'gemini-2.5-pro\ngemini-*':'claude-sonnet-*'}/>}</div>
  })}</section>
}
