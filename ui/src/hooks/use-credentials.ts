import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import {
  addCredential,
  applyKiroClientVersion,
  batchUpdateCredentials,
  batchDeleteCredentials,
  clearCredentialInFlight,
  checkKiroClientVersion,
  createProxyResource,
  deleteCredential,
  deleteDisabledCredentials,
  discoverCredentialSupportedModels,
  deleteProxyResource,
  forceRefreshToken,
  getCredentialAccountInfo,
  getCredentialBalance,
  getCredentialCreditSummary,
  getCredentialDiagnostics,
  getCredentialProfileSnapshot,
  getCredentialList,
  getCredentialRuntime,
  getCredentialSummary,
  getCredentialFacets,
  getCredentialUsageSummary,
  getCredentials,
  getCredentialsPage,
  getLoadBalancingMode,
  getProxyResources,
  importProxyResources,
  pinKiroClientVersion,
  getPromptInjectionCatalog,
  getRuntimeConfig,
  previewPromptInjection,
  getSystemVersion,
  getPublicPoolConfig,
  setPublicPoolConfig,
  resetCredentialFailure,
  rollbackKiroClientVersion,
  syncCredentialsProfileArn,
  setCredentialDisabled,
  setCredentialConcurrency,
  setCredentialOverage,
  setCredentialPriority,
  setCredentialFast,
  setCredentialVmEnabled,
  setCredentialRoutePolicy,
  setCredentialProxy,
  setCredentialRegions,
  setCredentialRateLimitAutoDisable,
  setCredentialRpm,
  setCredentialSupportedModels,
  setCredentialWarmup,
  setLoadBalancingMode,
  syncCredentialSupportedModels,
  testCredential,
  testProxyResource,
  testAllProxyResources,
  testProxyResourceConfig,
  updateProxyResource,
  updateRuntimeConfig,
  updateScreeningSettings,
} from '@/api/credentials'
import type {
  SetCredentialRoutePolicyRequest,
  AddCredentialRequest,
  BatchDeleteCredentialsRequest,
  BatchUpdateCredentialsRequest,
  CreateProxyResourceRequest,
  BatchProxyResourceImportRequest,
  CredentialsPageQuery,
  SetCredentialConcurrencyRequest,
  SetCredentialProxyRequest,
  SetCredentialRateLimitAutoDisableRequest,
  SetCredentialRegionsRequest,
  SetCredentialRpmRequest,
  SetSupportedModelsRequest,
  TestCredentialRequest,
  ProxyResourceTestRequest,
  UpdateProxyResourceRequest,
  UpdateRuntimeConfigRequest,
  ProfileArnSyncMode,
} from '@/types/api'

interface QueryRefreshOptions {
  enabled?: boolean
  refetchInterval?: number | false
  staleTime?: number
}

function invalidateCredentialCaches(queryClient: ReturnType<typeof useQueryClient>, id?: number) {
  queryClient.invalidateQueries({ queryKey: ['credentials'] })
  queryClient.invalidateQueries({ queryKey: ['credential-list'] })
  queryClient.invalidateQueries({ queryKey: ['credential-summary'] })
  queryClient.invalidateQueries({ queryKey: ['credential-facets'] })
  queryClient.invalidateQueries({ queryKey: ['credential-runtime'] })
  queryClient.invalidateQueries({ queryKey: ['credential-account-info'] })
  queryClient.invalidateQueries({ queryKey: ['credential-usage-summary'] })
  queryClient.invalidateQueries({ queryKey: ['credentials-page'] })
  queryClient.invalidateQueries({ queryKey: ['credential-credit-summary'] })
  if (typeof id === 'number') queryClient.invalidateQueries({ queryKey: ['credential-balance', id] })
  else queryClient.invalidateQueries({ queryKey: ['credential-balance'] })
}

export function useCredentials(options: QueryRefreshOptions = {}) {
  return useQuery({
    queryKey: ['credentials'],
    queryFn: getCredentials,
    enabled: options.enabled ?? true,
    refetchInterval: options.refetchInterval ?? 30000,
    staleTime: options.staleTime,
  })
}

