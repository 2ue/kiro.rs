import { api } from '@/api/http'
export { validateAdminApiKey } from '@/api/http'
import type {
  PublicPoolConfig,
  AddCredentialRequest,
  AddCredentialResponse,
  BatchCreateKiroApiKeysRequest,
  BatchCreateKiroApiKeysResponse,
  BalanceResponse,
  BatchUpdateCredentialsRequest,
  BatchDeleteCredentialsRequest,
  BatchUpdateCredentialsResponse,
  BulkCredentialActionResponse,
  CredentialAccountInfoListResponse,
  CredentialCreditSummaryResponse,
  CredentialDiagnosticsResponse,
  CredentialInfoRefreshResponse,
  CredentialExportFormat,
  CredentialExportScope,
  CredentialListItem,
  CredentialListResponse,
  CredentialProfileSnapshot,
  CredentialRuntimeResponse,
  CredentialSummaryResponse,
  CredentialFacetsResponse,
  CredentialStatusItem,
  CredentialUsageSummaryResponse,
  CredentialsPageQuery,
  CredentialsPageResponse,
  CredentialsStatusResponse,
  CreateKiroApiKeyItem,
  CreateKiroApiKeyRequest,
  CreateProxyResourceRequest,
  BatchProxyResourceImportRequest,
  BatchProxyResourceImportResponse,
  AccessKeysResponse,
  RuntimeConfig,
  KiroVersionLifecycleSnapshot,
  SetCredentialConcurrencyRequest,
  SetCredentialRateLimitAutoDisableRequest,
  SetCredentialRpmRequest,
  SetCredentialRegionsRequest,
  SetSupportedModelsRequest,
  SetDisabledRequest,
  SetCredentialProxyRequest,
  SetPriorityRequest,
  SetCredentialFastRequest,
  SetCredentialVmEnabledRequest,
  SetCredentialVmEnabledResponse,
  SetCredentialRoutePolicyRequest,
  SetWarmupRequest,
  SuccessResponse,
  SupportedModelsResponse,
  ScoreProfileApplyResponse,
  ScoreProfileResponse,
  ScoreProfileRestoreResponse,
  SystemVersionResponse,
  TestCredentialRequest,
  TestCredentialResponse,
  DiscoverExternalPoolSupportedModelsRequest,
  ProxyResource,
  ProxyResourceTestRequest,
  ProxyResourceTestResponse,
  ProxyResourceBatchTestResponse,
  ProxyResourcesResponse,
  UpdateAdminApiKeyRequest,
  CreateRequestApiKeyRequest,
  UpdateRequestApiKeyRequest,
  UpdateProxyResourceRequest,
  UpdateRuntimeConfigRequest,
  LoadBalancingMode,
  CreateExternalPoolRequest,
  ExternalPool,
  ExternalPoolsListResponse,
  RouteScenario,
  RouteScenarioApplyResponse,
  RouteScenarioContent,
  RouteScenarioItemKey,
  RouteScenarioListResponse,
  RouteScenarioOptions,
  RouteScenarioPreview,
  SaveRouteScenarioRequest,
  ExternalPoolsStatusResponse,
  ExternalPoolTestRequest,
  ExternalPoolTestResponse,
  UpdateExternalPoolRequest,
  KeyLimitPeriod,
  PromptInjectionCatalog,
  PromptInjectionPreviewRequest,
  PromptInjectionPreviewResponse,
  RequestKeyUsageLimitsResponse,
  ProfileArnSyncMode,
  ProfileArnSyncResponse,
} from '@/types/api'

const CREDENTIALS_LIST_PAGE_LIMIT = 500

