import type { Platform } from "./routes";

export interface ModelPricing {
  inputCostPerToken: number;
  outputCostPerToken: number;
  /** 5 分钟缓存写入单价 */
  cacheCreationInputTokenCost: number;
  /** 1 小时缓存写入单价；来源没有时按 input 的 2 倍 */
  cacheCreation1hInputTokenCost: number;
  cacheReadInputTokenCost: number;
  tierThresholdTokens?: number | null;
  inputCostPerTokenAboveThreshold?: number | null;
  outputCostPerTokenAboveThreshold?: number | null;
  cacheReadInputTokenCostAboveThreshold?: number | null;
}

export interface ModelPriceItem {
  platform: Platform;
  model: string;
  pricing: ModelPricing;
  source?: string;
}

export interface ModelPricingPlatformStatus {
  available: boolean;
  source: string;
  sourceUrl: string;
  modelCount: number;
  lastSyncedAt?: string;
  lastError?: string;
  models: ModelPriceItem[];
}

export interface ModelPricingStatus extends ModelPricingPlatformStatus {
  byPlatform?: Partial<Record<Platform, ModelPricingPlatformStatus>>;
}

export interface ModelCapabilityItem {
  platform: Platform;
  listed: boolean;
  model: string;
  displayName: string;
  description?: string;
  maxInputTokens?: number;
  maxOutputTokens?: number;
  supportsPromptCaching?: boolean;
  supportedInputTypes: string[];
  source?: string;
}

export interface ModelCapabilitiesPlatformStatus {
  available: boolean;
  source: string;
  modelCount: number;
  lastSyncedAt?: string;
  lastError?: string;
  models: ModelCapabilityItem[];
  reasoningFields?: Record<
    string,
    {
      path: "output_config" | "reasoning";
      efforts: string[];
      defaultEffort?: string;
    }
  >;
}

export interface ModelCapabilitiesStatus extends ModelCapabilitiesPlatformStatus {
  byPlatform?: Partial<Record<Platform, ModelCapabilitiesPlatformStatus>>;
}

export interface ManualModelPricingRequest {
  inputCostPerMillion: number;
  outputCostPerMillion: number;
  cacheCreationInputCostPerMillion?: number;
  cacheCreation1hInputCostPerMillion?: number;
  cacheReadInputCostPerMillion?: number;
  tierThresholdTokens?: number;
  inputCostPerMillionAboveThreshold?: number;
  outputCostPerMillionAboveThreshold?: number;
  cacheReadInputCostPerMillionAboveThreshold?: number;
}

export interface UpsertManualModelRequest {
  platform?: Platform;
  listed?: boolean;
  model: string;
  displayName?: string;
  description?: string;
  maxInputTokens?: number;
  maxOutputTokens?: number;
  supportsPromptCaching?: boolean;
  supportedInputTypes: string[];
  pricing?: ManualModelPricingRequest;
  clearPricing?: boolean;
}

export interface ManualModelResponse {
  platform: Platform;
  success: boolean;
  message: string;
  model: string;
}

export interface ModelCatalogCandidate {
  platform: Platform;
  model: string;
  displayName: string;
  maxInputTokens?: number;
  maxOutputTokens?: number;
  supportsPromptCaching?: boolean;
  supportedInputTypes: string[];
  inCatalog: boolean;
  hasPricing: boolean;
}
export interface ModelCatalogDiscoverResponse {
  platform: Platform;
  source: string;
  sourceUrl: string;
  fetchedAt: string;
  candidates: ModelCatalogCandidate[];
}
export interface ModelCatalogAdoptResponse {
  platform: Platform;
  added: string[];
  skipped: string[];
  status: ModelCapabilitiesStatus;
}

/** 批量添加里的一项：只写名字，或再指定从哪个模型抄能力信息（上下限、输入类型）。 */
export type ModelCatalogAddItem = string | { model: string; inheritFrom?: string };

/** 清单改动（恢复内置、清空、批量添加、删除）后的结果。 */
export interface ModelCatalogChangeResponse {
  platform: Platform;
  added: string[];
  removed: string[];
  /** 批量添加时已在清单里、没有改动的模型。 */
  skipped: string[];
  status: ModelCapabilitiesPlatformStatus;
}

/** 各平台的内置模型表，按表里的顺序。 */
export interface ModelCatalogBuiltinResponse {
  byPlatform: Partial<Record<Platform, ModelCapabilityItem[]>>;
}

export interface ModelCatalogAccountProbe {
  accountId: number;
  name: string;
  ok: boolean;
  error?: string;
  /** 上游报出的模型数。 */
  upstreamCount: number;
  /** 这个账号能接的内置模型。 */
  models: string[];
}

/** 同步号池上游模型的结果；`applied` 为 false 时只是预览。 */
export interface ModelCatalogAccountSyncResponse {
  platform: Platform;
  applied: boolean;
  accounts: ModelCatalogAccountProbe[];
  /** 同步后清单里的内置模型。 */
  models: string[];
  /** 清单里现有的非内置模型，同步不动它们。 */
  keptCustom: string[];
  added: string[];
  removed: string[];
  /** 上游报出、但不在内置表里的名字。 */
  upstreamOnly: string[];
  upstreamOnlyTotal: number;
  status: ModelCapabilitiesPlatformStatus;
}
