import type { PromptCacheStrategyType } from '../../types/runtime.ts'
import type { CacheStrategyCatalog, Platform, PlatformCacheStrategies, RouteConfig } from '../../types/routes.ts'

/**
 * 路由 → 平台 → 缓存策略：策略声明它绑定的平台，路由先定平台，再从该平台绑定的策略里选。
 * 绑定关系以后端 `/cache-strategies/catalog` 为准，这里只做筛选与文案。
 */

export const PLATFORM_LABELS: Record<Platform, string> = { claude: 'Claude', gemini: 'Gemini' }

export const CACHE_STRATEGY_LABELS: Record<PromptCacheStrategyType, string> = {
  no_cache: '无缓存',
  current_high_cache: '本地模拟缓存',
  prefix_tool: '前缀追踪',
  stable_segment_cache: '稳定片段缓存',
  prefix_tool_plus: '前缀追踪 Plus',
  bounded_high_cache: '上下限优先缓存',
}

/** 策略挂在没有缓存写的平台（Gemini）上时的说明：写入恒为 0，非读取部分全部计入 input。 */
export const NO_CACHE_WRITE_STRATEGY_DESCRIPTIONS: Record<PromptCacheStrategyType, string> = {
  no_cache: '直接使用原始用量，不进入缓存计算。',
  current_high_cache: '本地模拟缓存命中；没有缓存写入，非读取部分全部计入 input。',
  prefix_tool: '按会话和路径追踪稳定前缀，命中的前缀计为读取；没有缓存写入。',
  stable_segment_cache: '从 tools、system 和历史消息提取稳定片段计为读取；没有缓存写入。',
  prefix_tool_plus: '分别控制输入、输出、读取三类 usage，以及非流式和小请求；没有缓存写入。',
  bounded_high_cache: '参数同本地模拟缓存；各字段上下限是最终约束，计费只在 input 与读取范围内补。',
}

const ALL_STRATEGIES: PromptCacheStrategyType[] = [
  'no_cache',
  'current_high_cache',
  'prefix_tool',
  'stable_segment_cache',
  'prefix_tool_plus',
  'bounded_high_cache',
]

/** 后端目录还没读到时的兜底，与内置绑定表一致；读到后以后端为准。 */
export const FALLBACK_CACHE_STRATEGY_CATALOG: CacheStrategyCatalog = {
  platforms: [
    {
      platform: 'claude',
      defaultStrategy: 'current_high_cache',
      strategies: [...ALL_STRATEGIES],
      capabilities: { cacheWrite: true, cacheWriteTtlSplit: true, explicitCacheMarker: true },
      ignoredParameters: [],
    },
    {
      platform: 'gemini',
      defaultStrategy: 'current_high_cache',
      strategies: [...ALL_STRATEGIES],
      capabilities: { cacheWrite: false, cacheWriteTtlSplit: false, explicitCacheMarker: false },
      ignoredParameters: [],
    },
  ],
  strategies: ALL_STRATEGIES.map((type) => ({ type, platforms: ['claude', 'gemini'] })),
}

export function platformStrategies(catalog: CacheStrategyCatalog, platform: Platform): PlatformCacheStrategies | undefined {
  return catalog.platforms.find((entry) => entry.platform === platform)
}

/** 路由绑定的平台：入口开关打开的平台，不看路由总开关（与后端校验同一口径）。 */
export function routeBoundPlatforms(route: Pick<RouteConfig, 'platforms'>): Platform[] {
  return (Object.keys(PLATFORM_LABELS) as Platform[]).filter(
    (platform) => route.platforms?.[platform]?.enabled ?? platform === 'claude',
  )
}

/** 绑定到单个平台时的平台入口开关；保留已有的平台模型规则。 */
export function bindRouteToPlatform<T extends Pick<RouteConfig, 'platforms'>>(route: T, platform: Platform): T {
  const platforms = { ...route.platforms }
  for (const key of Object.keys(PLATFORM_LABELS) as Platform[]) {
    platforms[key] = { ...platforms[key], enabled: key === platform }
  }
  return { ...route, platforms }
}