function credentialListItemToStatus(item: CredentialListItem): CredentialStatusItem {
  return {
    ...item,
    failureCount: 0,
    isCurrent: false,
    expiresAt: null,
    accountInfo: undefined,
    successCount: 0,
    lastUsedAt: null,
    refreshFailureCount: 0,
    cooledDown: false,
    cooldownRemainingSecs: 0,
    cooldowns: [],
    rateLimited: false,
    rateLimitRemainingSecs: 0,
    inFlightRequests: 0,
    oldestInFlightAgeSecs: 0,
    newestInFlightIdleSecs: 0,
    maxConcurrentRequests: item.maxConcurrentRequests,
    inFlightLeaseMaxSecs: 0,
    warmupRemaining: item.warmupRemaining ?? 0,
    transientFailureStreak: 0,
    recentErrorRate: 0,
    latencyEwmaMs: null,
    inProbation: false,
    probationRemainingSecs: 0,
    schedulerSelectionCount: 0,
    recentSchedulerSelectionCount10s: 0,
    recentSchedulerSelectionCount60s: 0,
    recentSchedulerSelectionCount5m: 0,
    schedulerSelectionPressure: 0,
    schedulerScore: 0,
    estimatedCostUsd: 0,
    originalCostUsd: 0,
    kiroMeteringUsage: 0,
    pricedRequests: 0,
    unpricedRequests: 0,
  }
}

export async function getCredentials(): Promise<CredentialsStatusResponse> {
  const first = await getCredentialList({ page: 1, limit: CREDENTIALS_LIST_PAGE_LIMIT })
  const items = [...first.items]
  for (let page = 2; page <= first.totalPages; page += 1) {
    const next = await getCredentialList({ page, limit: CREDENTIALS_LIST_PAGE_LIMIT })
    items.push(...next.items)
  }

  return {
    total: first.total,
    available: first.available,
    currentId: 0,
    globalInFlightRequests: 0,
    queuedRequests: 0,
    globalMaxConcurrentRequests: 0,
    maxQueuedRequests: 0,
    credentials: items.map(credentialListItemToStatus),
  }
}

export async function getCredentialsPage(query: CredentialsPageQuery): Promise<CredentialsPageResponse> {
  const { data } = await api.get<CredentialsPageResponse>('/credentials-paged', { params: query })
  return data
}

/**
 * Every account matching a server-side filter, page by page. Pages that only need some accounts
 * (those bound to one proxy, the disabled ones) use this instead of downloading the whole pool.
 */
export async function getCredentialsMatching(
  filter: Omit<CredentialsPageQuery, 'page' | 'limit'>,
): Promise<CredentialStatusItem[]> {
  const items: CredentialListItem[] = []
  for (let page = 1; ; page += 1) {
    const result = await getCredentialList({ ...filter, page, limit: CREDENTIALS_LIST_PAGE_LIMIT })
    items.push(...result.items)
    if (page >= result.totalPages) break
  }
  return items.map(credentialListItemToStatus)
}

export async function getCredentialList(query: CredentialsPageQuery): Promise<CredentialListResponse> {
  const { data } = await api.get<CredentialListResponse>('/credentials/list', { params: query })
  return data
}

export async function getCredentialFacets(query: CredentialsPageQuery): Promise<CredentialFacetsResponse> {
  const { data } = await api.get<CredentialFacetsResponse>('/credentials/facets', { params: query })
  return data
}

export async function getCredentialSummary(): Promise<CredentialSummaryResponse> {
  const { data } = await api.get<CredentialSummaryResponse>('/credentials/summary')
  return data
}

export async function getCredentialRuntime(ids: number[]): Promise<CredentialRuntimeResponse> {
  const { data } = await api.get<CredentialRuntimeResponse>('/credentials/runtime', {
    params: { ids: ids.join(',') },
  })
  return data
}

export async function getCredentialDiagnostics(
  id: number,
  page = 1,
  limit = 20,
): Promise<CredentialDiagnosticsResponse> {
  const { data } = await api.get<CredentialDiagnosticsResponse>(`/credentials/${id}/diagnostics`, {
    params: { page, limit },
  })
  return data
}

export async function getCredentialProfileSnapshot(id: number): Promise<CredentialProfileSnapshot> {
  const { data } = await api.get<CredentialProfileSnapshot>(`/credentials/${id}/profile-snapshot`)
  return data
}

export async function getCredentialAccountInfo(ids: number[]): Promise<CredentialAccountInfoListResponse> {
  const { data } = await api.get<CredentialAccountInfoListResponse>('/credentials/account-info', {
    params: { ids: ids.join(',') },
  })
  return data
}

