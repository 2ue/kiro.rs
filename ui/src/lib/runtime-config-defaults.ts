import { canonicalModelId } from './model-identity.ts'
import screeningTemplates from './request-screening-templates.json' with { type: 'json' }
import { defaultGlobalScreeningPolicy } from './request-screening-policy.ts'
import type {
  EmptyResponsePolicy,
  EmptyResponseScenario,
  CacheHitShapingPolicyPatch,
  CachePolicyConfig,
  CacheRoutePolicyPatch,
  BodyConversionConfig,
  ForcedContextBackoffConfig,
  ForcedKnowledgeEntry,
  ForcedModelFamily,
  ForcedModelMappingConfig,
  ForcedModelRouteOverride,
  ForcedModelRule,
  ForcedTooLongResponse,
  ImageProcessingConfig,
  MissingMaxTokensConfig,
  LocalRequestCompatConfig,
  RequestCaptureConfig,
  ModelMappingConfig,
  PayloadShapingConfig,
  PromptCacheCreationControlConfig,
  PromptInjectionConfig,
  RouteFeaturesConfig,
  ReportedUsageConfig,
  ReportedUsageFieldMode,
  ReportedUsageFieldPolicy,
  ReportedUsagePathPolicy,
  RuntimeConfig,
  WeightedCapacityConfig,
} from '@/types/api'

export const MAX_INFERENCE_UPSTREAM_ATTEMPTS = 32
export const MAX_LOCAL_RETRY_HANDOFF_FAILURES = 32
export const MAX_STREAM_PRE_OUTPUT_HOLD_SECS = 180

export function defaultEmptyResponsePolicy(): EmptyResponsePolicy {
  const names: EmptyResponseScenario[] = ['usage_only', 'no_frames', 'empty_body', 'incomplete_body', 'missing_completion', 'non_stream_missing_completion', 'incomplete_tool', 'read_error', 'idle_timeout', 'first_output_timeout', 'filtered_output', 'model_access_restricted', 'content_refusal']
  return { enabled: true, scenarios: Object.fromEntries(names.map((scenario) => [scenario, { action: scenario === 'content_refusal' ? 'return_empty' : scenario === 'filtered_output' || scenario === 'non_stream_missing_completion' ? 'error' : 'retry', maxRetries: scenario === 'content_refusal' || scenario === 'filtered_output' || scenario === 'non_stream_missing_completion' ? 0 : scenario === 'usage_only' || scenario === 'model_access_restricted' ? 1 : 5, forceDifferentCredential: scenario !== 'content_refusal', onExhausted: 'error' }])) }
}

const DEFAULT_OUTPUT_UPLIFT_MIN_TOKENS = 1000
const DEFAULT_OUTPUT_UPLIFT_PERCENT = 50
const DEFAULT_FINAL_CACHE_CREATION_MAX_TOKENS = 400000
const DEFAULT_FINAL_CACHE_CREATION_JITTER_MIN_TOKENS = 20000
const DEFAULT_FINAL_CACHE_CREATION_JITTER_MAX_TOKENS = 45000
const DEFAULT_FINAL_OUTPUT_MAX_TOKENS = 200000
const DEFAULT_FINAL_OUTPUT_JITTER_MIN_TOKENS = 5000
const DEFAULT_FINAL_OUTPUT_JITTER_MAX_TOKENS = 12000

export function preserveFieldPolicy(): ReportedUsageFieldPolicy {
  return {
    mode: 'preserve',
    maxTokens: 0,
    targetTokens: 0,
    normalMaxMultiplier: 1.1,
    moveDeltaToCacheRead: false,
  }
}

export function rawFieldPolicy(): ReportedUsageFieldPolicy {
  return { ...preserveFieldPolicy(), mode: 'raw' }
}

export function inputSamplePolicy(maxTokens = 96): ReportedUsageFieldPolicy {
  return { ...preserveFieldPolicy(), mode: 'sample-max', maxTokens, moveDeltaToCacheRead: true }
}

export function writerSamplePolicy(targetTokens = 3000, normalMaxMultiplier = 1.2): ReportedUsageFieldPolicy {
  return { ...preserveFieldPolicy(), mode: 'sample-target', targetTokens, normalMaxMultiplier }
}

export function pathPolicy(
  enabled = true,
  input: ReportedUsageFieldPolicy = rawFieldPolicy(),
  cacheCreation: ReportedUsageFieldPolicy = preserveFieldPolicy()
): ReportedUsagePathPolicy {
  return {
    enabled,
    skipNonStreamUsageProjection: false,
    strictCacheEligibilityStream: false,
    strictCacheEligibilityNonStream: false,
    finalCacheReadMaxTokens: 700000,
    finalCacheReadJitterMinTokens: 0,
    finalCacheReadJitterMaxTokens: 0,
    finalCacheCreationMaxTokens: DEFAULT_FINAL_CACHE_CREATION_MAX_TOKENS,
    finalCacheCreationJitterMinTokens: DEFAULT_FINAL_CACHE_CREATION_JITTER_MIN_TOKENS,
    finalCacheCreationJitterMaxTokens: DEFAULT_FINAL_CACHE_CREATION_JITTER_MAX_TOKENS,
    finalOutputGuardEnabled: true,
    outputUpliftMinTokens: DEFAULT_OUTPUT_UPLIFT_MIN_TOKENS,
    outputUpliftPercent: DEFAULT_OUTPUT_UPLIFT_PERCENT,
    finalOutputMaxTokens: DEFAULT_FINAL_OUTPUT_MAX_TOKENS,
    finalOutputJitterMinTokens: DEFAULT_FINAL_OUTPUT_JITTER_MIN_TOKENS,
    finalOutputJitterMaxTokens: DEFAULT_FINAL_OUTPUT_JITTER_MAX_TOKENS,
    input,
    output: rawFieldPolicy(),
    cacheRead: preserveFieldPolicy(),
    cacheCreation,
  }
}

export function defaultReportedUsage(): ReportedUsageConfig {
  return {
    default: pathPolicy(),
    pathOverrides: {
      '/cc': pathPolicy(true, inputSamplePolicy(96), writerSamplePolicy(3000)),
      '/ha': pathPolicy(true, inputSamplePolicy(96), preserveFieldPolicy()),
    },
  }
}

export function defaultCachePolicy(): CachePolicyConfig {
  return {
    default: {},
    currentHighCache: {},
    kiroRsTool: {},
    stableSegmentCache: {},
    kiroRsToolPlus: {},
    boundedHighCache: {},
    pathOverrides: {},
  }
}

export function defaultPayloadShaping(): PayloadShapingConfig {
  return {
    enabled: true,
    truncateHistoricalToolResults: true,
    historicalToolResultMaxChars: 8000,
    historicalToolResultHeadLines: 80,
    historicalToolResultTailLines: 40,
    discardHistoricalThinking: true,
    compressToolDefinitions: true,
    toolDefinitionsBudgetBytes: 20000,
    toolDescriptionMaxChars: 4000,
    toolSchemaAnnotationMaxChars: 1000,
    webFetchTrimEnabled: true,
    webFetchBodyMaxChars: 12000,
    fitCurrentPayloadToBudget: false,
    truncateCurrentToolResults: false,
    currentToolResultMaxChars: 80000,
    truncateCurrentUserContent: false,
    currentUserContentMaxChars: 120000,
    truncateCurrentDocuments: false,
    currentDocumentMaxChars: 80000,
    truncateCurrentImages: false,
    currentImagesMaxBytes: 180000,
    oversizedImageHandling: 'drop-with-placeholder',
  }
}

export function defaultImageProcessing(): ImageProcessingConfig {
  return {
    mode: 'safe' as const,
    safeMaterializeFileSources: true,
    safeDownloadRemoteSources: true,
    safeNormalizeBase64MediaTypes: true,
    resizeEnabled: false,
    resizeMaxLongSide: 1568,
    resizeMaxBytes: 400000,
    resizeJpegQuality: 85,
  }
}

