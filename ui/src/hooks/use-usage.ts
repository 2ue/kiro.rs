import type { Platform } from "@/types/routes"
import { cancelUsageCleanup,clearUsageRecords,getAccountEventSummary,getAccountEventWindowSummary,getAuditLogsPage,getUsageAccountLatency,getUsageCleanupStatus,getUsageDashboard,getUsageDashboardAccountBilling,getUsageDashboardAccountRisk,getUsageDashboardBreakdown,getUsageDashboardSeries,getUsageDashboardTop,getUsageDashboardWindows,getUsageOverview,getUsageOverviewRankings,getUsageOverviewSeries,getUsageOverviewSummary,getUsageRecords,getUsageRecordsPage,getUsageRouteLatency,getUsageSummary,getUsageWriterStats,previewUsageCleanup,resumeUsageCleanup,startUsageCleanup } from '@/api/usage-dashboard'
import type { UsageAccountLatencyQuery, UsageRouteLatencyQuery } from '@/api/usage-dashboard'
import type { AccountEventWindowSummaryQuery,AdminAuditLogPageQuery,UsageAccountRiskQuery,UsageCleanupRequest,UsageCleanupStatusResponse,UsageRecordsPageQuery,UsageRecordsQuery } from '@/types/api'
import { useMutation,useQuery,useQueryClient } from '@tanstack/react-query'
import { useEffect,useRef } from 'react'
import { atLeastInterval, HEAVY_QUERY_MIN_INTERVAL_MS } from '@/lib/refetch-interval'

type RefetchInterval = number | false

export function useUsageRecords(query: UsageRecordsQuery, refetchInterval: RefetchInterval = false) {
  return useQuery({
    queryKey: ['usage-records', query],
    queryFn: () => getUsageRecords(query),
    refetchInterval,
  })
}

export function useUsageRecordsPage(query: UsageRecordsPageQuery, refetchInterval: RefetchInterval = false) {
  return useQuery({
    queryKey: ['usage-records-page', query],
    queryFn: () => getUsageRecordsPage(query),
    refetchInterval,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(query) ? previousData : undefined,
  })
}

export function useUsageSummary(refetchInterval: RefetchInterval = false, platform?: Platform, enabled = true) {
  return useQuery({
    queryKey: ['usage-summary', platform ?? 'all'],
    queryFn: () => getUsageSummary(platform),
    refetchInterval,
    enabled,
  })
}

export function useUsageWriterStats(refetchInterval: RefetchInterval = false) {
  return useQuery({
    queryKey: ['usage-writer-stats'],
    queryFn: getUsageWriterStats,
    refetchInterval,
  })
}

export function useUsageDashboard(timezone = 'Asia/Shanghai', refetchInterval: RefetchInterval = false, platform?: Platform) {
  return useQuery({
    queryKey: ['usage-dashboard', timezone, platform ?? 'all'],
    queryFn: () => getUsageDashboard(timezone, platform),
    refetchInterval,
  })
}

export function useUsageOverview(
  params: {
    platform?: Platform
    timezone?: string
    range?: string
    from?: string
    to?: string
    granularity?: 'hour' | 'day'
    topN?: number
  } = {},
  refetchInterval: RefetchInterval = false,
  enabled = true,
) {
  return useQuery({
    queryKey: ['usage-overview', params],
    queryFn: () => getUsageOverview(params),
    refetchInterval,
    enabled,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(params) ? previousData : undefined,
  })
}

type UsageOverviewQuery = {
  platform?: Platform
  timezone?: string
  range?: string
  from?: string
  to?: string
  granularity?: 'hour' | 'day'
  topN?: number
}

export function useUsageOverviewSummary(
  params: UsageOverviewQuery = {},
  refetchInterval: RefetchInterval = false,
  enabled = true,
) {
  return useQuery({
    queryKey: ['usage-overview-summary', params],
    queryFn: () => getUsageOverviewSummary(params),
    refetchInterval,
    enabled,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(params) ? previousData : undefined,
  })
}

export function useUsageOverviewSeries(
  params: UsageOverviewQuery = {},
  refetchInterval: RefetchInterval = false,
  enabled = true,
) {
  return useQuery({
    queryKey: ['usage-overview-series', params],
    queryFn: () => getUsageOverviewSeries(params),
    refetchInterval,
    enabled,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(params) ? previousData : undefined,
  })
}

export function useUsageOverviewRankings(
  params: UsageOverviewQuery = {},
  refetchInterval: RefetchInterval = false,
  enabled = true,
) {
  return useQuery({
    queryKey: ['usage-overview-rankings', params],
    queryFn: () => getUsageOverviewRankings(params),
    refetchInterval,
    enabled,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(params) ? previousData : undefined,
  })
}