export async function getCredentialUsageSummary(ids: number[]): Promise<CredentialUsageSummaryResponse> {
  const { data } = await api.get<CredentialUsageSummaryResponse>('/credentials/usage-summary', {
    params: { ids: ids.join(',') },
  })
  return data
}

export async function setCredentialDisabled(id: number, disabled: boolean): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/disabled`, { disabled } as SetDisabledRequest)
  return data
}

export async function setCredentialPriority(id: number, priority: number): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/priority`, { priority } as SetPriorityRequest)
  return data
}

export async function setCredentialFast(id: number, fast: number): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/fast`, { fast } as SetCredentialFastRequest)
  return data
}

export async function setCredentialVmEnabled(id: number, enabled: boolean): Promise<SetCredentialVmEnabledResponse> {
  const { data } = await api.post<SetCredentialVmEnabledResponse>(
    `/credentials/${id}/vm-enabled`,
    { enabled } as SetCredentialVmEnabledRequest,
  )
  return data
}

export async function setCredentialRoutePolicy(id: number, req: SetCredentialRoutePolicyRequest): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/route-policy`, req)
  return data
}

export async function setCredentialConcurrency(id: number, req: SetCredentialConcurrencyRequest): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/concurrency`, req)
  return data
}

export async function setCredentialRpm(id: number, req: SetCredentialRpmRequest): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/rpm`, req)
  return data
}

export async function setCredentialRateLimitAutoDisable(id: number, req: SetCredentialRateLimitAutoDisableRequest): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/rate-limit-auto-disable`, req)
  return data
}

export async function setCredentialRegions(id: number, req: SetCredentialRegionsRequest): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/regions`, req)
  return data
}

export async function setCredentialSupportedModels(id: number, req: SetSupportedModelsRequest): Promise<SupportedModelsResponse> {
  const { data } = await api.post<SupportedModelsResponse>(`/credentials/${id}/supported-models`, req)
  return data
}

export async function syncCredentialSupportedModels(id: number): Promise<SupportedModelsResponse> {
  const { data } = await api.post<SupportedModelsResponse>(`/credentials/${id}/supported-models/sync`)
  return data
}

export async function discoverCredentialSupportedModels(id: number): Promise<SupportedModelsResponse> {
  const { data } = await api.post<SupportedModelsResponse>(`/credentials/${id}/supported-models/discover`)
  return data
}

export async function batchUpdateCredentials(req: BatchUpdateCredentialsRequest): Promise<BatchUpdateCredentialsResponse> {
  const { data } = await api.post<BatchUpdateCredentialsResponse>('/credentials/batch-update', req)
  return data
}

export async function setCredentialWarmup(id: number, warmupRemaining: number): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/warmup`, { warmupRemaining } as SetWarmupRequest)
  return data
}

export async function clearCredentialInFlight(id: number, minIdleSecs?: number): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/in-flight/clear`, { minIdleSecs })
  return data
}

export async function resetCredentialFailure(id: number): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/reset`)
  return data
}

export async function forceRefreshToken(id: number): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/refresh`)
  return data
}

export async function getCredentialBalance(id: number): Promise<BalanceResponse> {
  const { data } = await api.get<BalanceResponse>(`/credentials/${id}/balance`)
  return data
}

export async function getCredentialInfo(id: number, force = true): Promise<BalanceResponse> {
  const { data } = await api.get<BalanceResponse>(`/credentials/${id}/info`, { params: { force } })
  return data
}

export async function setCredentialOverage(id: number, enabled: boolean): Promise<BalanceResponse> {
  const { data } = await api.post<BalanceResponse>(`/credentials/${id}/overage`, { enabled })
  return data
}

export async function getCredentialCreditSummary(): Promise<CredentialCreditSummaryResponse> {
  const { data } = await api.get<CredentialCreditSummaryResponse>('/credentials/credit-summary')
  return data
}

export async function refreshCredentialInfo(ids: number[], force = true): Promise<CredentialInfoRefreshResponse> {
  const { data } = await api.post<CredentialInfoRefreshResponse>('/credentials/info/refresh', { ids, force })
  return data
}

