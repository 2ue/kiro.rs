import type { Platform } from '../types/routes'

export function navigationPlatform(current: URLSearchParams | string): Platform | undefined {
  const value = new URLSearchParams(current).get('platform')
  return value === 'claude' || value === 'gemini' ? value : undefined
}

export function navigationSearch(current: URLSearchParams | string): string {
  const platform = navigationPlatform(current)
  return platform ? `?platform=${platform}` : ''
}

export function withNavigationPlatform(path: string, current: URLSearchParams | string): string {
  const hashIndex = path.indexOf('#')
  const target = hashIndex < 0 ? path : path.slice(0, hashIndex)
  const hash = hashIndex < 0 ? '' : path.slice(hashIndex)
  const queryIndex = target.indexOf('?')
  const pathname = queryIndex < 0 ? target : target.slice(0, queryIndex)
  const search = new URLSearchParams(queryIndex < 0 ? '' : target.slice(queryIndex + 1))
  const platform = search.has('platform') ? navigationPlatform(search) : navigationPlatform(current)
  search.delete('platform')
  if (platform) search.set('platform', platform)
  return `${pathname}${search.size ? `?${search}` : ''}${hash}`
}
