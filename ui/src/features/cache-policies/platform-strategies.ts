import type { PromptCacheStrategyType } from '../../types/runtime.ts'
import type { CacheStrategyCatalog, Platform, PlatformCacheStrategies } from '../../types/routes.ts'

/**
 * 路由 → 平台 → 缓存策略：策略声明它绑定的平台（可以多个），一条路由只绑定一个平台，
 * 策略从该平台绑定的那些里选。绑定关系以后端 `/cache-strategies/catalog` 为准，这里只做筛选与文案。
 */

export const PLATFORM_LABELS: Record<Platform, string> = { claude: 'Claude', gemini: 'Gemini' }

export const CACHE_STRATEGY_LABELS: Record<PromptCacheStrategyType, string> = {
  no_cache: '无缓存',
  passthrough: '不整形（透传）',
  current_high_cache: '本地模拟缓存',
  prefix_tool: '前缀追踪',
  stable_segment_cache: '稳定片段缓存',
  prefix_tool_plus: '前缀追踪 Plus',
  bounded_high_cache: '上下限优先缓存',
}

/** 策略挂在没有缓存写的平台（Gemini）上时的说明：写入恒为 0，非读取部分全部计入 input。 */
export const NO_CACHE_WRITE_STRATEGY_DESCRIPTIONS: Record<PromptCacheStrategyType, string> = {
  no_cache: '请求剥掉 cache_control，上游不缓存，用量里没有缓存读写。',
  passthrough: '请求原样透传，直接使用原始用量，不进入缓存计算。',
  current_high_cache: '本地模拟缓存命中；没有缓存写入，非读取部分全部计入 input。',
  prefix_tool: '按会话和路径追踪稳定前缀，命中的前缀计为读取；没有缓存写入。',
  stable_segment_cache: '从 tools、system 和历史消息提取稳定片段计为读取；没有缓存写入。',
  prefix_tool_plus: '分别控制输入、输出、读取三类 usage，以及非流式和小请求；没有缓存写入。',
  bounded_high_cache: '参数同本地模拟缓存；各字段上下限是最终约束，计费只在 input 与读取范围内补。',
}

const ALL_STRATEGIES: PromptCacheStrategyType[] = [
  'no_cache',
  'passthrough',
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

/** 这个平台绑定的策略，按目录顺序。 */
export function strategiesForPlatform(catalog: CacheStrategyCatalog, platform: Platform): PromptCacheStrategyType[] {
  const bound = platformStrategies(catalog, platform)?.strategies ?? []
  return catalog.strategies.map((entry) => entry.type).filter((type) => bound.includes(type))
}

/** 策略绑定的平台（策略 → 平台，可以多个）。 */
export function strategyPlatforms(catalog: CacheStrategyCatalog, type: PromptCacheStrategyType): Platform[] {
  return catalog.strategies.find((entry) => entry.type === type)?.platforms ?? []
}

/** 策略有没有绑定这个平台。 */
export function platformSupportsStrategy(catalog: CacheStrategyCatalog, platform: Platform, type: PromptCacheStrategyType): boolean {
  return platformStrategies(catalog, platform)?.strategies.includes(type) ?? false
}

/** 平台定下来以后的默认策略：优先平台自己的默认，其次本地模拟缓存，再次第一个可选策略。 */
export function defaultStrategyForPlatform(catalog: CacheStrategyCatalog, platform: Platform): PromptCacheStrategyType | null {
  const allowed = strategiesForPlatform(catalog, platform)
  const preferred = platformStrategies(catalog, platform)?.defaultStrategy
  if (preferred && allowed.includes(preferred)) return preferred
  if (allowed.includes('current_high_cache')) return 'current_high_cache'
  return allowed[0] ?? null
}

/** 平台没有缓存写（目前是 Gemini）：策略按“无缓存写”语义展示。 */
export function platformWithoutCacheWrite(catalog: CacheStrategyCatalog, platform: Platform): boolean {
  return platformStrategies(catalog, platform)?.capabilities.cacheWrite === false
}

/** 路由参数里对这个平台不生效的那些（后端目录给出）。 */
export function platformIgnoredParameters(catalog: CacheStrategyCatalog, platform: Platform): string[] {
  return platformStrategies(catalog, platform)?.ignoredParameters ?? []
}

export function platformListLabel(platforms: Platform[]): string {
  return platforms.map((platform) => PLATFORM_LABELS[platform]).join('、')
}

/** 策略没有绑定路由的平台时的提示；绑定合法返回 null。 */
export function strategyBindingError(catalog: CacheStrategyCatalog, platform: Platform, type: PromptCacheStrategyType): string | null {
  if (platformSupportsStrategy(catalog, platform, type)) return null
  const choices = strategiesForPlatform(catalog, platform).map((entry) => CACHE_STRATEGY_LABELS[entry])
  return `缓存策略“${CACHE_STRATEGY_LABELS[type]}”没有绑定平台 ${PLATFORM_LABELS[platform]}；${
    choices.length ? `这条路由可选：${choices.join('、')}` : `${PLATFORM_LABELS[platform]} 没有可选的策略`
  }。`
}

/** 路由卡片 / 编辑页上的一句话：平台 → 策略。 */
export function routeBindingSummary(catalog: CacheStrategyCatalog, platform: Platform, type: PromptCacheStrategyType): string {
  const suffix = platformWithoutCacheWrite(catalog, platform) && type !== 'no_cache' ? '（无缓存写）' : ''
  return `${PLATFORM_LABELS[platform]} → ${CACHE_STRATEGY_LABELS[type]}${suffix}`
}