export async function syncCredentialsProfileArn(ids: number[], mode: ProfileArnSyncMode): Promise<ProfileArnSyncResponse> {
  const { data } = await api.post<ProfileArnSyncResponse>('/credentials/profile-arn/sync', { ids, mode })
  return data
}

export async function testCredential(id: number, req: TestCredentialRequest): Promise<TestCredentialResponse> {
  const { data } = await api.post<TestCredentialResponse>(`/credentials/${id}/test`, req)
  return data
}

export async function setCredentialProxy(id: number, req: SetCredentialProxyRequest): Promise<SuccessResponse> {
  const { data } = await api.post<SuccessResponse>(`/credentials/${id}/proxy`, req)
  return data
}

export async function addCredential(req: AddCredentialRequest): Promise<AddCredentialResponse> {
  const { data } = await api.post<AddCredentialResponse>('/credentials', req)
  return data
}

export async function createKiroApiKey(req: CreateKiroApiKeyRequest): Promise<CreateKiroApiKeyItem> {
  const { data } = await api.post<CreateKiroApiKeyItem>('/credentials/kiro-api-key', req)
  return data
}

export async function batchCreateKiroApiKeys(
  req: BatchCreateKiroApiKeysRequest = {},
): Promise<BatchCreateKiroApiKeysResponse> {
  const { data } = await api.post<BatchCreateKiroApiKeysResponse>('/credentials/kiro-api-keys/batch', req)
  return data
}

export async function deleteCredential(id: number): Promise<SuccessResponse> {
  const { data } = await api.delete<SuccessResponse>(`/credentials/${id}`)
  return data
}

export async function deleteDisabledCredentials(): Promise<BulkCredentialActionResponse> {
  const { data } = await api.delete<BulkCredentialActionResponse>('/credentials/disabled')
  return data
}

export async function batchDeleteCredentials(req: BatchDeleteCredentialsRequest): Promise<BulkCredentialActionResponse> {
  const { data } = await api.post<BulkCredentialActionResponse>('/credentials/batch-delete', req)
  return data
}

export async function getProxyResources(): Promise<ProxyResourcesResponse> {
  const { data } = await api.get<ProxyResourcesResponse>('/proxy-resources')
  return data
}

export async function testProxyResourceConfig(req: ProxyResourceTestRequest): Promise<ProxyResourceTestResponse> {
  const { data } = await api.post<ProxyResourceTestResponse>('/proxy-resources/test', req)
  return data
}

export async function testProxyResource(id: number, req: ProxyResourceTestRequest = {}): Promise<ProxyResourceTestResponse> {
  const { data } = await api.post<ProxyResourceTestResponse>(`/proxy-resources/${id}/test`, req)
  return data
}

export async function testAllProxyResources(req: ProxyResourceTestRequest = {}): Promise<ProxyResourceBatchTestResponse> {
  const { data } = await api.post<ProxyResourceBatchTestResponse>('/proxy-resources/test-all', req)
  return data
}

export async function createProxyResource(req: CreateProxyResourceRequest): Promise<ProxyResource> {
  const { data } = await api.post<ProxyResource>('/proxy-resources', req)
  return data
}

export async function importProxyResources(
  req: BatchProxyResourceImportRequest,
): Promise<BatchProxyResourceImportResponse> {
  const { data } = await api.post<BatchProxyResourceImportResponse>('/proxy-resources/import', req)
  return data
}

export async function updateProxyResource(id: number, req: UpdateProxyResourceRequest): Promise<ProxyResource> {
  const { data } = await api.put<ProxyResource>(`/proxy-resources/${id}`, req)
  return data
}

export async function deleteProxyResource(id: number): Promise<SuccessResponse> {
  const { data } = await api.delete<SuccessResponse>(`/proxy-resources/${id}`)
  return data
}

export async function getLoadBalancingMode(): Promise<{ mode: LoadBalancingMode }> {
  const { data } = await api.get<{ mode: LoadBalancingMode }>('/config/load-balancing')
  return data
}

