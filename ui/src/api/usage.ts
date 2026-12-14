import { api } from '@/api/http'
import type {
  ForcedKnowledgeEntry,
  SubscriptionModelListsResponse,
  AdminAuditLogPage,
  AccountEventSummaryResponse,
  AdminAuditLogPageQuery,
  ModelCapabilitiesStatus,
  ForcedModelCatalog,
  SyncModelCapabilitiesRequest,
  ManualModelResponse,
  ModelPricingStatus,
  UpsertManualModelPriceRequest,
  UpsertManualModelRequest,
  UsageDashboardResponse,
  UsageDashboardAccountsResponse,
  UsageDashboardBreakdownResponse,
  UsageDashboardExternalPoolBillingResponse,
  UsageDashboardSeriesResponse,
  UsageDashboardTopResponse,
  UsageDashboardWindowsResponse,
  UsageOverviewResponse,
  UsageOverviewExternalResponse,
  UsageOverviewLocalResponse,
  UsageOverviewRankingsResponse,
  UsageOverviewSeriesResponse,
  UsageOverviewSummaryResponse,
  UsageCleanupPreviewResponse,
  UsageCleanupRequest,
  UsageCleanupStatusResponse,
  UsageExternalPoolRiskQuery,
  UsageExternalPoolRiskResponse,
  UsageRecorderStats,
  UsageRecordsPageQuery,
  UsageRecordsPageResult,
  UsageRecordsQuery,
  UsageRecordsResult,
  UsageSummary,
} from '@/types/api'

export async function getUsageRecords(query: UsageRecordsQuery = {}): Promise<UsageRecordsResult> {
  const { data } = await api.get<UsageRecordsResult>('/usage-records', { params: query })
  return data
}

export async function getUsageRecordsPage(query: UsageRecordsPageQuery): Promise<UsageRecordsPageResult> {
  const { data } = await api.get<UsageRecordsPageResult>('/usage-records-paged', { params: query })
  return data
}

export async function getUsageSummary(): Promise<UsageSummary> {
  const { data } = await api.get<UsageSummary>('/usage-summary')
  return data
}

export async function getUsageWriterStats(): Promise<UsageRecorderStats> {
  const { data } = await api.get<UsageRecorderStats>('/usage-writer-stats')
  return data
}

export async function getUsageDashboard(timezone = 'Asia/Shanghai'): Promise<UsageDashboardResponse> {
  const { data } = await api.get<UsageDashboardResponse>('/usage-dashboard', {
    params: { timezone },
  })
  return data
}

export async function getUsageOverview(params: {
  timezone?: string
  range?: string
  from?: string
  to?: string
  granularity?: 'hour' | 'day'
  topN?: number
} = {}): Promise<UsageOverviewResponse> {
  const { data } = await api.get<UsageOverviewResponse>('/usage-dashboard/overview', {
    params: {
      timezone: 'Asia/Shanghai',
      range: 'today',
      ...params,
    },
  })
  return data
}

type UsageOverviewQuery = {
  timezone?: string
  range?: string
  from?: string
  to?: string
  granularity?: 'hour' | 'day'
  topN?: number
}

function usageOverviewParams(params: UsageOverviewQuery = {}) {
  return {
    timezone: 'Asia/Shanghai',
    range: 'today',
    ...params,
  }
}

export async function getUsageOverviewSummary(params: UsageOverviewQuery = {}): Promise<UsageOverviewSummaryResponse> {
  const { data } = await api.get<UsageOverviewSummaryResponse>('/usage-dashboard/overview/summary', {
    params: usageOverviewParams(params),
  })
  return data
}

export async function getUsageOverviewSeries(params: UsageOverviewQuery = {}): Promise<UsageOverviewSeriesResponse> {
  const { data } = await api.get<UsageOverviewSeriesResponse>('/usage-dashboard/overview/series', {
    params: usageOverviewParams(params),
  })
  return data
}

export async function getUsageOverviewLocal(params: UsageOverviewQuery = {}): Promise<UsageOverviewLocalResponse> {
  const { data } = await api.get<UsageOverviewLocalResponse>('/usage-dashboard/overview/local', {
    params: usageOverviewParams(params),
  })
  return data
}

export async function getUsageOverviewExternal(params: UsageOverviewQuery = {}): Promise<UsageOverviewExternalResponse> {
  const { data } = await api.get<UsageOverviewExternalResponse>('/usage-dashboard/overview/external', {
    params: usageOverviewParams(params),
  })
  return data
}

