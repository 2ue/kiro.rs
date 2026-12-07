import type {Platform,RouteConfig} from '../../types/routes.ts'
import {routeBaseUrl} from './route-utils.ts'

/** 一条路由只绑定一个平台：入口协议、模型列表、模型规则和可选的缓存策略都跟着它走。 */
export const ROUTE_PLATFORMS: ReadonlyArray<{value:Platform;label:string}> = [{value:'claude',label:'Claude'},{value:'gemini',label:'Gemini'}]

/** 路由绑定的平台；没写就是 Claude（后端对 Claude 路由不输出 platform 字段）。 */
export function routePlatform(route: Pick<RouteConfig,'platform'>): Platform {
  return route.platform==='gemini' ? 'gemini' : 'claude'
}
/** 把路由改绑到另一个平台。Claude 不写 platform 字段，与后端输出同形。 */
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
