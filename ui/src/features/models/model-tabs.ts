import type { Platform } from '../../types/routes'
import type {
  ModelCapabilitiesPlatformStatus,
  ModelCapabilitiesStatus,
  ModelCapabilityItem,
  ModelPriceItem,
  ModelPricingPlatformStatus,
  ModelPricingStatus,
} from '../../types/models'

/** 模型页的页签：全部，或某一个平台。 */
export type ModelTab = 'all' | Platform

export const MODEL_PLATFORMS: readonly Platform[] = ['claude', 'gemini']

/** URL 里 `platform` 参数对应的页签：没有或认不出来时是“全部”，与其他页面的平台筛选一致。 */
export function modelTabFromParam(value: string | null | undefined): ModelTab {
  return value === 'claude' || value === 'gemini' ? value : 'all'
}

export function tabPlatforms(tab: ModelTab): Platform[] {
  return tab === 'all' ? [...MODEL_PLATFORMS] : [tab]
}

/** 某个平台的目录状态。接口不带平台参数时按平台放在 `byPlatform` 里；没有这一层时退回顶层。 */
export function capabilityStatusFor(
  status: ModelCapabilitiesStatus | undefined,
  platform: Platform,
): ModelCapabilitiesPlatformStatus | undefined {
  return status?.byPlatform?.[platform] ?? status
}

export function pricingStatusFor(
  status: ModelPricingStatus | undefined,
  platform: Platform,
): ModelPricingPlatformStatus | undefined {
  return status?.byPlatform?.[platform] ?? status
}

/** 页签里要显示的模型：按平台顺序（Claude 在前）拼起来，每个平台内部保持接口返回的顺序。 */
export function tabModels(status: ModelCapabilitiesStatus | undefined, tab: ModelTab): ModelCapabilityItem[] {
  return tabPlatforms(tab).flatMap((platform) =>
    (capabilityStatusFor(status, platform)?.models ?? []).filter((item) => item.platform === platform),
  )
}

/** 页签里要显示的价格条目，顺序规则同 `tabModels`。 */
export function tabPrices(status: ModelPricingStatus | undefined, tab: ModelTab): ModelPriceItem[] {
  return tabPlatforms(tab).flatMap((platform) =>
    (pricingStatusFor(status, platform)?.models ?? []).filter((item) => item.platform === platform),
  )
}

/** 各页签上显示的模型数。 */
export function modelTabCounts(status: ModelCapabilitiesStatus | undefined): Record<ModelTab, number> {
  const claude = tabModels(status, 'claude').length
  const gemini = tabModels(status, 'gemini').length
  return { all: claude + gemini, claude, gemini }
}