/** 这些平台都绑定了的策略，按目录顺序；没有绑定任何平台时不设限。 */
export function strategiesForPlatforms(catalog: CacheStrategyCatalog, platforms: Platform[]): PromptCacheStrategyType[] {
  return catalog.strategies
    .map((entry) => entry.type)
    .filter((type) => platforms.every((platform) => platformStrategies(catalog, platform)?.strategies.includes(type) ?? false))
}

/** 策略绑定的平台（策略 → 平台）。 */
export function strategyPlatforms(catalog: CacheStrategyCatalog, type: PromptCacheStrategyType): Platform[] {
  return catalog.strategies.find((entry) => entry.type === type)?.platforms ?? []
}

/** 路由绑定的平台里，没有绑定这个策略的那些。 */
export function unsupportedPlatforms(catalog: CacheStrategyCatalog, platforms: Platform[], type: PromptCacheStrategyType): Platform[] {
  return platforms.filter((platform) => !(platformStrategies(catalog, platform)?.strategies.includes(type) ?? false))
}

/** 平台定下来以后的默认策略：优先各平台自己的默认，其次第一个可选策略。 */
export function defaultStrategyForPlatforms(catalog: CacheStrategyCatalog, platforms: Platform[]): PromptCacheStrategyType | null {
  const allowed = strategiesForPlatforms(catalog, platforms)
  for (const platform of platforms) {
    const preferred = platformStrategies(catalog, platform)?.defaultStrategy
    if (preferred && allowed.includes(preferred)) return preferred
  }
  if (allowed.includes('current_high_cache')) return 'current_high_cache'
  return allowed[0] ?? null
}

/** 绑定的平台里没有缓存写的那些（目前是 Gemini）。 */
export function platformsWithoutCacheWrite(catalog: CacheStrategyCatalog, platforms: Platform[]): Platform[] {
  return platforms.filter((platform) => platformStrategies(catalog, platform)?.capabilities.cacheWrite === false)
}

/** 绑定的平台全都没有缓存写：策略按“无缓存写”语义展示。 */
export function boundWithoutCacheWrite(catalog: CacheStrategyCatalog, platforms: Platform[]): boolean {
  return platforms.length > 0 && platformsWithoutCacheWrite(catalog, platforms).length === platforms.length
}

export function platformListLabel(platforms: Platform[]): string {
  return platforms.map((platform) => PLATFORM_LABELS[platform]).join('、')
}

/** 策略没有绑定路由的某个平台时的提示；绑定合法返回 null。 */
export function strategyBindingError(catalog: CacheStrategyCatalog, platforms: Platform[], type: PromptCacheStrategyType): string | null {
  const missing = unsupportedPlatforms(catalog, platforms, type)
  if (missing.length === 0) return null
  const choices = strategiesForPlatforms(catalog, platforms).map((entry) => CACHE_STRATEGY_LABELS[entry])
  return `缓存策略“${CACHE_STRATEGY_LABELS[type]}”没有绑定平台 ${platformListLabel(missing)}；${
    choices.length ? `这条路由可选：${choices.join('、')}` : '这条路由绑定的平台没有共同可选的策略'
  }。`
}

/** 路由卡片 / 编辑页上的一句话：平台 → 策略。 */
export function routeBindingSummary(catalog: CacheStrategyCatalog, platforms: Platform[], type: PromptCacheStrategyType): string {
  if (platforms.length === 0) return '没有打开平台入口'
  const suffix = boundWithoutCacheWrite(catalog, platforms) && type !== 'no_cache' ? '（无缓存写）' : ''
  return `${platformListLabel(platforms)} → ${CACHE_STRATEGY_LABELS[type]}${suffix}`
}
