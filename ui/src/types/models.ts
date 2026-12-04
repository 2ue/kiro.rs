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