export function useUsageDashboardWindows(timezone = 'Asia/Shanghai', refetchInterval: RefetchInterval = false, platform?: Platform) {
  return useQuery({
    queryKey: ['usage-dashboard-windows', timezone, platform ?? 'all'],
    queryFn: () => getUsageDashboardWindows(timezone, platform),
    refetchInterval,
  })
}

export function useUsageDashboardSeries(
  timezone = 'Asia/Shanghai',
  refetchInterval: RefetchInterval = false,
  enabled = true,
  platform?: Platform
) {
  return useQuery({
    queryKey: ['usage-dashboard-series', timezone, platform ?? 'all'],
    queryFn: () => getUsageDashboardSeries(timezone, platform),
    refetchInterval,
    enabled,
  })
}

export function useUsageDashboardTop(
  timezone = 'Asia/Shanghai',
  windowKey = 'lifetime',
  refetchInterval: RefetchInterval = false,
  enabled = true,
  platform?: Platform
) {
  return useQuery({
    queryKey: ['usage-dashboard-top', timezone, windowKey, platform ?? 'all'],
    queryFn: () => getUsageDashboardTop(timezone, windowKey, platform),
    refetchInterval,
    enabled,
  })
}

export function useUsageDashboardBreakdown(
  timezone = 'Asia/Shanghai',
  windowKey = 'today',
  refetchInterval: RefetchInterval = false,
  enabled = true,
  platform?: Platform
) {
  return useQuery({
    queryKey: ['usage-dashboard-breakdown', timezone, windowKey, platform ?? 'all'],
    queryFn: () => getUsageDashboardBreakdown(timezone, windowKey, platform),
    refetchInterval,
    enabled,
  })
}

export function useUsageDashboardAccountBilling(
  timezone = 'Asia/Shanghai',
  windowKey = 'today',
  refetchInterval: RefetchInterval = false,
  enabled = true,
  platform?: Platform
) {
  return useQuery({
    queryKey: ['usage-dashboard-account-billing', timezone, windowKey, platform ?? 'all'],
    queryFn: () => getUsageDashboardAccountBilling(timezone, windowKey, platform),
    refetchInterval,
    enabled,
  })
}

/** 延迟分位扫用量明细，比汇总接口重：缓存至少 60 秒，自动刷新也不快于 60 秒。 */
export function useUsageAccountLatency(
  params: UsageAccountLatencyQuery,
  refetchInterval: RefetchInterval = false,
  enabled = true,
) {
  return useQuery({
    queryKey: ['usage-account-latency', params],
    queryFn: () => getUsageAccountLatency(params),
    refetchInterval: atLeastInterval(refetchInterval),
    staleTime: HEAVY_QUERY_MIN_INTERVAL_MS,
    enabled,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(params) ? previousData : undefined,
  })
}

/** 同 `useUsageAccountLatency`：缓存至少 60 秒，自动刷新也不快于 60 秒。 */
export function useUsageRouteLatency(
  params: UsageRouteLatencyQuery,
  refetchInterval: RefetchInterval = false,
  enabled = true,
) {
  return useQuery({
    queryKey: ['usage-route-latency', params],
    queryFn: () => getUsageRouteLatency(params),
    refetchInterval: atLeastInterval(refetchInterval),
    staleTime: HEAVY_QUERY_MIN_INTERVAL_MS,
    enabled,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(params) ? previousData : undefined,
  })
}

export function useUsageDashboardAccountRisk(
  query: UsageAccountRiskQuery,
  refetchInterval: RefetchInterval = false,
  enabled = true
) {
  return useQuery({
    queryKey: ['usage-dashboard-account-risk', query],
    queryFn: () => getUsageDashboardAccountRisk(query),
    refetchInterval,
    enabled,
  })
}

function invalidateUsageDashboardQueries(queryClient: ReturnType<typeof useQueryClient>) {
  queryClient.invalidateQueries({ queryKey: ['usage-dashboard'] })
  queryClient.invalidateQueries({ queryKey: ['usage-overview'] })
  queryClient.invalidateQueries({ queryKey: ['usage-overview-summary'] })
  queryClient.invalidateQueries({ queryKey: ['usage-overview-series'] })
  queryClient.invalidateQueries({ queryKey: ['usage-overview-local'] })
  queryClient.invalidateQueries({ queryKey: ['usage-overview-external'] })
  queryClient.invalidateQueries({ queryKey: ['usage-overview-rankings'] })
  queryClient.invalidateQueries({ queryKey: ['usage-dashboard-windows'] })
  queryClient.invalidateQueries({ queryKey: ['usage-dashboard-series'] })
  queryClient.invalidateQueries({ queryKey: ['usage-dashboard-top'] })
  queryClient.invalidateQueries({ queryKey: ['usage-dashboard-accounts'] })
  queryClient.invalidateQueries({ queryKey: ['usage-dashboard-breakdown'] })
  queryClient.invalidateQueries({ queryKey: ['usage-dashboard-account-billing'] })
  queryClient.invalidateQueries({ queryKey: ['usage-dashboard-account-risk'] })
  queryClient.invalidateQueries({ queryKey: ['usage-account-latency'] })
  queryClient.invalidateQueries({ queryKey: ['usage-route-latency'] })
  queryClient.invalidateQueries({ queryKey: ['usage-writer-stats'] })
}