export function useCredentialsPage(query: CredentialsPageQuery, options: QueryRefreshOptions = {}) {
  return useQuery({
    queryKey: ['credentials-page', query],
    queryFn: () => getCredentialsPage(query),
    enabled: options.enabled ?? true,
    refetchInterval: options.refetchInterval ?? 30000,
    staleTime: options.staleTime,
    placeholderData: (previousData) => previousData,
  })
}

export function useCredentialList(query: CredentialsPageQuery, options: QueryRefreshOptions = {}) {
  return useQuery({
    queryKey: ['credential-list', query],
    queryFn: () => getCredentialList(query),
    enabled: options.enabled ?? true,
    refetchInterval: options.refetchInterval ?? 30000,
    staleTime: options.staleTime,
    placeholderData: (previousData) => previousData,
  })
}

export function useCredentialFacets(query: CredentialsPageQuery) {
  return useQuery({
    queryKey: ['credential-facets', query],
    queryFn: () => getCredentialFacets(query),
    refetchInterval: 30_000,
  })
}

export function useCredentialSummary() {
  return useQuery({
    queryKey: ['credential-summary'],
    queryFn: getCredentialSummary,
    refetchInterval: 5000,
  })
}

/**
 * Detail queries are keyed by a page's ids, so every page, page size, filter or reorder leaves
 * one behind. The page holds the last value per account itself, so old entries can go soon.
 */
const PAGE_DETAIL_GC_MS = 30_000

export function useCredentialRuntime(ids: number[], options: QueryRefreshOptions = {}) {
  return useQuery({
    queryKey: ['credential-runtime', ids],
    gcTime: PAGE_DETAIL_GC_MS,
    queryFn: () => getCredentialRuntime(ids),
    enabled: (options.enabled ?? true) && ids.length > 0,
    refetchInterval: options.refetchInterval ?? 5000,
    staleTime: options.staleTime,
    placeholderData: (previousData) => previousData,
  })
}

export function useCredentialDiagnostics(id: number | null, page = 1, enabled = false) {
  return useQuery({
    queryKey: ['credential-diagnostics', id, page],
    queryFn: () => getCredentialDiagnostics(id!, page),
    enabled: enabled && id !== null,
    retry: false,
  })
}

/** 懒加载单个账号此刻生效的完整画像（"该账号现在看起来是哪台机器"）。 */
export function useCredentialProfileSnapshot(id: number | null, enabled = false) {
  return useQuery({
    queryKey: ['credential-profile-snapshot', id],
    queryFn: () => getCredentialProfileSnapshot(id!),
    enabled: enabled && id !== null,
    retry: false,
  })
}

export function useCredentialAccountInfo(ids: number[], options: QueryRefreshOptions = {}) {
  return useQuery({
    queryKey: ['credential-account-info', ids],
    gcTime: PAGE_DETAIL_GC_MS,
    queryFn: () => getCredentialAccountInfo(ids),
    enabled: (options.enabled ?? true) && ids.length > 0,
    refetchInterval: options.refetchInterval ?? 60000,
    staleTime: options.staleTime,
    placeholderData: (previousData) => previousData,
  })
}

export function useCredentialUsageSummary(ids: number[], options: QueryRefreshOptions = {}) {
  return useQuery({
    queryKey: ['credential-usage-summary', ids],
    gcTime: PAGE_DETAIL_GC_MS,
    queryFn: () => getCredentialUsageSummary(ids),
    enabled: (options.enabled ?? true) && ids.length > 0,
    refetchInterval: options.refetchInterval ?? 30000,
    staleTime: options.staleTime,
    placeholderData: (previousData) => previousData,
  })
}

export function useCredentialBalance(id: number | null) {
  return useQuery({
    queryKey: ['credential-balance', id],
    queryFn: () => getCredentialBalance(id!),
    enabled: id !== null,
    retry: false,
  })
}

