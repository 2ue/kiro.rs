import type {Platform,RouteConfig} from '../../types/routes.ts'
import {platformForRoutePrefix,routeBaseUrl} from './route-utils.ts'

/** 一条路由只属于一个平台：地址前缀、入口协议、模型列表、模型规则和可选的缓存策略都跟着它走。 */
export const ROUTE_PLATFORMS: ReadonlyArray<{value:Platform;label:string}> = [{value:'claude',label:'Claude'},{value:'gemini',label:'Gemini'}]

/**
 * 路由的平台。由路由键决定（`/claude` 下的是 Claude，`/gemini` 下的是 Gemini），后端输出的 platform 字段与它一致；
 * 还没有路由键的草稿（导入的策略文件）看 platform 字段，没写时是 Claude。
 */
export function routePlatform(route: Pick<RouteConfig,'platform'>&{prefix?:string}): Platform {
  return platformForRoutePrefix(route.prefix??'') ?? (route.platform==='gemini' ? 'gemini' : 'claude')
}
/** 给路由草稿写上平台字段（新建时用）。Claude 不写 platform 字段，与后端输出同形。 */
export function setRoutePlatform<T extends Pick<RouteConfig,'platform'>>(route:T,platform:Platform):T {
  const {platform:_previous,...rest}=route
  return (platform==='claude' ? rest : {...rest,platform}) as T
}
/** 生成接口地址。 */
export function routePlatformEndpoint(prefix:string,platform:Platform,origin?:string):string {
  return `${routeBaseUrl(prefix,origin)}${platform==='claude'?'/v1/messages':'/v1beta/models/{model}:generateContent'}`
}
/** 模型列表地址。Gemini 路由上 `/v1/models` 也按 Gemini 协议应答，这里给官方 SDK 默认用的 `/v1beta/models`。 */
export function routeModelsEndpoint(prefix:string,platform:Platform,origin?:string):string {
  return `${routeBaseUrl(prefix,origin)}${platform==='claude'?'/v1/models':'/v1beta/models'}`
}

function canonical(value:unknown):unknown {
  if (Array.isArray(value)) return value.map(canonical)
  if (value!==null && typeof value==='object') {
    return Object.fromEntries(Object.entries(value as Record<string,unknown>)
      .filter(([,item])=>item!==undefined)
      .sort(([a],[b])=>a<b?-1:a>b?1:0)
      .map(([key,item])=>[key,canonical(item)]))
  }
  return value
}
/** 两份路由配置是否相同：不看字段顺序，platform 省略与 'claude' 等价。编辑页用它判断有没有未保存的改动。 */
export function sameRouteConfig(a:RouteConfig,b:RouteConfig):boolean {
  const normalize=(route:RouteConfig)=>JSON.stringify(canonical(setRoutePlatform(route,routePlatform(route))))
  return normalize(a)===normalize(b)
}