export async function getUsageOverviewRankings(params: UsageOverviewQuery = {}): Promise<UsageOverviewRankingsResponse> {
  const { data } = await api.get<UsageOverviewRankingsResponse>('/usage-dashboard/overview/rankings', {
    params: usageOverviewParams(params),
  })
  return data
}

export async function getUsageDashboardWindows(timezone = 'Asia/Shanghai'): Promise<UsageDashboardWindowsResponse> {
  const { data } = await api.get<UsageDashboardWindowsResponse>('/usage-dashboard/windows', {
    params: { timezone },
  })
  return data
}

export async function getUsageDashboardSeries(timezone = 'Asia/Shanghai'): Promise<UsageDashboardSeriesResponse> {
  const { data } = await api.get<UsageDashboardSeriesResponse>('/usage-dashboard/series', {
    params: { timezone },
  })
  return data
}

export async function getUsageDashboardTop(
  timezone = 'Asia/Shanghai',
  windowKey = 'lifetime'
): Promise<UsageDashboardTopResponse> {
  const { data } = await api.get<UsageDashboardTopResponse>('/usage-dashboard/top', {
    params: { timezone, windowKey },
  })
  return data
}

export async function getUsageDashboardAccounts(params: {
  timezone?: string
  windowKey?: string
  page?: number
  pageSize?: number
  q?: string
  status?: string
  sortBy?: string
  sortOrder?: 'asc' | 'desc'
} = {}): Promise<UsageDashboardAccountsResponse> {
  const { data } = await api.get<UsageDashboardAccountsResponse>('/usage-dashboard/accounts', {
    params: {
      timezone: 'Asia/Shanghai',
      page: 1,
      pageSize: 50,
      ...params,
    },
  })
  return data
}

export async function getUsageDashboardBreakdown(
  timezone = 'Asia/Shanghai',
  windowKey = 'today'
): Promise<UsageDashboardBreakdownResponse> {
  const { data } = await api.get<UsageDashboardBreakdownResponse>('/usage-dashboard/breakdown', {
    params: { timezone, windowKey },
  })
  return data
}

export async function getUsageDashboardExternalPoolBilling(
  timezone = 'Asia/Shanghai',
  windowKey = 'today'
): Promise<UsageDashboardExternalPoolBillingResponse> {
  const { data } = await api.get<UsageDashboardExternalPoolBillingResponse>('/usage-dashboard/external-pool-billing', {
    params: { timezone, windowKey },
  })
  return data
}

export async function getUsageDashboardExternalPoolRisk(
  query: UsageExternalPoolRiskQuery = {}
): Promise<UsageExternalPoolRiskResponse> {
  const { data } = await api.get<UsageExternalPoolRiskResponse>('/usage-dashboard/external-pool-risk', {
    params: query,
  })
  return data
}

export async function clearUsageRecords(payload?: UsageCleanupRequest): Promise<UsageCleanupStatusResponse> {
  const { data } = await api.post<UsageCleanupStatusResponse>('/usage-records/clear', payload)
  return data
}

export async function previewUsageCleanup(payload: UsageCleanupRequest): Promise<UsageCleanupPreviewResponse> {
  const { data } = await api.post<UsageCleanupPreviewResponse>('/usage-records/cleanup/preview', payload)
  return data
}

export async function startUsageCleanup(payload: UsageCleanupRequest): Promise<UsageCleanupStatusResponse> {
  const { data } = await api.post<UsageCleanupStatusResponse>('/usage-records/cleanup/start', payload)
  return data
}

export async function getUsageCleanupStatus(): Promise<UsageCleanupStatusResponse> {
  const { data } = await api.get<UsageCleanupStatusResponse>('/usage-records/cleanup/status')
  return data
}

export async function cancelUsageCleanup(): Promise<UsageCleanupStatusResponse> {
  const { data } = await api.post<UsageCleanupStatusResponse>('/usage-records/cleanup/cancel')
  return data
}

export async function resumeUsageCleanup(jobId: string): Promise<UsageCleanupStatusResponse> {
  const { data } = await api.post<UsageCleanupStatusResponse>('/usage-records/cleanup/resume', { jobId })
  return data
}

export async function getAuditLogsPage(query: AdminAuditLogPageQuery): Promise<AdminAuditLogPage> {
  const { data } = await api.get<AdminAuditLogPage>('/audit-logs', { params: query })
  return data
}