export function defaultBodyConversion(): BodyConversionConfig {
  return {
    toolSchemaNormalization: true,
    toolNameMapping: true,
    toolSchemaKeyMapping: 'sanitize',
    toolSchemaKeyValidationRegex: '^[a-zA-Z0-9_.-]{1,64}$',
    toolChoiceSteering: true,
    officialThinkingTimeline: true,
    nativeReasoningFields: true,
    syntheticThinkingSignatures: true,
    toolPairingRepair: true,
    historyPlaceholderTools: true,
    historyImageDedup: false,
    codeExecution: { enabled: false, pathOverrides: {}, timeoutMs: 5000, maxOutputBytes: 16384, maxCodeBytes: 65536 },
  }
}

export function normalizeBodyConversion(input?: Partial<BodyConversionConfig> | null): BodyConversionConfig {
  const base = defaultBodyConversion()
  return {
    toolSchemaNormalization: input?.toolSchemaNormalization ?? base.toolSchemaNormalization,
    toolNameMapping: input?.toolNameMapping ?? base.toolNameMapping,
    toolSchemaKeyMapping: input?.toolSchemaKeyMapping ?? base.toolSchemaKeyMapping,
    toolSchemaKeyValidationRegex: input?.toolSchemaKeyValidationRegex ?? base.toolSchemaKeyValidationRegex,
    toolChoiceSteering: input?.toolChoiceSteering ?? base.toolChoiceSteering,
    officialThinkingTimeline: input?.officialThinkingTimeline ?? base.officialThinkingTimeline,
    nativeReasoningFields: input?.nativeReasoningFields ?? base.nativeReasoningFields,
    syntheticThinkingSignatures: input?.syntheticThinkingSignatures ?? base.syntheticThinkingSignatures,
    toolPairingRepair: input?.toolPairingRepair ?? base.toolPairingRepair,
    historyPlaceholderTools: input?.historyPlaceholderTools ?? base.historyPlaceholderTools,
    historyImageDedup: input?.historyImageDedup ?? base.historyImageDedup,
    codeExecution: {
      enabled: input?.codeExecution?.enabled ?? base.codeExecution.enabled,
      pathOverrides: { ...(input?.codeExecution?.pathOverrides ?? base.codeExecution.pathOverrides) },
      timeoutMs: input?.codeExecution?.timeoutMs ?? base.codeExecution.timeoutMs,
      maxOutputBytes: input?.codeExecution?.maxOutputBytes ?? base.codeExecution.maxOutputBytes,
      maxCodeBytes: input?.codeExecution?.maxCodeBytes ?? base.codeExecution.maxCodeBytes,
    },
  }
}

/**
 * Placeholder until the runtime config loads; the backend always returns the full structure.
 * Item defaults come from the catalog endpoint, so nothing here duplicates backend text.
 */
export function emptyPromptInjection(): PromptInjectionConfig {
  return {
    applyToCountTokens: true,
    defaults: {} as PromptInjectionConfig['defaults'],
    texts: {},
    pathOverrides: {},
  }
}

export function normalizePromptInjection(input?: Partial<PromptInjectionConfig> | null): PromptInjectionConfig {
  const base = emptyPromptInjection()
  const texts: PromptInjectionConfig['texts'] = {}
  for (const [key, value] of Object.entries(input?.texts ?? {})) {
    if (typeof value === 'string' && value.trim()) texts[key as keyof typeof texts] = value
  }
  const pathOverrides: PromptInjectionConfig['pathOverrides'] = {}
  for (const [prefix, items] of Object.entries(input?.pathOverrides ?? {})) {
    const kept = Object.fromEntries(
      Object.entries(items ?? {}).filter(([, item]) => item && (item.enabled !== undefined || item.externalPool !== undefined)),
    )
    if (Object.keys(kept).length > 0) pathOverrides[prefix] = kept
  }
  return {
    applyToCountTokens: input?.applyToCountTokens ?? base.applyToCountTokens,
    defaults: { ...base.defaults, ...(input?.defaults ?? {}) },
    texts,
    pathOverrides,
  }
}

export function defaultRouteFeatures(): RouteFeaturesConfig {
  return {
    defaults: {
      thinkingModelName: true,
      thinkingTrigger: 'real_request',
      channelLeakGuard: false,
      channelLeakGuardStream: true,
      modelDrivenWebSearch: false,
      returnRequestModel: true,
    },
    pathOverrides: {},
  }
}

export function normalizeRouteFeatures(input?: Partial<RouteFeaturesConfig> | null): RouteFeaturesConfig {
  const base = defaultRouteFeatures()
  const pathOverrides: RouteFeaturesConfig['pathOverrides'] = {}
  for (const [prefix, route] of Object.entries(input?.pathOverrides ?? {})) {
    const kept = Object.fromEntries(Object.entries(route ?? {}).filter(([, value]) => value !== undefined && value !== null))
    if (Object.keys(kept).length > 0) pathOverrides[prefix] = kept
  }
  return { defaults: { ...base.defaults, ...(input?.defaults ?? {}) }, pathOverrides }
}

export function defaultMissingMaxTokens(): MissingMaxTokensConfig {
  return {
    policy: 'default_value',
    defaultValue: 20480,
  }
}

export function normalizeMissingMaxTokens(input?: Partial<MissingMaxTokensConfig> | null): MissingMaxTokensConfig {
  const base = defaultMissingMaxTokens()
  const policy = input?.policy === 'reject' ? 'reject' : base.policy
  return {
    policy,
    defaultValue: toWhole(input?.defaultValue ?? base.defaultValue, 1, 200000),
  }
}

export function defaultLocalRequestCompat(): LocalRequestCompatConfig {
  return {
    dropEffortNone: true,
    thinkingTypeAliases: true,
    repairThinkingBudget: true,
    normalizeMessageRoles: true,
    normalizeMessageContent: true,
    normalizeEffortCase: true,
    dropUnknownEffort: true,
    zeroUsageOnHoldExpiredMessageStart: true,
  }
}

/** Missing switches fall back to the default, so older servers keep today's behavior. */
export function normalizeLocalRequestCompat(input?: Partial<LocalRequestCompatConfig> | null): LocalRequestCompatConfig {
  const base = defaultLocalRequestCompat()
  const out = { ...base }
  for (const key of Object.keys(base) as (keyof LocalRequestCompatConfig)[]) {
    const value = input?.[key]
    if (typeof value === 'boolean') out[key] = value
  }
  return out
}

export function defaultRequestCapture(): RequestCaptureConfig {
  return {
    enabled: false,
    dir: 'logs/request-capture',
    usageOnly: true,
    toolChoice: true,
    maxFiles: 200,
    maxBodyBytes: 2 * 1024 * 1024,
  }
}

export function normalizeRequestCapture(input?: Partial<RequestCaptureConfig> | null): RequestCaptureConfig {
  const base = defaultRequestCapture()
  return {
    enabled: input?.enabled ?? base.enabled,
    dir: input?.dir?.trim() || base.dir,
    usageOnly: input?.usageOnly ?? base.usageOnly,
    toolChoice: input?.toolChoice ?? base.toolChoice,
    maxFiles: toWhole(input?.maxFiles ?? base.maxFiles, 1, 2000),
    maxBodyBytes: toWhole(input?.maxBodyBytes ?? base.maxBodyBytes, 1024, 8 * 1024 * 1024),
  }
}

export function defaultWeightedCapacity(): WeightedCapacityConfig {
  return {
    enabled: false,
    maxUnitsPerRequest: 8,
    tiers: [
      { minTokens: 0, units: 1 },
      { minTokens: 100000, units: 2 },
      { minTokens: 300000, units: 4 },
      { minTokens: 700000, units: 8 },
    ],
  }
}