export async function setLoadBalancingMode(mode: LoadBalancingMode): Promise<{ mode: LoadBalancingMode }> {
  const { data } = await api.put<{ mode: LoadBalancingMode }>('/config/load-balancing', { mode })
  return data
}

export async function getRuntimeConfig(): Promise<RuntimeConfig> {
  const { data } = await api.get<RuntimeConfig>('/config/runtime')
  return data
}

export async function getScoreProfile(): Promise<ScoreProfileResponse> {
  const { data } = await api.get<ScoreProfileResponse>('/score-profile')
  return data
}

export async function applyScoreProfile(label?: string): Promise<ScoreProfileApplyResponse> {
  const { data } = await api.post<ScoreProfileApplyResponse>('/score-profile/apply', label ? { label } : {})
  return data
}

export async function restoreScoreProfile(id: string): Promise<ScoreProfileRestoreResponse> {
  const { data } = await api.post<ScoreProfileRestoreResponse>('/score-profile/restore', { id })
  return data
}

export async function getSystemVersion(): Promise<SystemVersionResponse> {
  const { data } = await api.get<SystemVersionResponse>('/system/version')
  return data
}

export async function getPublicPoolConfig(): Promise<PublicPoolConfig> {
  const { data } = await api.get<PublicPoolConfig>('/public-pool')
  return data
}

export async function setPublicPoolConfig(config: PublicPoolConfig): Promise<PublicPoolConfig> {
  const { data } = await api.put<PublicPoolConfig>('/public-pool', config)
  return data
}

export async function getPromptInjectionCatalog(): Promise<PromptInjectionCatalog> {
  const { data } = await api.get<PromptInjectionCatalog>('/prompt-injection/catalog')
  return data
}

export async function previewPromptInjection(
  req: PromptInjectionPreviewRequest,
): Promise<PromptInjectionPreviewResponse> {
  const { data } = await api.post<PromptInjectionPreviewResponse>('/prompt-injection/preview', req)
  return data
}

export async function updateRuntimeConfig(req: UpdateRuntimeConfigRequest): Promise<RuntimeConfig> {
  const { requestScreening: _screening, reasoningExtractionGuard: _guard, screeningRevision: _revision, ...settings } = req
  const { data } = await api.put<RuntimeConfig>('/config/runtime', settings)
  return data
}

export async function updateScreeningSettings(req: UpdateRuntimeConfigRequest): Promise<RuntimeConfig> {
  const { requestScreening, reasoningExtractionGuard, screeningRevision } = req
  const { data } = await api.patch<RuntimeConfig>('/config/request-screening', {
    requestScreening, reasoningExtractionGuard, screeningRevision,
  })
  return data
}

export async function checkKiroClientVersion(): Promise<KiroVersionLifecycleSnapshot> {
  const { data } = await api.post<KiroVersionLifecycleSnapshot>('/config/kiro-version/check')
  return data
}

export async function applyKiroClientVersion(version?: string): Promise<KiroVersionLifecycleSnapshot> {
  const { data } = await api.post<KiroVersionLifecycleSnapshot>('/config/kiro-version/apply', version ? { version } : {})
  return data
}

export async function pinKiroClientVersion(version: string): Promise<KiroVersionLifecycleSnapshot> {
  const { data } = await api.post<KiroVersionLifecycleSnapshot>('/config/kiro-version/pin', { version })
  return data
}

export async function rollbackKiroClientVersion(): Promise<KiroVersionLifecycleSnapshot> {
  const { data } = await api.post<KiroVersionLifecycleSnapshot>('/config/kiro-version/rollback')
  return data
}

export async function getAccessKeys(): Promise<AccessKeysResponse> {
  const { data } = await api.get<AccessKeysResponse>('/security/keys')
  return data
}

export async function updateAdminApiKey(req: UpdateAdminApiKeyRequest): Promise<AccessKeysResponse> {
  const { data } = await api.put<AccessKeysResponse>('/security/admin-key', req)
  return data
}