export function useClearUsageRecords() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (payload?: UsageCleanupRequest) => clearUsageRecords(payload),
    onSuccess: (status) => {
      queryClient.setQueryData(['usage-cleanup-status'], status)
      queryClient.invalidateQueries({ queryKey: ['usage-records'] })
      queryClient.invalidateQueries({ queryKey: ['usage-records-page'] })
      queryClient.invalidateQueries({ queryKey: ['usage-summary'] })
      invalidateUsageDashboardQueries(queryClient)
    },
  })
}

export function useUsageCleanupStatus() {
  return useQuery({
    queryKey: ['usage-cleanup-status'],
    queryFn: getUsageCleanupStatus,
    refetchInterval: (query) => ['queued', 'running'].includes(query.state.data?.status || '') ? 2000 : 10000,
  })
}

export function useRefreshUsageQueriesAfterCleanup(status?: UsageCleanupStatusResponse) {
  const queryClient = useQueryClient()
  const lastInvalidatedKey = useRef<string | null>(null)

  useEffect(() => {
    if (!status?.jobId || ['idle', 'queued', 'running'].includes(status.status)) return
    if ((status.processedRows || 0) <= 0) return

    const invalidationKey = `${status.jobId}:${status.status}:${status.processedRows}`
    if (lastInvalidatedKey.current === invalidationKey) return
    lastInvalidatedKey.current = invalidationKey

    queryClient.invalidateQueries({ queryKey: ['usage-records'] })
    queryClient.invalidateQueries({ queryKey: ['usage-records-page'] })
    queryClient.invalidateQueries({ queryKey: ['usage-summary'] })
    invalidateUsageDashboardQueries(queryClient)
  }, [queryClient, status?.jobId, status?.processedRows, status?.status])
}

export function usePreviewUsageCleanup() {
  return useMutation({
    mutationFn: (payload: UsageCleanupRequest) => previewUsageCleanup(payload),
  })
}

export function useStartUsageCleanup() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (payload: UsageCleanupRequest) => startUsageCleanup(payload),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['usage-cleanup-status'] })
      queryClient.invalidateQueries({ queryKey: ['usage-records-page'] })
      queryClient.invalidateQueries({ queryKey: ['usage-summary'] })
      invalidateUsageDashboardQueries(queryClient)
    },
  })
}

export function useCancelUsageCleanup() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: cancelUsageCleanup,
    onSuccess: () => queryClient.invalidateQueries({ queryKey: ['usage-cleanup-status'] }),
  })
}

export function useResumeUsageCleanup() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (jobId: string) => resumeUsageCleanup(jobId),
    onSuccess: (status) => queryClient.setQueryData(['usage-cleanup-status'], status),
  })
}

/** 审计分页；`refetchInterval` 默认 15 秒，固定时间窗口的查询可传 false 关掉。 */
export function useAuditLogsPage(query: AdminAuditLogPageQuery, refetchInterval: RefetchInterval = 15000) {
  return useQuery({
    queryKey: ['audit-logs-page', query],
    queryFn: () => getAuditLogsPage(query),
    refetchInterval,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(query) ? previousData : undefined,
  })
}

export function useAccountEventSummary(hours: number, accountSource?: string, platform?: Platform) {
  return useQuery({
    queryKey: ['account-event-summary', hours, accountSource ?? '', platform ?? 'all'],
    queryFn: () => getAccountEventSummary(hours, accountSource, platform),
    refetchInterval: 30000,
    placeholderData: (previousData, previousQuery) => previousQuery?.queryKey[3] === (platform ?? 'all') ? previousData : undefined,
  })
}

/** 固定窗口的账号异动计数：窗口起止是绝对时间，不需要定时重查；`enabled` 为 false 时不查。 */
export function useAccountEventWindowSummary(query: AccountEventWindowSummaryQuery, enabled = true) {
  return useQuery({
    queryKey: ['account-event-window-summary', query],
    queryFn: () => getAccountEventWindowSummary(query),
    enabled,
    placeholderData: (previousData, previousQuery) => JSON.stringify(previousQuery?.queryKey[1]) === JSON.stringify(query) ? previousData : undefined,
  })
}

export { useDeleteManualModel,useModelCapabilities,useModelPricing,useSyncModelPricing,useUpsertManualModel } from './use-models'