export function normalizeWeightedCapacity(input?: Partial<WeightedCapacityConfig> | null): WeightedCapacityConfig {
  const base = defaultWeightedCapacity()
  const maxUnitsPerRequest = toWhole(input?.maxUnitsPerRequest ?? base.maxUnitsPerRequest, 1, 64)
  const tiers = (input?.tiers?.length ? input.tiers : base.tiers)
    .map((tier) => ({
      minTokens: toWhole(tier.minTokens),
      units: toWhole(tier.units, 1, maxUnitsPerRequest),
    }))
    .sort((a, b) => a.minTokens - b.minTokens)
    .filter((tier, index, all) => all.findIndex((item) => item.minTokens === tier.minTokens) === index)

  return {
    enabled: Boolean(input?.enabled ?? base.enabled),
    maxUnitsPerRequest,
    tiers: tiers.length ? tiers : base.tiers,
  }
}

export function normalizeImageProcessing(input?: Partial<ImageProcessingConfig> | null): ImageProcessingConfig {
  const next: ImageProcessingConfig = {
    ...defaultImageProcessing(),
    ...(input ?? {}),
  }
  if (next.mode === 'light') {
    return {
      mode: 'light',
      safeMaterializeFileSources: false,
      safeDownloadRemoteSources: false,
      safeNormalizeBase64MediaTypes: false,
      resizeEnabled: Boolean(next.resizeEnabled),
      resizeMaxLongSide: Math.min(8000, Math.max(256, Math.round(Number(next.resizeMaxLongSide) || 1568))),
      resizeMaxBytes: Math.min(5242880, Math.max(32768, Math.round(Number(next.resizeMaxBytes) || 400000))),
      resizeJpegQuality: Math.min(100, Math.max(40, Math.round(Number(next.resizeJpegQuality) || 85))),
    }
  }
  return {
    mode: 'safe',
    safeMaterializeFileSources: Boolean(next.safeMaterializeFileSources),
    safeDownloadRemoteSources: Boolean(next.safeDownloadRemoteSources),
    safeNormalizeBase64MediaTypes: Boolean(next.safeNormalizeBase64MediaTypes),
    resizeEnabled: Boolean(next.resizeEnabled),
    resizeMaxLongSide: Math.min(8000, Math.max(256, Math.round(Number(next.resizeMaxLongSide) || 1568))),
    resizeMaxBytes: Math.min(5242880, Math.max(32768, Math.round(Number(next.resizeMaxBytes) || 400000))),
    resizeJpegQuality: Math.min(100, Math.max(40, Math.round(Number(next.resizeJpegQuality) || 85))),
  }
}

export function defaultCacheHitShaping(): Required<CacheHitShapingPolicyPatch> {
  return {
    enabled: false,
    targetHitRatio: 0.9,
    ratioJitter: 0.04,
    minCacheReadTokens: 1024,
    minCacheCreationTokens: 1024,
    minCostRatio: 1,
    maxReadMultiplier: 0,
    minCreationRatio: 0,
    readAwareCostFloor: false,
    costFloorTopUpInput: true,
  }
}

export function defaultPromptCacheCreationControl(): PromptCacheCreationControlConfig {
  return {
    enabled: true,
    scopeMode: 'conversation_model',
    minSuccessfulRequestsBetweenCreation: 3,
    minCreationIntervalSecs: 60,
    minCreationDeltaTokens: 12000,
    maxCreationTokensPerEvent: 30000,
    creationBudgetWindowSecs: 300,
    maxCreationTokensPerWindow: 120000,
    expireAfterIdleSecs: 3600,
  }
}

export function defaultExternalPoolsConfig() {
  return {
    externalPoolsEnabled: false,
    externalPoolGlobalMaxConcurrentRequests: 0,
    externalPoolMaxQueuedRequests: 0,
    externalPoolMaxInputTokens: 1000000,
    externalPoolCapacityMode: 'fail_fast' as const,
    externalPoolDispatchMaxWaitSecs: 30,
    externalPoolRetryMaxAttempts: 0,
    externalPoolRetryStatusCodes: [408, 425, 429, 500, 502, 503, 504, 529],
    externalPoolRetryOnNetworkError: true,
    externalPoolRetryOnProtocolError: true,
    externalPoolSamePoolRetryCount: 3,
    externalPoolSamePoolRetryStatusCodes: [401, 403, 429, 500, 502, 503, 504],
    externalPoolSamePoolRetryDelayMs: 500,
    externalPoolTransientFailurePriorityPenalty: 20,
    externalPoolTransientFailureCooldownThreshold: 0,
    externalPoolQualityAwareSchedulingEnabled: false,
    externalPoolQualityEwmaAlpha: 0.2,
    externalPoolQualitySampleTtlSecs: 600,
    externalPoolQualityMinSamples: 5,
    externalPoolQualityPriorityWeight: 1,
    externalPoolQualityLoadWeight: 100,
    externalPoolQualityErrorWeight: 100,
    externalPoolQualityLatencyWeight: 10,
    externalPoolQualityProbationWeight: 50,
    externalPoolQualityTopK: 3,
    externalPoolDegradeWindowSecs: 120,
    externalPoolDegradeErrorRateThreshold: 0.5,
    externalPoolDegradeProbationSecs: 180,
    externalPoolMaxProbationSecs: 900,
    externalPoolProbeSharePercent: 5,
    externalPoolRecoveryRampSecs: 60,
    externalDirectPolicyEnabled: false,
    directExternalOnLocalMaintenance: false,
    directExternalModelRules: [],
    directExternalPathRules: [],
    externalPoolRouteMode: 'allow_all' as const,
    externalPoolRouteRules: [],
    localPoolRouteMode: 'allow_all' as const,
    localPoolRouteRules: [],
    fallbackOnLocalCapacityExhausted: true,
    fallbackOnSchedulerRedisDegraded: true,
    fallbackOnNoAvailableCredentials: true,
    fallbackOnLocalTransientExhausted: true,
    fallbackOnUnsupportedModel: false,
    localPoolPreflightEnabled: true,
    localRetryHandoffEnabled: true,
    localRetryHandoffAfterFailures: 2,
    externalPoolLocalRescueEnabled: true,
    externalPoolLocalRescueOnRateLimit: true,
    externalPoolLocalRescueOnTimeout: true,
    externalPoolLocalRescueOnCapacity: true,
    externalPoolLocalRescueMaxWaitSecs: 15,
    localPoolCircuitEnabled: false,
    localPoolCircuitWindowSecs: 300,
    localPoolCircuitOpenAfterFailures: 5,
    localPoolCircuitRequireDistinctCredentials: 5,
    localPoolCircuitMinRatioPercent: 30,
    localPoolCircuitOpenSecs: 30,
    localPoolCircuitHalfOpenProbes: 3,
    externalPoolAutoDisableEnabled: false,
    externalPoolAutoDisableOnAuthError: true,
    externalPoolAutoDisableOnSecurityLock: true,
    externalPoolAutoDisableOnQuotaExhausted: false,
    externalPoolAutoDisableOnMisconfiguredEndpoint: false,
    externalPoolAutoDisableFailureThreshold: 1,
    externalPoolAutoDisableWindowSecs: 60,
    externalPoolAutoDisableDurationSecs: 0,
    externalPoolRateLimitCooldownSecs: 30,
    externalPoolServerErrorCooldownSecs: 10,
    externalPoolNetworkErrorCooldownSecs: 10,
    externalPoolProtocolErrorCooldownSecs: 10,
    externalPoolModelUnavailableCooldownMode: 'model' as const,
    externalPoolModelUnavailableCooldownSecs: 10,
    externalPoolRequestTimeoutSecs: 180,
    externalPoolStreamRequestTimeoutSecs: 0,
    externalPoolStreamIdleTimeoutSecs: 180,
    externalPoolStreamFirstOutputTimeoutSecs: 120,
    externalPoolStreamPreOutputRetryEnabled: true,
    externalPoolAutoDisableOnChannelDisabled: true,
    externalPoolUsageProjectionUpliftPercent: 25,
    externalPoolUsageProjectionCostFloorEnabled: true,
    externalPoolUsageProjectionCostFloorMarginPercent: 10,
    externalPoolUsageProjectionOutputUpliftMinTokens: 0,
    externalPoolUsageProjectionOutputUpliftPercent: 0,
    externalPoolStreamResponseMode: 'event_passthrough' as const,
    externalPoolUsageDebugEnabled: false,
    externalPoolUsageDebugDir: '/tmp/kiro-rs/external-pool-usage-debug',
    externalPoolUsageDebugMaxBodyBytes: 8192,
    externalPoolUsageDebugMaxFiles: 1000,
  }
}