export async function createRequestApiKey(req: CreateRequestApiKeyRequest = {}): Promise<AccessKeysResponse> {
  const { data } = await api.post<AccessKeysResponse>('/security/request-keys', req)
  return data
}

export async function updateRequestApiKey(id: string, req: UpdateRequestApiKeyRequest): Promise<AccessKeysResponse> {
  const { data } = await api.put<AccessKeysResponse>(`/security/request-keys/${id}`, req)
  return data
}

export async function getRequestKeyUsageLimits(): Promise<RequestKeyUsageLimitsResponse> {
  const { data } = await api.get<RequestKeyUsageLimitsResponse>('/security/request-keys/usage-limits')
  return data
}

export async function resetRequestKeyUsage(id: string, period: KeyLimitPeriod): Promise<void> {
  await api.post(`/security/request-keys/${id}/usage-limits/reset`, { period })
}

export async function deleteRequestApiKey(id: string): Promise<AccessKeysResponse> {
  const { data } = await api.delete<AccessKeysResponse>(`/security/request-keys/${id}`)
  return data
}

export async function getExternalPools(): Promise<ExternalPoolsListResponse> {
  const { data } = await api.get<ExternalPoolsListResponse>('/external-pools')
  return data
}

export async function getExternalPoolsStatus(): Promise<ExternalPoolsStatusResponse> {
  const { data } = await api.get<ExternalPoolsStatusResponse>('/external-pools/status')
  return data
}

export async function createExternalPool(req: CreateExternalPoolRequest): Promise<ExternalPool> {
  const { data } = await api.post<ExternalPool>('/external-pools', req)
  return data
}

export async function updateExternalPool(id: number, req: UpdateExternalPoolRequest): Promise<ExternalPool> {
  const { data } = await api.put<ExternalPool>(`/external-pools/${id}`, req)
  return data
}

/** 复制外部账号：后端带上 Key 和全部配置新建一个停用的副本，返回新账号（Key 已脱敏）。 */
export async function copyExternalPool(id: number, name?: string): Promise<ExternalPool> {
  const { data } = await api.post<ExternalPool>(`/external-pools/${id}/copy`, name ? { name } : {})
  return data
}

export async function deleteExternalPool(id: number): Promise<SuccessResponse> {
  const { data } = await api.delete<SuccessResponse>(`/external-pools/${id}`)
  return data
}

export async function setExternalPoolEnabled(id: number, enabled: boolean): Promise<ExternalPool> {
  const { data } = await api.post<ExternalPool>(`/external-pools/${id}/enabled`, { enabled })
  return data
}

export async function clearExternalPoolAutoDisabled(id: number): Promise<ExternalPool> {
  const { data } = await api.post<ExternalPool>(`/external-pools/${id}/auto-disabled/clear`)
  return data
}

export async function clearExternalPoolCooldown(id: number): Promise<ExternalPool> {
  const { data } = await api.post<ExternalPool>(`/external-pools/${id}/cooldown/clear`)
  return data
}

export async function setExternalPoolSupportedModels(id: number, req: SetSupportedModelsRequest): Promise<SupportedModelsResponse> {
  const { data } = await api.post<SupportedModelsResponse>(`/external-pools/${id}/supported-models`, req)
  return data
}

export async function syncExternalPoolSupportedModels(
  id: number,
  req: DiscoverExternalPoolSupportedModelsRequest = {}
): Promise<SupportedModelsResponse> {
  const { data } = await api.post<SupportedModelsResponse>(`/external-pools/${id}/supported-models/sync`, req)
  return data
}

export async function discoverExternalPoolSupportedModels(
  req: DiscoverExternalPoolSupportedModelsRequest
): Promise<SupportedModelsResponse> {
  const { data } = await api.post<SupportedModelsResponse>('/external-pools/supported-models/discover', req)
  return data
}

export async function discoverStoredExternalPoolSupportedModels(
  id: number,
  req: DiscoverExternalPoolSupportedModelsRequest = {}
): Promise<SupportedModelsResponse> {
  const { data } = await api.post<SupportedModelsResponse>(`/external-pools/${id}/supported-models/discover`, req)
  return data
}