export function useCredentialCreditSummary(options: QueryRefreshOptions = {}) {
  return useQuery({
    queryKey: ['credential-credit-summary'],
    queryFn: getCredentialCreditSummary,
    enabled: options.enabled ?? true,
    refetchInterval: options.refetchInterval ?? 30000,
    staleTime: options.staleTime,
  })
}

export function useTestCredential() {
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: TestCredentialRequest }) => testCredential(id, request),
  })
}

export function useProxyResources() {
  return useQuery({
    queryKey: ['proxy-resources'],
    queryFn: getProxyResources,
    refetchInterval: 30000,
  })
}

export function useTestProxyResource() {
  return useMutation({
    mutationFn: ({ id, request }: { id?: number; request: ProxyResourceTestRequest }) =>
      typeof id === 'number'
        ? testProxyResource(id, request)
        : testProxyResourceConfig(request),
  })
}

export function useTestAllProxyResources() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (request: ProxyResourceTestRequest = {}) => testAllProxyResources(request),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: ['proxy-resources'] }),
  })
}

export function useCreateProxyResource() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (req: CreateProxyResourceRequest) => createProxyResource(req),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['proxy-resources'] })
      invalidateCredentialCaches(queryClient)
    },
  })
}

export function useImportProxyResources() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (req: BatchProxyResourceImportRequest) => importProxyResources(req),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['proxy-resources'] })
      invalidateCredentialCaches(queryClient)
    },
  })
}

export function useUpdateProxyResource() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: UpdateProxyResourceRequest }) => updateProxyResource(id, request),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['proxy-resources'] })
      invalidateCredentialCaches(queryClient)
    },
  })
}

export function useDeleteProxyResource() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (id: number) => deleteProxyResource(id),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['proxy-resources'] })
      invalidateCredentialCaches(queryClient)
    },
  })
}

export function useSetCredentialProxy() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: SetCredentialProxyRequest }) => setCredentialProxy(id, request),
    onSuccess: (_data, variables) => {
      queryClient.invalidateQueries({ queryKey: ['proxy-resources'] })
      invalidateCredentialCaches(queryClient, variables.id)
    },
  })
}

export function useSetDisabled() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, disabled }: { id: number; disabled: boolean }) => setCredentialDisabled(id, disabled),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetPriority() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, priority }: { id: number; priority: number }) => setCredentialPriority(id, priority),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialFast() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, fast }: { id: number; fast: number }) => setCredentialFast(id, fast),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialVmEnabled() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, enabled }: { id: number; enabled: boolean }) => setCredentialVmEnabled(id, enabled),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialRoutePolicy() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: SetCredentialRoutePolicyRequest }) => setCredentialRoutePolicy(id, request),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialConcurrency() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: SetCredentialConcurrencyRequest }) => setCredentialConcurrency(id, request),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialRpm() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: SetCredentialRpmRequest }) => setCredentialRpm(id, request),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialRateLimitAutoDisable() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: SetCredentialRateLimitAutoDisableRequest }) => setCredentialRateLimitAutoDisable(id, request),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialOverage() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, enabled }: { id: number; enabled: boolean }) => setCredentialOverage(id, enabled),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialRegions() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: SetCredentialRegionsRequest }) => setCredentialRegions(id, request),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSetCredentialSupportedModels() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, request }: { id: number; request: SetSupportedModelsRequest }) => setCredentialSupportedModels(id, request),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useSyncCredentialSupportedModels() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (id: number) => syncCredentialSupportedModels(id),
    onSuccess: (_data, id) => invalidateCredentialCaches(queryClient, id),
  })
}

export function useDiscoverCredentialSupportedModels() {
  return useMutation({
    mutationFn: (id: number) => discoverCredentialSupportedModels(id),
  })
}

export function useBatchUpdateCredentials() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (req: BatchUpdateCredentialsRequest) => batchUpdateCredentials(req),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['proxy-resources'] })
      invalidateCredentialCaches(queryClient)
    },
  })
}