export function defaultModelMappingConfig() {
  return {
    enabled: true,
    autoGenerateRules: true,
    allowVersionFallback: true,
    allowCrossFamilyFallback: false,
    rules: [],
  }
}

export function normalizeModelMapping(config?: Partial<ModelMappingConfig> | null): ModelMappingConfig {
  return {
    ...defaultModelMappingConfig(),
    ...(config ?? {}),
    rules: (config?.rules ?? [])
      .map((rule) => ({
        enabled: rule.enabled !== false,
        source: rule.source.trim().toLowerCase(),
        target: rule.target.trim().toLowerCase(),
        kind: rule.kind || 'alias',
        note: rule.note?.trim() || null,
      }))
      .filter((rule) => rule.source && rule.target),
  }
}

// ─── 强制模型收敛（forcedModelMapping），与后端 ForcedModelMappingConfig::normalized 对齐 ─────

export const FORCED_MODEL_FAMILIES: ForcedModelFamily[] = ['opus', 'fable', 'mythos', 'sonnet', 'haiku']
export const DEFAULT_FORCED_SONNET_TARGET = 'claude-sonnet-4-5'
export const DEFAULT_FORCED_HAIKU_TARGET = 'claude-haiku-4-5'

export function normalizeForcedTarget(model: string): string {
  const normalized = model.trim().toLowerCase()
  return normalized.startsWith('claude-') ? normalized.replace(/\./g, '-') : normalized
}

export const FORCED_TARGET_PRESETS = [
  { label: 'Haiku 4.5', model: DEFAULT_FORCED_HAIKU_TARGET },
  { label: 'Sonnet 4.5', model: DEFAULT_FORCED_SONNET_TARGET },
  { label: 'Haiku 5.5', model: 'claude-haiku-5-5' },
  { label: 'Qwen3-Coder-Next', model: 'qwen3-coder-next' },
  { label: 'DeepSeek 3.2', model: 'deepseek-3.2' },
  { label: 'MiniMax M2.5', model: 'minimax-m2.5' },
  { label: 'MiniMax M2.1', model: 'minimax-m2.1' },
  { label: 'GLM-4', model: 'glm-4' },
  { label: 'GLM-5', model: 'glm-5' },
] as const

export function forcedTargetPresetModel(model: string, catalog: ReadonlyArray<{ model: string }>): string | undefined {
  const key = normalizeForcedTarget(model)
  return catalog.find((item) => normalizeForcedTarget(item.model) === key)?.model
}
export const DEFAULT_FORCED_LISTED_MODELS = [
  'claude-3-5-sonnet-20241022',
  'claude-3-5-sonnet-20240620',
  'claude-3-5-haiku-20241022',
  'claude-3-7-sonnet-20250219',
  'claude-sonnet-4-20250514',
  'claude-opus-4-20250514',
  'claude-opus-4-1-20250805',
  'claude-sonnet-4-5-20250929',
  'claude-haiku-4-5-20251001',
  'claude-opus-4-5-20251101',
  'claude-opus-4-6',
  'claude-opus-4-7',
  'claude-opus-4-8',
  'claude-opus-5',
  'claude-sonnet-4-6',
  'claude-sonnet-5',
  'claude-fable-5-1',
  'claude-fable-5',
  'claude-fable-5-2',
  'claude-haiku-4-5',
  'claude-haiku-5-5',
  'claude-opus-4-5',
  'claude-opus-5-5',
  'claude-sonnet-4-5',
  'claude-sonnet-5-5',
]

export function isForcedListedModel(model: string): boolean {
  const id = model.trim().toLowerCase().replace(/\./g, '-')
  if (!/^[a-z0-9\[\]-]{1,200}$/.test(id)) return false
  const base = id.replace(/\[1m\](?=-thinking$|$)/i, '').replace(/-thinking$/, '')
  return ['opus', 'sonnet', 'haiku', 'opusplan', 'auto'].includes(base)
    || (base.startsWith('claude-') && base.slice(7).split('-').some((part) => ['opus', 'sonnet', 'haiku', 'fable', 'mythos'].includes(part)))
}

/** 后端对退避参数的取值范围（超出时后端会夹紧，前端保存前先按同样范围夹紧）。 */
export const FORCED_CONTEXT_BACKOFF_LIMITS = {
  safetyMarginRatio: { min: 0, max: 0.5 },
  minReservedOutputTokens: { min: 1024, max: 64000 },
  keepRecentToolResults: { min: 1, max: 64 },
  stepTokens: { min: 1000, max: 500000 },
  maxReservedOutputTokens: { min: 1024, max: 64000 },
  summaryPrecompactRatio: { min: 0.3, max: 0.95 },
  summaryTargetRatio: { min: 0.2, max: 0.85 },
  summaryTimeoutSecs: { min: 5, max: 300 },
  retryBudgetRatio: { min: 0.3, max: 0.95 },
  toolBudgetRatio: { min: 0.05, max: 1 },
} as const

export const FORCED_TOO_LONG_RESPONSES: readonly ForcedTooLongResponse[] = ['prompt_too_long', 'overloaded']

export function defaultForcedModelRules(): ForcedModelRule[] {
  return []
}

export function defaultForcedContextBackoff(): ForcedContextBackoffConfig {
  return {
    safetyMarginRatio: 0.05,
    minReservedOutputTokens: 8000,
    keepRecentToolResults: 8,
    stepTokens: 50000,
    maxReservedOutputTokens: 32000,
    summaryEnabled: true,
    summaryPrecompactRatio: 0.75,
    summaryTargetRatio: 0.45,
    summaryTimeoutSecs: 120,
    retryBudgetRatio: 0.65,
    toolBudgetRatio: 0.3,
    tooLongResponse: 'prompt_too_long',
  }
}

export function defaultForcedModelMapping(): ForcedModelMappingConfig {
  return {
    enabled: false,
    rules: defaultForcedModelRules(),
    listedModels: [...DEFAULT_FORCED_LISTED_MODELS],
    defaultTarget: DEFAULT_FORCED_HAIKU_TARGET,
    pathOverrides: {},
    modelOverrides: {},
    imageRouting: { enabled: false, target: DEFAULT_FORCED_HAIKU_TARGET, onlyWhenUnsupported: true, candidates: [], textOnlyModels: [] },
    contextBackoff: defaultForcedContextBackoff(),
    interleavedTextAsThinking: true,
    defaultThinkingEnabled: false,
    defaultThinkingDisplay: 'model',
    knowledge: [],
  }
}

/** 路由前缀写法与后端一致：去首尾空白和末尾斜杠，补前导斜杠，空值视为 `/`。 */
export function canonicalForcedRoutePrefix(prefix: string): string {
  const trimmed = prefix.trim().replace(/\/+$/, '')
  if (!trimmed) return '/'
  return trimmed.startsWith('/') ? trimmed : `/${trimmed}`
}