export async function testExternalPool(id: number, req?: ExternalPoolTestRequest): Promise<ExternalPoolTestResponse> {
  const { data } = await api.post<ExternalPoolTestResponse>(`/external-pools/${id}/test`, req)
  return data
}

/** 导出凭据。`count` 是后端实际写入文件的账号数（运行状态随时变化，可能与页面上的数字不同）。 */
export async function exportCredentials(
  format: CredentialExportFormat,
  scope: CredentialExportScope,
): Promise<{ blob: Blob; count: number | null }> {
  const params = 'ids' in scope
    ? { format, ids: scope.ids.join(',') }
    : { format, ...scope.filter }
  try {
    const { data, headers } = await api.get<Blob>('/credentials/export', { params, responseType: 'blob' })
    const count = Number(headers['x-credential-count'])
    return { blob: data, count: Number.isFinite(count) ? count : null }
  } catch (error) {
    // With responseType 'blob' the JSON error body arrives as a Blob; decode it so the
    // backend's message (e.g. no account matches the filter) reaches the toast.
    const response = (error as { response?: { data?: unknown } })?.response
    if (response?.data instanceof Blob) {
      try {
        response.data = JSON.parse(await response.data.text())
      } catch {
        // Not JSON: keep the generic axios message.
      }
    }
    throw error
  }
}

// ============ 路由场景 ============

export async function getRouteScenarios(): Promise<RouteScenarioListResponse> {
  const { data } = await api.get<RouteScenarioListResponse>('/route-scenarios')
  return data
}

export async function getRouteScenarioOptions(): Promise<RouteScenarioOptions> {
  const { data } = await api.get<RouteScenarioOptions>('/route-scenarios/options')
  return data
}

export async function getCurrentRouteScenarioContent(): Promise<RouteScenarioContent> {
  const { data } = await api.get<RouteScenarioContent>('/route-scenarios/current')
  return data
}

export async function createRouteScenario(req: SaveRouteScenarioRequest): Promise<RouteScenario> {
  const { data } = await api.post<RouteScenario>('/route-scenarios', req)
  return data
}

export async function updateRouteScenario(id: number, req: SaveRouteScenarioRequest): Promise<RouteScenario> {
  const { data } = await api.put<RouteScenario>(`/route-scenarios/${id}`, req)
  return data
}

export async function deleteRouteScenario(id: number): Promise<SuccessResponse> {
  const { data } = await api.delete<SuccessResponse>(`/route-scenarios/${id}`)
  return data
}

export async function previewRouteScenario(id: number): Promise<RouteScenarioPreview> {
  const { data } = await api.get<RouteScenarioPreview>(`/route-scenarios/${id}/preview`)
  return data
}

export async function applyRouteScenario(id: number, only: RouteScenarioItemKey[] = []): Promise<RouteScenarioApplyResponse> {
  const { data } = await api.post<RouteScenarioApplyResponse>(`/route-scenarios/${id}/apply`, { only })
  return data
}

export async function listKiroApiKeys(credentialIds: number[], offset = 0): Promise<CreateKiroApiKeyItem[]> {
  const { data } = await api.post<CreateKiroApiKeyItem[]>('/credentials/kiro-api-keys/list', { credentialIds, offset })
  return data
}

export async function saveKiroApiKey(key: CreateKiroApiKeyItem): Promise<CreateKiroApiKeyItem> {
  const { data } = await api.post<CreateKiroApiKeyItem>('/credentials/kiro-api-keys/save', key)
  return data
}

export async function deleteKiroApiKey(credentialId: number, keyId: string): Promise<void> {
  await api.post('/credentials/kiro-api-keys/delete', { credentialId, keyId })
}

export async function getModelAccessDiagnostics(id: number): Promise<import('@/types/api').ModelAccessReport | null> {
  const { data } = await api.get(`/credentials/${id}/model-diagnostics`)
  return data
}

export async function runModelAccessDiagnostics(id: number): Promise<import('@/types/api').ModelAccessReport> {
  const { data } = await api.post(`/credentials/${id}/model-diagnostics`, undefined, { timeout: 55000 })
  return data
}