export function useSetWarmup() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, warmupRemaining }: { id: number; warmupRemaining: number }) => setCredentialWarmup(id, warmupRemaining),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useClearInFlight() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ id, minIdleSecs }: { id: number; minIdleSecs?: number }) => clearCredentialInFlight(id, minIdleSecs),
    onSuccess: (_data, variables) => invalidateCredentialCaches(queryClient, variables.id),
  })
}

export function useResetFailure() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (id: number) => resetCredentialFailure(id),
    onSuccess: (_data, id) => invalidateCredentialCaches(queryClient, id),
  })
}

export function useForceRefreshToken() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (id: number) => forceRefreshToken(id),
    onSuccess: (_data, id) => invalidateCredentialCaches(queryClient, id),
  })
}

export function useSyncCredentialsProfileArn() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: ({ ids, mode }: { ids: number[]; mode: ProfileArnSyncMode }) => syncCredentialsProfileArn(ids, mode),
    onSuccess: () => invalidateCredentialCaches(queryClient),
  })
}

export function useAddCredential() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (req: AddCredentialRequest) => addCredential(req),
    onSuccess: () => invalidateCredentialCaches(queryClient),
  })
}

export function useDeleteCredential() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (id: number) => deleteCredential(id),
    onSuccess: (_data, id) => invalidateCredentialCaches(queryClient, id),
  })
}

export function useDeleteDisabledCredentials() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: deleteDisabledCredentials,
    onSuccess: () => invalidateCredentialCaches(queryClient),
  })
}

export function useBatchDeleteCredentials() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (request: number[] | BatchDeleteCredentialsRequest) =>
      batchDeleteCredentials(Array.isArray(request) ? { ids: request } : request),
    onSuccess: () => invalidateCredentialCaches(queryClient),
  })
}

export function useLoadBalancingMode() {
  return useQuery({
    queryKey: ['load-balancing-mode'],
    queryFn: getLoadBalancingMode,
  })
}

export function useSetLoadBalancingMode() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: setLoadBalancingMode,
    onSuccess: () => queryClient.invalidateQueries({ queryKey: ['load-balancing-mode'] }),
  })
}

export function useRuntimeConfig() {
  return useQuery({
    queryKey: ['runtime-config'],
    queryFn: getRuntimeConfig,
  })
}

export function useCheckKiroClientVersion() {
  return useMutation({
    mutationFn: checkKiroClientVersion,
  })
}

export function useApplyKiroClientVersion() {
  return useMutation({
    mutationFn: (version?: string) => applyKiroClientVersion(version),
  })
}

export function usePinKiroClientVersion() {
  return useMutation({
    mutationFn: pinKiroClientVersion,
  })
}

export function useRollbackKiroClientVersion() {
  return useMutation({
    mutationFn: rollbackKiroClientVersion,
  })
}

export function usePromptInjectionCatalog() {
  return useQuery({
    queryKey: ['prompt-injection-catalog'],
    queryFn: getPromptInjectionCatalog,
    staleTime: Infinity,
  })
}

export function usePromptInjectionPreview() {
  return useMutation({ mutationFn: previewPromptInjection })
}

export function usePublicPoolConfig() {
  return useQuery({ queryKey: ['public-pool-config'], queryFn: getPublicPoolConfig })
}

export function useSetPublicPoolConfig() {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: setPublicPoolConfig,
    onSuccess: (data) => {
      queryClient.setQueryData(['public-pool-config'], data)
      queryClient.invalidateQueries({ queryKey: ['runtime-config'] })
    },
  })
}

export function useSystemVersion() {
  return useQuery({
    queryKey: ['system-version'],
    queryFn: getSystemVersion,
    staleTime: 5 * 60 * 1000,
  })
}

export function useUpdateRuntimeConfig(screeningOnly = false) {
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: (req: UpdateRuntimeConfigRequest) =>
      screeningOnly ? updateScreeningSettings(req) : updateRuntimeConfig(req),
    onSuccess: () => {
      queryClient.invalidateQueries({ queryKey: ['runtime-config'] })
      invalidateCredentialCaches(queryClient)
    },
  })
}