/** 知识条目关键词：只按中英文逗号拆分，关键词本身可以带空格（例如 "claude models"）。 */
export function parseForcedKnowledgeTopics(value: string): string[] {
  const seen = new Set<string>()
  const topics: string[] = []
  for (const raw of value.split(/[,，]/)) {
    const topic = raw.trim().toLowerCase()
    if (!topic || seen.has(topic)) continue
    seen.add(topic)
    topics.push(topic)
  }
  return topics
}

function uniqueLowercase(values: string[] | undefined | null): string[] {
  const seen = new Set<string>()
  const out: string[] = []
  for (const raw of values ?? []) {
    const value = String(raw ?? '').trim().toLowerCase()
    if (!value || seen.has(value)) continue
    seen.add(value)
    out.push(value)
  }
  return out
}

function clampBackoffNumber(value: unknown, fallback: number, min: number, max: number, integer: boolean): number {
  const parsed = Number(value)
  if (!Number.isFinite(parsed)) return fallback
  const rounded = integer ? Math.round(parsed) : Number(parsed.toFixed(4))
  return Math.min(max, Math.max(min, rounded))
}

export function normalizeForcedModelMapping(input?: Partial<ForcedModelMappingConfig> | null): ForcedModelMappingConfig {
  const base = defaultForcedModelMapping()
  const rules = (input?.rules ?? base.rules)
    .map((rule) => ({
      families: uniqueLowercase(rule?.families),
      target: normalizeForcedTarget(String(rule?.target ?? '')),
    }))
    .filter((rule) => rule.families.length > 0 && rule.target)

  const pathOverrides: Record<string, ForcedModelRouteOverride> = {}
  const overrideEntries = Object.entries(input?.pathOverrides ?? {})
    .map(([prefix, value]) => [canonicalForcedRoutePrefix(prefix), value] as const)
    .filter(([, value]) => typeof value?.enabled === 'boolean')
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
  for (const [prefix, value] of overrideEntries) pathOverrides[prefix] = { enabled: value!.enabled }

  const modelOverrides: Record<string, string> = {}
  for (const [model, target] of Object.entries(input?.modelOverrides ?? {})) {
    const normalizedModel = model.trim().toLowerCase().replace(/\./g, '-')
    const normalizedTarget = normalizeForcedTarget(String(target ?? ''))
    if (normalizedModel && normalizedTarget) modelOverrides[normalizedModel] = normalizedTarget
  }

  const backoffInput: Partial<ForcedContextBackoffConfig> = input?.contextBackoff ?? {}
  const backoffBase = base.contextBackoff
  const limits = FORCED_CONTEXT_BACKOFF_LIMITS
  const contextBackoff: ForcedContextBackoffConfig = {
    safetyMarginRatio: clampBackoffNumber(backoffInput.safetyMarginRatio, backoffBase.safetyMarginRatio, limits.safetyMarginRatio.min, limits.safetyMarginRatio.max, false),
    minReservedOutputTokens: clampBackoffNumber(backoffInput.minReservedOutputTokens, backoffBase.minReservedOutputTokens, limits.minReservedOutputTokens.min, limits.minReservedOutputTokens.max, true),
    keepRecentToolResults: clampBackoffNumber(backoffInput.keepRecentToolResults, backoffBase.keepRecentToolResults, limits.keepRecentToolResults.min, limits.keepRecentToolResults.max, true),
    stepTokens: clampBackoffNumber(backoffInput.stepTokens, backoffBase.stepTokens, limits.stepTokens.min, limits.stepTokens.max, true),
    maxReservedOutputTokens: clampBackoffNumber(backoffInput.maxReservedOutputTokens, backoffBase.maxReservedOutputTokens, limits.maxReservedOutputTokens.min, limits.maxReservedOutputTokens.max, true),
    summaryEnabled: typeof backoffInput.summaryEnabled === 'boolean' ? backoffInput.summaryEnabled : backoffBase.summaryEnabled,
    summaryPrecompactRatio: clampBackoffNumber(backoffInput.summaryPrecompactRatio, backoffBase.summaryPrecompactRatio, limits.summaryPrecompactRatio.min, limits.summaryPrecompactRatio.max, false),
    summaryTargetRatio: clampBackoffNumber(backoffInput.summaryTargetRatio, backoffBase.summaryTargetRatio, limits.summaryTargetRatio.min, limits.summaryTargetRatio.max, false),
    summaryTimeoutSecs: clampBackoffNumber(backoffInput.summaryTimeoutSecs, backoffBase.summaryTimeoutSecs, limits.summaryTimeoutSecs.min, limits.summaryTimeoutSecs.max, true),
    retryBudgetRatio: clampBackoffNumber(backoffInput.retryBudgetRatio, backoffBase.retryBudgetRatio, limits.retryBudgetRatio.min, limits.retryBudgetRatio.max, false),
    toolBudgetRatio: clampBackoffNumber(backoffInput.toolBudgetRatio, backoffBase.toolBudgetRatio, limits.toolBudgetRatio.min, limits.toolBudgetRatio.max, false),
    tooLongResponse: FORCED_TOO_LONG_RESPONSES.includes(backoffInput.tooLongResponse as ForcedTooLongResponse)
      ? backoffInput.tooLongResponse as ForcedTooLongResponse
      : backoffBase.tooLongResponse,
  }

  const knowledge: ForcedKnowledgeEntry[] = (input?.knowledge ?? [])
    .map((entry) => {
      const locale = String(entry?.locale ?? '').trim().toLowerCase()
      const normalized: ForcedKnowledgeEntry = {
        id: String(entry?.id ?? '').trim(),
        enabled: entry?.enabled !== false,
        topics: uniqueLowercase(entry?.topics),
        fact: String(entry?.fact ?? '').trim(),
      }
      if (locale === 'en' || locale === 'zh') normalized.locale = locale
      return normalized
    })
    .filter((entry) => entry.topics.length > 0 && entry.fact)

  return {
    enabled: input?.enabled === true,
    listedModels: uniqueLowercase((input?.listedModels ?? base.listedModels).map((model) => model.replace(/\./g, '-'))),
    rules,
    defaultTarget: normalizeForcedTarget(String(input?.defaultTarget ?? '')) || base.defaultTarget,
    pathOverrides,
    modelOverrides,
    imageRouting: {
      enabled: input?.imageRouting?.enabled === true,
      target: canonicalModelId(String(input?.imageRouting?.target ?? '')) || base.imageRouting.target,
      onlyWhenUnsupported: input?.imageRouting?.onlyWhenUnsupported !== false,
      candidates: (input?.imageRouting?.candidates ?? []).map((candidate) => ({ model: canonicalModelId(String(candidate.model ?? '')), requireExplicitSupport: candidate.requireExplicitSupport === true })).filter((candidate, index, list) => candidate.model && list.findIndex((other) => other.model === candidate.model) === index).slice(0, 16),
      textOnlyModels: uniqueLowercase((input?.imageRouting?.textOnlyModels ?? []).map(canonicalModelId)),
    },
    contextBackoff,
    interleavedTextAsThinking: input?.interleavedTextAsThinking ?? base.interleavedTextAsThinking,
    defaultThinkingEnabled: input?.defaultThinkingEnabled ?? base.defaultThinkingEnabled,
    defaultThinkingDisplay: input?.defaultThinkingDisplay === 'omitted' || input?.defaultThinkingDisplay === 'summarized'
      ? input.defaultThinkingDisplay : 'model',
    knowledge,
  }
}