export async function getAccountEventSummary(hours: number, accountSource?: string): Promise<AccountEventSummaryResponse> {
  const { data } = await api.get<AccountEventSummaryResponse>('/audit-logs/account-summary', {
    params: { hours, accountSource: accountSource || undefined },
  })
  return data
}

export async function getModelPricing(): Promise<ModelPricingStatus> {
  const { data } = await api.get<ModelPricingStatus>('/model-pricing')
  return data
}

export async function syncModelPricing(): Promise<ModelPricingStatus> {
  const { data } = await api.post<ModelPricingStatus>('/model-pricing/sync')
  return data
}

export async function upsertManualModelPrice(payload: UpsertManualModelPriceRequest): Promise<ManualModelResponse> {
  const { data } = await api.post<ManualModelResponse>('/model-pricing/manual', payload)
  return data
}

export async function deleteManualModelPrice(model: string): Promise<ManualModelResponse> {
  const { data } = await api.delete<ManualModelResponse>(`/model-pricing/manual/${encodeURIComponent(model)}`)
  return data
}

export interface ForcedModelTargetStatus {
  model: string
  upstreamModel?: string | null
  inCatalog: boolean
  enabledAccounts: number
}

/** 强制模型收敛的目标模型在上游目录中的情况和可承接的启用账号数。 */
export async function getForcedModelTargets(models: string[]): Promise<ForcedModelTargetStatus[]> {
  const { data } = await api.get<{ targets: ForcedModelTargetStatus[] }>('/forced-model-mapping/targets', {
    params: { models: models.join(',') },
  })
  return data.targets
}

export interface ForcedModelKnowledgeStatus {
  builtin: ForcedKnowledgeEntry[]
  configuredCount: number
  preview: { text: string; facts: string[]; block: string | null } | null
}

/** 内置知识条目，以及一段用户文字会命中的条目。 */
export async function getForcedModelKnowledge(text: string): Promise<ForcedModelKnowledgeStatus> {
  const { data } = await api.get<ForcedModelKnowledgeStatus>('/forced-model-mapping/knowledge', {
    params: text.trim() ? { text } : {},
  })
  return data
}

export async function getModelCapabilities(): Promise<ModelCapabilitiesStatus> {
  const { data } = await api.get<ModelCapabilitiesStatus>('/model-capabilities')
  return data
}

export async function getForcedModelCatalog(): Promise<ForcedModelCatalog> {
  const { data } = await api.get<ForcedModelCatalog>('/forced-model-mapping/catalog')
  return data
}

export async function setModelListed(model: string, listed: boolean): Promise<ModelCapabilitiesStatus> {
  const { data } = await api.patch<ModelCapabilitiesStatus>(`/model-capabilities/${encodeURIComponent(model)}/listed`, { listed })
  return data
}

export async function syncModelCapabilities(
  payload: SyncModelCapabilitiesRequest = {},
): Promise<ModelCapabilitiesStatus> {
  const { data } = await api.post<ModelCapabilitiesStatus>('/model-capabilities/sync', payload)
  return data
}

export async function upsertManualModel(payload: UpsertManualModelRequest): Promise<ManualModelResponse> {
  const { data } = await api.post<ManualModelResponse>('/model-capabilities/manual', payload)
  return data
}

export async function deleteManualModel(model: string): Promise<ManualModelResponse> {
  const { data } = await api.delete<ManualModelResponse>(`/model-capabilities/manual/${encodeURIComponent(model)}`)
  return data
}

// ============ 订阅等级模型列表 ============

export async function getSubscriptionModelLists(): Promise<SubscriptionModelListsResponse> {
  const { data } = await api.get<SubscriptionModelListsResponse>('/subscription-model-lists')
  return data
}

export async function setSubscriptionModelList(tier: string, models: string[], metadata?: Record<string, import('../types/api').SubscriptionModelMetadata>): Promise<SubscriptionModelListsResponse> {
  const { data } = await api.put<SubscriptionModelListsResponse>(`/subscription-model-lists/${encodeURIComponent(tier)}`, { models, metadata })
  return data
}

export async function syncSubscriptionModelList(tier: string, credentialId?: number): Promise<SubscriptionModelListsResponse> {
  const { data } = await api.post<SubscriptionModelListsResponse>(
    `/subscription-model-lists/${encodeURIComponent(tier)}/sync`,
    credentialId === undefined ? {} : { credentialId },
  )
  return data
}
