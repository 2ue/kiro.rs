import type {Platform,RouteConfig,RouteRule} from '../../types/routes.ts'
import {resolveRoutePlatform} from '../cache-policies/route-policy-transfer.ts'
import {routeBaseUrl} from './route-utils.ts'

export const ROUTE_PLATFORMS: ReadonlyArray<{value:Platform;label:string}> = [{value:'claude',label:'Claude'},{value:'gemini',label:'Gemini'}]

export function enabledRoutePlatforms(route: Pick<RouteConfig,'enabled'|'modelRule'|'platforms'>): Platform[] {
  return route.enabled ? ROUTE_PLATFORMS.filter(item=>resolveRoutePlatform(route,item.value).enabled).map(item=>item.value) : []
}
export function routePlatformEndpoint(prefix:string,platform:Platform,origin?:string):string {
  return `${routeBaseUrl(prefix,origin)}${platform==='claude'?'/v1/messages':'/v1beta/models/{model}:generateContent'}`
}
export function updateRoutePlatform(route:RouteConfig,platform:Platform,change:{enabled?:boolean;modelRule?:RouteRule|null}):RouteConfig {
  return {...route,platforms:{...route.platforms,[platform]:{...route.platforms?.[platform],...change}}}
}
export function platformRuleForEditing(route:Pick<RouteConfig,'modelRule'|'platforms'>,platform:Platform):RouteRule|null {
  const rule=route.platforms?.[platform]?.modelRule
  return rule==null ? null : {mode:rule.mode,rules:[...rule.rules]}
}