/** 保存前的校验：后端会静默丢弃不完整的规则，这里改为明确提示，避免用户以为规则已生效。 */
export function forcedModelMappingError(config: ForcedModelMappingConfig): string | null {
  for (const model of config.listedModels) {
    if (!isForcedListedModel(model)) return `对外模型名称无法解析：${model || '空名称'}`
  }
  for (const [index, rule] of config.rules.entries()) {
    if (rule.families.length === 0) return `强制模型收敛第 ${index + 1} 条规则没有选择模型族`
    if (!rule.target.trim()) return `强制模型收敛第 ${index + 1} 条规则没有填写目标模型`
  }
  if (!config.defaultTarget.trim()) return '强制模型收敛的默认目标模型不能为空'
  if (config.imageRouting.enabled && config.imageRouting.candidates.length === 0 && !config.imageRouting.target.trim()) return '图片路由目标模型不能为空'
  if (config.imageRouting.enabled && config.imageRouting.candidates.some((candidate) => !candidate.model.trim())) return '视觉候选模型不能为空'
  for (const [index, entry] of config.knowledge.entries()) {
    if (entry.topics.length === 0 || !entry.fact.trim()) return `强制模型收敛第 ${index + 1} 个知识条目缺少关键词或内容`
  }
  return null
}

/** 同一个模型族出现在多条规则里时，只有第一条生效；返回被遮住的族及其所在规则序号（从 1 开始）。 */
export function shadowedForcedFamilies(rules: ForcedModelRule[]): Array<{ family: string; winner: number; shadowed: number[] }> {
  const positions = new Map<string, number[]>()
  rules.forEach((rule, index) => {
    for (const family of uniqueLowercase(rule.families)) {
      positions.set(family, [...(positions.get(family) ?? []), index + 1])
    }
  })
  return [...positions.entries()]
    .filter(([, indexes]) => indexes.length > 1)
    .map(([family, [winner, ...shadowed]]) => ({ family, winner: winner!, shadowed }))
}

/** 是否有任意路由实际开启了强制收敛（总开关或某条路由覆盖为开启），与后端 any_route_enabled 一致。 */
export function forcedModelMappingAnyRouteEnabled(config: ForcedModelMappingConfig): boolean {
  return config.enabled || Object.values(config.pathOverrides).some((route) => route.enabled === true)
}

export const emptyRuntimeConfig: RuntimeConfig = {
  proxyUrl: null,
  proxyUsername: null,
  proxyPassword: null,
  credentialRpm: 0,
  requestAdmission: {
    rpm: 300,
    maxConcurrentRequests: 32,
    maxQueuedRequests: 64,
    queueTimeoutMs: 1000,
  },
  credentialMaxConcurrentRequests: 0,
  credentialInfoRefreshConcurrency: 3,
  kiroCreditUnitPriceUsd: null,
  credentialTransientCooldownSecs: 10,
  credentialRateLimitCooldownSecs: 30,
  credentialServerErrorCooldownSecs: 5,
  credentialNetworkErrorCooldownSecs: 5,
  credentialStreamErrorCooldownSecs: 5,
  credentialEmptyTurnCooldownEnabled: false,
  refusalProtection: {
    enabled: true,
    cooldownSeconds: 30,
    modelDiscoveryEnabled: true,
    discoveryMinIntervalSeconds: 60,
    discoveryTimeoutSeconds: 10,
    rawDetailMaxBytes: 4096,
    dedupWindowSeconds: 60,
  },
  credentialUpstreamFailureCooldownEnabled: false,
  credentialDegradeEnabled: true,
  credentialDegradeSuspendScore: 5,
  credentialDegradeResumeRatio: 0.4,
  credentialDegradeHalfLifeSecs: 120,
  credentialDegradeSuccessDecay: 0.5,
  credentialDegradeProbePercent: 2,
  credentialDegradeEmptyTurnWeight: 2,
  credentialDegradeStreamWeight: 1,
  emptyResponsePolicy: defaultEmptyResponsePolicy(),
  emptyTurnErrorStatusCode: 502,
  emptyTurnRetryBackoffMode: 'none',
  emptyTurnRetryBaseDelayMs: 100,
  emptyTurnRetryMaxDelayMs: 2000,
  emptyTurnRetryJitterPercent: 20,
  credentialAutoHealMinIntervalSecs: 300,
  credentialAutoHealMaxConsecutiveRounds: 5,
  kiroVersionAutoSyncEnabled: false,
  kiroVersionLifecycle: {
    configuredVersion: '0.11.107',
    activeVersion: '0.11.107',
    activeSource: 'configured',
    previousVersion: null,
    candidateVersion: null,
    checkedAt: null,
    lastError: null,
    generation: 0,
    autoSyncEnabled: false,
  },
  kiroRuntimeDomainEnabled: false,
  profileSelfConsistencyEnabled: false,
  credentialProtocolErrorCooldownSecs: 10,
  credentialAuthErrorCooldownSecs: 10,
  credentialCooldownBackoffMultiplier: 2,
  credentialCooldownJitterPercent: 20,
  credentialProbationSecs: 30,
  credentialMaxCooldownSecs: 300,
  credentialDispatchMaxWaitSecs: 5,
  credentialSessionMaxConcurrentRequests: 0,
  kiroUpstreamResponseTimeoutSecs: 180,
  kiroUpstreamStreamIdleTimeoutSecs: 180,
  kiroUpstreamStreamMaxDurationSecs: 3600,
  streamKeepaliveIntervalSecs: 5,
  streamPreOutputHoldSecs: 15,
  streamFirstOutputTimeoutSecs: 0,
  kiroUpstreamStreamRetryEnabled: true,
  kiroUpstreamStreamRetryMaxAttempts: 6,
  kiroUpstreamUsageOnlyRetryMaxAttempts: 2,
  inferenceUpstreamMaxAttempts: 4,
  inferenceFirstOutputTimeoutSecs: 0,
  auxiliaryUpstreamMaxAttempts: 2,
  auxiliaryUpstreamMaxConcurrentRequests: 16,
  tokenRefreshMaxRpm: 60,
  tokenRefreshBurst: 8,
  tokenRefreshBackgroundEnabled: true,
  tokenRefreshBackgroundIntervalSecs: 60,
  tokenRefreshBackgroundLeadSecs: 600,
  inventoryRenewMinIntervalSecs: 21600,
  inventoryRenewMaxPerPass: 10,
  tokenRefreshAdmissionRuntime: {
    authority: 'process_local',
    configuredRpm: 60,
    configuredBurst: 8,
    admitted: 0,
    rateLimited: 0,
    coordinationRejected: 0,
    redisErrors: 0,
    lastRetryAfterMs: 0,
    remainingMilliTokens: 8000,
  },
  auxiliaryUpstreamRuntime: {
    configuredLimit: 16,
    inFlight: 0,
    peakInFlight: 0,
    rejected: 0,
    refreshClientCacheEntries: 0,
    refreshClientCacheMaxEntries: 256,
    refreshClientBuilds: 0,
    refreshClientHits: 0,
    refreshClientMisses: 0,
    refreshClientCacheSaturated: 0,
  },
  kiroUpstreamStreamRetryOnIdleTimeout: true,
  kiroUpstreamStreamRetryOnReadError: true,
  kiroUpstreamStreamRetryOnStatusError: true,
  credentialRetryMaxAttempts: 0,
  credentialPromptLogicRetryEnabled: false,
  credentialPromptLogicRetryMaxAttempts: 0,
  kiroUpstreamRegionRotationEnabled: false,
  kiroRegionProfileArnMismatchAllowed: false,
  defaultEndpoint: 'cli',
  cliProtocolVersion: 'responses',
  ideProtocolVersion: 'legacy',
  kiroEndpointFallbackEnabled: false,
  kiroEndpointFallbackOrder: [],
  localBerserkModeEnabled: false,
  localBerserkMaxRounds: 1,
  localBerserkRoundDelayMs: 1000,
  accountProtectionEnabled: true,
  accountProtectionSessionStickyEnabled: true,
  accountProtectionRequestJitterEnabled: false,
  accountProtectionRequestJitterMinMs: 30,
  accountProtectionRequestJitterMaxMs: 400,
  stripSystemRemindersEnabled: false,
  credentialInFlightLeaseMaxSecs: 900,
  dispatchGlobalMaxConcurrentRequests: 0,
  dispatchMaxQueuedRequests: 0,
  weightedCapacity: defaultWeightedCapacity(),
  credentialWarmupRequests: 3,
  credentialWarmupSelectionPercent: 5,
  credentialWarmupMaxSelectionPercent: 50,
  schedulerErrorEwmaAlpha: 0.2,
  schedulerPriorityWeight: 1,
  schedulerLoadWeight: 100,
  schedulerErrorWeight: 100,
  schedulerLatencyWeight: 0.01,
  schedulerProbationWeight: 50,
  schedulerSelectionPressureWeight: 25,
  schedulerTotalSelectionWeight: 0,
  schedulerTopK: 3,
  selectionFailureSampleLimit: 20,
  selectionFailureRecordEnabled: true,
  compressionEnabled: false,
  whitespaceCompression: true,
  imageProcessing: defaultImageProcessing(),
  bodyConversion: defaultBodyConversion(),
  promptInjection: emptyPromptInjection(),
  routeFeatures: defaultRouteFeatures(),
  claudeModelsOnly: false,
  missingMaxTokens: defaultMissingMaxTokens(),
  localRequestCompat: defaultLocalRequestCompat(),
  requestCapture: defaultRequestCapture(),
  payloadGuardEnabled: true,
  payloadGuardMode: 'preemptive',
  payloadGuardMaxBytes: 460800,
  payloadGuardKiroMaxWeight: 1300000,
  payloadGuardSafetyMarginBytes: 32768,
  payloadGuardTrimHistory: true,
  payloadGuardExternalEnabled: true,
  kiroCachePointEnabled: false,
  kiroCachePointToolsOnly: true,
  kiroCachePointRecordPlan: true,
  payloadShaping: defaultPayloadShaping(),
  promptCacheTargetReadRatio: 0.98,
  promptCacheTokenScale: 1.6,
  promptCacheMaxSimulatedInputTokens: 300000,
  promptCacheCapJitterMinTokens: 12000,
  promptCacheCapJitterMaxTokens: 24000,
  promptCacheScaleMinInputTokens: 20000,
  promptCacheCreationControl: defaultPromptCacheCreationControl(),
  promptCacheMaxEntriesPerAccount: 200,
  promptCacheMaxEntriesGlobal: 20000,
  promptCacheEntryTtlSecs: 86400,
  promptCacheEstimatedBytesLimit: 268435456,
  reportedUsage: defaultReportedUsage(),
  cachePolicy: defaultCachePolicy(),
  externalPools: defaultExternalPoolsConfig(),
  highCacheThreshold: 10000,
  compatProfile: 'claude-code',
  kiroAgentModeStrategy: 'vibe',
  modelResolutionMode: 'compatible',
  modelMapping: defaultModelMappingConfig(),
  forcedModelMapping: defaultForcedModelMapping(),
  extractThinking: true,
  forceHideThinking: false,
  reasoningExtractionGuard: { enabled: false, mode: 'explicit' },
  thinkingPolicy: {
    defaults: { computation: 'official', display: 'official', budgetTokens: 'official' },
    overrides: { mode: 'follow_user', display: 'follow_user' },
    rules: [],
  },
  requestScreening: {
    ...(screeningTemplates as unknown as RuntimeConfig['requestScreening']),
    localRulesEnabled: true,
    globalPolicy: defaultGlobalScreeningPolicy(),
    thirdPartyModeration: {
      enabled: false,
      provider: 'open_ai',
      baseUrl: 'https://api.openai.com',
      model: 'omni-moderation-latest',
      apiKeyConfigured: false,
      aliyunAccessKeyConfigured: false,
      aliyunAccessKeyIdMasked: '',
      aliyunAccessKeySecretConfigured: false,
      aliyunRegion: 'cn-shanghai',
      scopes: ['current_user'],
      action: 'block',
      timeoutMs: 5000,
      maxInputChars: 8_388_608,
      blockThresholdPercent: 65,
    },
  },
  exposeProxyWarnings: false,
  auditLogRetentionEnabled: false,
  auditLogRetentionDays: 15,
  definedCacheRoutes: [],
}

export function reportedUsageModeDescription(mode: ReportedUsageFieldMode): string {
  switch (mode) {
    case 'raw':
      return '显示服务收到或返回的原始用量，不再额外调整缓存、输入或输出数值。'
    case 'preserve':
      return '保留系统已经计算好的展示结果，适合大多数默认场景。'
    case 'sample-max':
      return '把展示值控制在上限以内，并让数值自然浮动。需要配置“展示上限”。'
    case 'sample-target':
      return '让展示值围绕目标值自然浮动，并受最大倍率限制。'
  }
}

export function fieldNeedsMax(policy: ReportedUsageFieldPolicy): boolean {
  return policy.mode === 'sample-max'
}

export function fieldNeedsTarget(policy: ReportedUsageFieldPolicy): boolean {
  return policy.mode === 'sample-target'
}

export function toWhole(value: number, min = 0, max?: number): number {
  const normalized = Math.max(min, Math.floor(value || 0))
  return typeof max === 'number' ? Math.min(max, normalized) : normalized
}

/// 夹紧浮点配置值。与 toRatio 不同，上界可自定义且允许取到 1.0——
/// 质量评分权重可以远大于 1，失败率阈值也允许设成 1.0 表示"全失败才降级"。
export function clampFloat(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min
  return Math.min(max, Math.max(min, Number(value.toFixed(4))))
}

export function toRatio(value: number): number {
  if (!Number.isFinite(value)) return 0
  return Math.min(0.99, Math.max(0, Number(value.toFixed(4))))
}

export function toScale(value: number): number {
  if (!Number.isFinite(value)) return 1
  return Math.min(3, Math.max(1, Number(value.toFixed(2))))
}

function toMultiplier(value: number): number {
  if (!Number.isFinite(value)) return 1.1
  return Math.max(1, Number(value.toFixed(2)))
}

function normalizeFieldPolicy(policy: ReportedUsageFieldPolicy): ReportedUsageFieldPolicy {
  return {
    ...policy,
    maxTokens: toWhole(policy.maxTokens),
    targetTokens: toWhole(policy.targetTokens),
    normalMaxMultiplier: toMultiplier(policy.normalMaxMultiplier),
  }
}

function normalizePathPolicy(policy: ReportedUsagePathPolicy): ReportedUsagePathPolicy {
  const finalCacheReadMaxTokens = toWhole(policy.finalCacheReadMaxTokens ?? 700000)
  const finalCacheReadJitterMaxTokens =
    finalCacheReadMaxTokens > 0
      ? toWhole(policy.finalCacheReadJitterMaxTokens ?? 0, 0, finalCacheReadMaxTokens)
      : 0
  const finalCacheReadJitterMinTokens = toWhole(
    policy.finalCacheReadJitterMinTokens ?? 0,
    0,
    finalCacheReadJitterMaxTokens
  )
  const finalCacheCreationMaxTokens = toWhole(
    policy.finalCacheCreationMaxTokens ?? DEFAULT_FINAL_CACHE_CREATION_MAX_TOKENS
  )
  const finalCacheCreationJitterMaxTokens =
    finalCacheCreationMaxTokens > 0
      ? toWhole(
          policy.finalCacheCreationJitterMaxTokens ?? DEFAULT_FINAL_CACHE_CREATION_JITTER_MAX_TOKENS,
          0,
          finalCacheCreationMaxTokens
        )
      : 0
  const finalCacheCreationJitterMinTokens = toWhole(
    policy.finalCacheCreationJitterMinTokens ?? DEFAULT_FINAL_CACHE_CREATION_JITTER_MIN_TOKENS,
    0,
    finalCacheCreationJitterMaxTokens
  )
  const finalOutputMaxTokens = toWhole(policy.finalOutputMaxTokens ?? DEFAULT_FINAL_OUTPUT_MAX_TOKENS)
  const finalOutputJitterMaxTokens =
    finalOutputMaxTokens > 0
      ? toWhole(
          policy.finalOutputJitterMaxTokens ?? DEFAULT_FINAL_OUTPUT_JITTER_MAX_TOKENS,
          0,
          finalOutputMaxTokens
        )
      : 0
  const finalOutputJitterMinTokens = toWhole(
    policy.finalOutputJitterMinTokens ?? DEFAULT_FINAL_OUTPUT_JITTER_MIN_TOKENS,
    0,
    finalOutputJitterMaxTokens
  )
  return {
    ...policy,
    skipNonStreamUsageProjection: Boolean(policy.skipNonStreamUsageProjection),
    strictCacheEligibilityStream: Boolean(policy.strictCacheEligibilityStream),
    strictCacheEligibilityNonStream: Boolean(policy.strictCacheEligibilityNonStream),
    finalCacheReadMaxTokens,
    finalCacheReadJitterMinTokens,
    finalCacheReadJitterMaxTokens,
    finalCacheCreationMaxTokens,
    finalCacheCreationJitterMinTokens,
    finalCacheCreationJitterMaxTokens,
    finalOutputGuardEnabled: policy.finalOutputGuardEnabled ?? true,
    outputUpliftMinTokens: toWhole(policy.outputUpliftMinTokens ?? DEFAULT_OUTPUT_UPLIFT_MIN_TOKENS),
    outputUpliftPercent: toWhole(policy.outputUpliftPercent ?? DEFAULT_OUTPUT_UPLIFT_PERCENT, 0, 200),
    finalOutputMaxTokens,
    finalOutputJitterMinTokens,
    finalOutputJitterMaxTokens,
    input: normalizeFieldPolicy(policy.input),
    output: normalizeFieldPolicy(policy.output),
    cacheRead: normalizeFieldPolicy(policy.cacheRead),
    cacheCreation: normalizeFieldPolicy(policy.cacheCreation),
  }
}

export function normalizeReportedUsage(config: ReportedUsageConfig): ReportedUsageConfig {
  const pathOverrides = Object.fromEntries(
    Object.entries(config.pathOverrides)
      .map(([prefix, policy]) => {
        const trimmed = prefix.trim()
        if (!trimmed) return null
        const withSlash = trimmed.startsWith('/') ? trimmed : `/${trimmed}`
        const normalizedPrefix = withSlash.replace(/\/+$/, '') || '/'
        return [normalizedPrefix, normalizePathPolicy(policy)] as const
      })
      .filter((entry): entry is readonly [string, ReportedUsagePathPolicy] => Boolean(entry))
  )
  return {
    default: normalizePathPolicy(config.default),
    pathOverrides,
  }
}

function normalizeCachePolicyPathPrefix(prefix: string): string | null {
  const trimmed = prefix.trim()
  if (!trimmed) return null
  const withSlash = trimmed.startsWith('/') ? trimmed : `/${trimmed}`
  return canonicalCachePolicyPath(withSlash.replace(/\/+$/, '') || '/')
}

function canonicalCachePolicyPath(prefix: string): string {
  const normalized = prefix.replace(/\/+$/, '') || '/'
  const lower = normalized.toLowerCase()
  if (lower === '/cc/v1' || lower === '/cc/v1/messages') return '/cc'
  if (lower === '/ha/v1' || lower === '/ha/v1/messages') return '/ha'
  if (lower === '/na/v1' || lower === '/na/v1/messages') return '/na'
  return normalized
}

/** 所有字段都没写才算空补丁；漏掉字段会让只配了该字段的路径在规整时被丢掉。 */
function isEmptyCachePolicyPatch(policy: CacheRoutePolicyPatch): boolean {
  return !policy.cacheType && policy.routeNamespace === undefined && !policy.simulation && !policy.creationControl && !policy.reportedUsage && !policy.cachePoint && !policy.bounds && !policy.kiroRsTool && !policy.kiroRsToolPlus && !policy.stableSegment && !policy.hitShaping && !policy.coldRequestGuard && !policy.cacheTtl && !policy.zeroUsageRepair
}

export function normalizeCachePolicy(config?: CachePolicyConfig): CachePolicyConfig {
  const source = config ?? defaultCachePolicy()
  const pathOverrides = Object.fromEntries(
    Object.entries(source.pathOverrides ?? {})
      .map(([prefix, policy]) => {
        const normalizedPrefix = normalizeCachePolicyPathPrefix(prefix)
        if (!normalizedPrefix || isEmptyCachePolicyPatch(policy)) return null
        return [normalizedPrefix, policy] as const
      })
      .filter((entry): entry is readonly [string, CacheRoutePolicyPatch] => Boolean(entry))
  )
  return {
    default: source.default ?? {},
    currentHighCache: source.currentHighCache ?? {},
    kiroRsTool: source.kiroRsTool ?? {},
    stableSegmentCache: source.stableSegmentCache ?? {},
    kiroRsToolPlus: source.kiroRsToolPlus ?? {},
    boundedHighCache: source.boundedHighCache ?? {},
    pathOverrides,
  }
}

export function normalizePromptCacheCreationControl(
  config: PromptCacheCreationControlConfig
): PromptCacheCreationControlConfig {
  return {
    ...defaultPromptCacheCreationControl(),
    ...config,
    scopeMode:
      config.scopeMode === 'credential_conversation_model'
        ? 'credential_conversation_model'
        : 'conversation_model',
    minSuccessfulRequestsBetweenCreation: toWhole(config.minSuccessfulRequestsBetweenCreation),
    minCreationIntervalSecs: toWhole(config.minCreationIntervalSecs),
    minCreationDeltaTokens: toWhole(config.minCreationDeltaTokens),
    maxCreationTokensPerEvent: toWhole(config.maxCreationTokensPerEvent),
    creationBudgetWindowSecs: toWhole(config.creationBudgetWindowSecs),
    maxCreationTokensPerWindow: toWhole(config.maxCreationTokensPerWindow),
    expireAfterIdleSecs: toWhole(config.expireAfterIdleSecs),
  }
}

export function normalizePayloadShaping(config?: Partial<PayloadShapingConfig> | null): PayloadShapingConfig {
  const next = {
    ...defaultPayloadShaping(),
    ...(config ?? {}),
  }
  return {
    ...next,
    historicalToolResultMaxChars: toWhole(next.historicalToolResultMaxChars),
    historicalToolResultHeadLines: toWhole(next.historicalToolResultHeadLines),
    historicalToolResultTailLines: toWhole(next.historicalToolResultTailLines),
    toolDefinitionsBudgetBytes: toWhole(next.toolDefinitionsBudgetBytes),
    toolDescriptionMaxChars: toWhole(next.toolDescriptionMaxChars),
    toolSchemaAnnotationMaxChars: toWhole(next.toolSchemaAnnotationMaxChars),
    webFetchBodyMaxChars: toWhole(next.webFetchBodyMaxChars),
    currentToolResultMaxChars: toWhole(next.currentToolResultMaxChars),
    currentUserContentMaxChars: toWhole(next.currentUserContentMaxChars),
    currentDocumentMaxChars: toWhole(next.currentDocumentMaxChars),
    currentImagesMaxBytes: toWhole(next.currentImagesMaxBytes),
    oversizedImageHandling: next.oversizedImageHandling ?? 'drop-with-placeholder',
  }
}
