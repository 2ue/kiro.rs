import { type ReactNode, useEffect, useState } from 'react'
import { Link } from 'react-router-dom'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { ArrowLeft, Save } from 'lucide-react'
import { toast } from 'sonner'
import { updateRuntimeConfig, getRouteScenarioOptions } from '@/api/credentials'
import { MAX_LOCAL_RETRY_HANDOFF_FAILURES, defaultExternalPoolsConfig } from '@/lib/runtime-config-defaults'
import { useRuntimeConfig } from '@/hooks/use-credentials'
import { extractErrorMessage, cn } from '@/lib/utils'
import type { ExternalPoolsConfig } from '@/types/api'
import { pageMeta } from '@/types/ui'
import { ErrorState, LoadingState, PageContainer, PageHeader, SectionCard } from '@/components/patterns'
import { Badge, Button, Input, SelectItem } from '@/components/ui'
import { joinRules, joinStatusCodeList, parseStatusCodeList, splitRules, whole } from './external-pool-utils'
import { RouteSelector } from '@/features/route-scenarios/route-selector'
import { FormSection, NumberBox, SelectBox, TextBox, TextAreaBox, ToggleRow } from './external-pool-components'

function normalizeExternalPoolRouteMode(value?: string): ExternalPoolsConfig['externalPoolRouteMode'] {
  if (value === 'allow_list' || value === 'deny_list') return value
  return 'allow_all'
}

function PolicyBlock({ title, titleSuffix, description, active, children }: {
  title: string; titleSuffix?: string; description: string; active: boolean; children: ReactNode
}) {
  return (
    <section className={cn('rounded-lg p-3 shadow-sm', active ? 'bg-card' : 'bg-muted/30')}>
      <div className="mb-3 flex flex-wrap items-start justify-between gap-2">
        <div>
          <div className="flex items-center gap-2">
            <div className="text-sm font-semibold">{title}</div>
            {titleSuffix && <span className="text-xs text-muted-foreground">{titleSuffix}</span>}
          </div>
          <p className="mt-1 text-xs text-muted-foreground">{description}</p>
        </div>
        <Badge tone={active ? 'success' : 'neutral'}>{active ? '生效中' : '未生效'}</Badge>
      </div>
      {children}
    </section>
  )
}

export function ExternalPoolsConfigPage() {
  const queryClient = useQueryClient()
  const runtimeConfig = useRuntimeConfig()
  const scenarioOptions = useQuery({ queryKey: ['route-scenario-options'], queryFn: getRouteScenarioOptions })
  const routeOptions = scenarioOptions.data?.routes ?? []
  const [savingConfig, setSavingConfig] = useState(false)
  const [configDraft, setConfigDraft] = useState<ExternalPoolsConfig>(defaultExternalPoolsConfig())
  const [modelRulesText, setModelRulesText] = useState('')
  const [pathRulesText, setPathRulesText] = useState('')
  const [retryStatusCodesText, setRetryStatusCodesText] = useState('')
  const [samePoolRetryStatusCodesText, setSamePoolRetryStatusCodesText] = useState('')
  useEffect(() => {
    const externalPools = { ...defaultExternalPoolsConfig(), ...runtimeConfig.data?.externalPools }
    setConfigDraft(externalPools)
    setModelRulesText(joinRules(externalPools.directExternalModelRules))
    setPathRulesText(joinRules(externalPools.directExternalPathRules))
    setRetryStatusCodesText(joinStatusCodeList(externalPools.externalPoolRetryStatusCodes))
    setSamePoolRetryStatusCodesText(joinStatusCodeList(externalPools.externalPoolSamePoolRetryStatusCodes))
  }, [runtimeConfig.data?.externalPools])

  const invalidate = () => { queryClient.invalidateQueries({ queryKey: ['runtime-config'] }) }
  const saveConfig = async () => {
    if (!runtimeConfig.data) return toast.error('运行配置尚未加载')
    setSavingConfig(true)
    try {
      await updateRuntimeConfig({
        ...runtimeConfig.data,
        externalPools: {
          ...configDraft,
          directExternalModelRules: splitRules(modelRulesText),
          directExternalPathRules: splitRules(pathRulesText),
          externalPoolGlobalMaxConcurrentRequests: whole(configDraft.externalPoolGlobalMaxConcurrentRequests),
          externalPoolMaxQueuedRequests: whole(configDraft.externalPoolMaxQueuedRequests),
          externalPoolMaxInputTokens: whole(configDraft.externalPoolMaxInputTokens),
          externalPoolDispatchMaxWaitSecs: whole(configDraft.externalPoolDispatchMaxWaitSecs, 1),
          externalPoolRetryMaxAttempts: whole(configDraft.externalPoolRetryMaxAttempts),
          externalPoolRetryStatusCodes: parseStatusCodeList(retryStatusCodesText),
          externalPoolSamePoolRetryCount: whole(configDraft.externalPoolSamePoolRetryCount),
          externalPoolSamePoolRetryStatusCodes: parseStatusCodeList(samePoolRetryStatusCodesText),
          externalPoolSamePoolRetryDelayMs: whole(configDraft.externalPoolSamePoolRetryDelayMs),
          externalPoolTransientFailurePriorityPenalty: whole(configDraft.externalPoolTransientFailurePriorityPenalty),
          externalPoolTransientFailureCooldownThreshold: whole(configDraft.externalPoolTransientFailureCooldownThreshold),
          externalPoolLocalRescueMaxWaitSecs: whole(configDraft.externalPoolLocalRescueMaxWaitSecs),
          localPoolCircuitWindowSecs: whole(configDraft.localPoolCircuitWindowSecs, 1),
          localPoolCircuitOpenAfterFailures: whole(configDraft.localPoolCircuitOpenAfterFailures, 1),
          localPoolCircuitRequireDistinctCredentials: whole(configDraft.localPoolCircuitRequireDistinctCredentials),
          localPoolCircuitMinRatioPercent: whole(configDraft.localPoolCircuitMinRatioPercent),
          localPoolCircuitOpenSecs: whole(configDraft.localPoolCircuitOpenSecs, 1),
          localPoolCircuitHalfOpenProbes: whole(configDraft.localPoolCircuitHalfOpenProbes, 1),
          externalPoolAutoDisableFailureThreshold: whole(configDraft.externalPoolAutoDisableFailureThreshold, 1),
          externalPoolAutoDisableWindowSecs: whole(configDraft.externalPoolAutoDisableWindowSecs, 1),
          externalPoolAutoDisableDurationSecs: whole(configDraft.externalPoolAutoDisableDurationSecs),
          externalPoolRateLimitCooldownSecs: whole(configDraft.externalPoolRateLimitCooldownSecs, 1),
          externalPoolServerErrorCooldownSecs: whole(configDraft.externalPoolServerErrorCooldownSecs, 1),
          externalPoolNetworkErrorCooldownSecs: whole(configDraft.externalPoolNetworkErrorCooldownSecs, 1),
          externalPoolProtocolErrorCooldownSecs: whole(configDraft.externalPoolProtocolErrorCooldownSecs, 1),
          externalPoolModelUnavailableCooldownMode: configDraft.externalPoolModelUnavailableCooldownMode,
          externalPoolModelUnavailableCooldownSecs: whole(configDraft.externalPoolModelUnavailableCooldownSecs, 1),
          externalPoolRequestTimeoutSecs: whole(configDraft.externalPoolRequestTimeoutSecs),
          externalPoolStreamRequestTimeoutSecs: whole(configDraft.externalPoolStreamRequestTimeoutSecs),
          externalPoolStreamIdleTimeoutSecs: whole(configDraft.externalPoolStreamIdleTimeoutSecs),
          externalPoolStreamFirstOutputTimeoutSecs: whole(configDraft.externalPoolStreamFirstOutputTimeoutSecs),
          externalPoolStreamPreOutputRetryEnabled: Boolean(configDraft.externalPoolStreamPreOutputRetryEnabled),
          externalPoolUsageProjectionUpliftPercent: whole(configDraft.externalPoolUsageProjectionUpliftPercent),
          externalPoolUsageProjectionCostFloorEnabled: Boolean(configDraft.externalPoolUsageProjectionCostFloorEnabled),
          externalPoolUsageProjectionCostFloorMarginPercent: whole(configDraft.externalPoolUsageProjectionCostFloorMarginPercent),
          externalPoolUsageProjectionOutputUpliftMinTokens: whole(configDraft.externalPoolUsageProjectionOutputUpliftMinTokens),
          externalPoolUsageProjectionOutputUpliftPercent: whole(configDraft.externalPoolUsageProjectionOutputUpliftPercent),
          externalPoolUsageDebugEnabled: Boolean(configDraft.externalPoolUsageDebugEnabled),
          externalPoolUsageDebugDir: String(configDraft.externalPoolUsageDebugDir || '').trim(),
          externalPoolUsageDebugMaxBodyBytes: whole(configDraft.externalPoolUsageDebugMaxBodyBytes),
          externalPoolUsageDebugMaxFiles: whole(configDraft.externalPoolUsageDebugMaxFiles),
        },
      })
      toast.success('外部账号策略已保存')
      invalidate()
    } catch (error) {
      toast.error(extractErrorMessage(error))
    } finally {
      setSavingConfig(false)
    }
  }

  // Derived policy flags
  const externalEnabled = configDraft.externalPoolsEnabled
  const directPolicyActive = externalEnabled && configDraft.externalDirectPolicyEnabled
  const fallbackActive = externalEnabled && !directPolicyActive && (
    configDraft.localPoolPreflightEnabled || configDraft.fallbackOnLocalCapacityExhausted ||
    configDraft.fallbackOnSchedulerRedisDegraded ||
    configDraft.fallbackOnNoAvailableCredentials || configDraft.fallbackOnLocalTransientExhausted ||
    configDraft.fallbackOnUnsupportedModel
  )
  const autoDisableActive = externalEnabled && configDraft.externalPoolAutoDisableEnabled
  const waitModeActive = externalEnabled && configDraft.externalPoolCapacityMode === 'wait'
  const localRescueActive = externalEnabled && !directPolicyActive && configDraft.externalPoolLocalRescueEnabled
  const cacheUpliftActive = externalEnabled && configDraft.externalPoolUsageProjectionUpliftPercent > 0
  const outputUpliftActive = externalEnabled
    && configDraft.externalPoolUsageProjectionOutputUpliftMinTokens > 0
    && configDraft.externalPoolUsageProjectionOutputUpliftPercent > 0
  const usageCompensationActive = cacheUpliftActive
    || outputUpliftActive
    || configDraft.externalPoolUsageProjectionCostFloorEnabled
  const usageDebugActive = externalEnabled && configDraft.externalPoolUsageDebugEnabled
  const setCacheUpliftEnabled = (enabled: boolean) =>
    setConfigDraft((prev) => ({ ...prev, externalPoolUsageProjectionUpliftPercent: enabled ? (prev.externalPoolUsageProjectionUpliftPercent || 25) : 0 }))

  const setOutputUpliftEnabled = (enabled: boolean) =>
    setConfigDraft((prev) => ({
      ...prev,
      externalPoolUsageProjectionOutputUpliftMinTokens: enabled ? (prev.externalPoolUsageProjectionOutputUpliftMinTokens || 1000) : 0,
      externalPoolUsageProjectionOutputUpliftPercent: enabled ? (prev.externalPoolUsageProjectionOutputUpliftPercent || 25) : 0,
    }))

  if (runtimeConfig.isLoading) return <LoadingState />
  if (runtimeConfig.isError) return <ErrorState title="外部池配置加载失败" message={extractErrorMessage(runtimeConfig.error)} action={<Button onClick={() => void runtimeConfig.refetch()}>重试</Button>} />
  return (
    <PageContainer>
      <PageHeader title={pageMeta.externalConfig.title} actions={<Button variant="outline" asChild><Link to="/external-pools"><ArrowLeft className="size-4" />返回外部账号</Link></Button>} />
      {/* Policy config section */}
      <SectionCard
        title="外部账号策略"
        actions={
          <Button size="sm" disabled={savingConfig} onClick={saveConfig}>
            <Save className="h-4 w-4" />
            {savingConfig ? '保存中...' : '保存策略'}
          </Button>
        }
      >
        <div className="space-y-5">
          <PolicyBlock title="启用控制" active={externalEnabled} description="关闭后不会进入任何外部账号，请求只走本地账号。">
            <div className="grid gap-3 md:grid-cols-2">
              <ToggleRow label="启用外部账号" checked={configDraft.externalPoolsEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolsEnabled: v }))} />
            </div>
          </PolicyBlock>

          <PolicyBlock
            title="路由策略"
            titleSuffix={!externalEnabled ? '需先启用外部账号' : undefined}
            active={externalEnabled}
            description="控制哪些入口进入本地账号或外部账号。单个账号的规则和整套切换在路由场景页管理。"
          >
            <div className="grid gap-4 lg:grid-cols-2">
              <FormSection title="本地账号路由" description="决定哪些入口允许进入本地账号；其余入口会按外部池策略处理。">
                <div className="grid gap-3 md:grid-cols-2">
                  <SelectBox
                    disabled={!externalEnabled}
                    label="路由模式"
                    value={configDraft.localPoolRouteMode}
                    onChange={(localPoolRouteMode) => setConfigDraft((prev) => ({
                      ...prev,
                      localPoolRouteMode: normalizeExternalPoolRouteMode(localPoolRouteMode),
                    }))}
                  >
                    <SelectItem value="allow_all">全部入口允许进入本地账号</SelectItem>
                    <SelectItem value="allow_list">只允许下列入口进入本地账号</SelectItem>
                    <SelectItem value="deny_list">禁止下列入口进入本地账号</SelectItem>
                  </SelectBox>
                  <div className="min-w-0 space-y-1.5">
                    <div className="text-sm font-medium">路由</div>
                    <RouteSelector
                      routes={routeOptions}
                      value={configDraft.localPoolRouteRules}
                      disabled={!externalEnabled || configDraft.localPoolRouteMode === 'allow_all'}
                      onChange={(localPoolRouteRules) => setConfigDraft((prev) => ({ ...prev, localPoolRouteRules }))}
                    />
                  </div>
                </div>
              </FormSection>

              <FormSection title="外部账号路由" description="决定哪些入口允许进入外部账号；默认允许全部入口。">
                <div className="grid gap-3 md:grid-cols-2">
                  <SelectBox
                    disabled={!externalEnabled}
                    label="路由模式"
                    value={configDraft.externalPoolRouteMode}
                    onChange={(externalPoolRouteMode) => setConfigDraft((prev) => ({
                      ...prev,
                      externalPoolRouteMode: normalizeExternalPoolRouteMode(externalPoolRouteMode),
                    }))}
                  >
                    <SelectItem value="allow_all">全部入口允许进入外部账号</SelectItem>
                    <SelectItem value="allow_list">只允许下列入口进入外部账号</SelectItem>
                    <SelectItem value="deny_list">禁止下列入口进入外部账号</SelectItem>
                  </SelectBox>
                  <div className="min-w-0 space-y-1.5">
                    <div className="text-sm font-medium">路由</div>
                    <RouteSelector
                      routes={routeOptions}
                      value={configDraft.externalPoolRouteRules}
                      disabled={!externalEnabled || configDraft.externalPoolRouteMode === 'allow_all'}
                      onChange={(externalPoolRouteRules) => setConfigDraft((prev) => ({ ...prev, externalPoolRouteRules }))}
                    />
                  </div>
                </div>
              </FormSection>
            </div>
          </PolicyBlock>

          <PolicyBlock
            title="触发条件"
            titleSuffix={!externalEnabled ? '需先启用外部账号' : undefined}
            active={Boolean(fallbackActive || directPolicyActive)}
            description="启用显式直连后，所有请求跳过本地账号，只调度外部账号；关闭后才使用本地优先 fallback。"
          >
            <div className="grid gap-4 lg:grid-cols-2">
              <FormSection title="本地优先" description="先调度本地账号，只有下面情况出现时才转入外部账号。">
                <div className="grid gap-3 sm:grid-cols-2">
                  <ToggleRow disabled={!externalEnabled || directPolicyActive} label="本地容量预检" checked={configDraft.localPoolPreflightEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, localPoolPreflightEnabled: v }))} />
                  <ToggleRow disabled={!externalEnabled || directPolicyActive} label="容量不足时使用外部账号" checked={configDraft.fallbackOnLocalCapacityExhausted} onChange={(v) => setConfigDraft((p) => ({ ...p, fallbackOnLocalCapacityExhausted: v }))} />
                  <ToggleRow disabled={!externalEnabled || directPolicyActive} label="调度 Redis 降级时使用外部账号" checked={configDraft.fallbackOnSchedulerRedisDegraded} onChange={(v) => setConfigDraft((p) => ({ ...p, fallbackOnSchedulerRedisDegraded: v }))} />
                  <ToggleRow disabled={!externalEnabled || directPolicyActive} label="没有可用账号时使用外部账号" checked={configDraft.fallbackOnNoAvailableCredentials} onChange={(v) => setConfigDraft((p) => ({ ...p, fallbackOnNoAvailableCredentials: v }))} />
                  <ToggleRow disabled={!externalEnabled || directPolicyActive} label="本地临时错误过多时使用外部账号" checked={configDraft.fallbackOnLocalTransientExhausted} onChange={(v) => setConfigDraft((p) => ({ ...p, fallbackOnLocalTransientExhausted: v }))} />
                  <ToggleRow disabled={!externalEnabled || directPolicyActive} label="连续失败提前交接" checked={configDraft.localRetryHandoffEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, localRetryHandoffEnabled: v }))} />
                  <label className="space-y-1 text-sm">本地连续失败交接阈值
                    <Input type="number" min={1} max={MAX_LOCAL_RETRY_HANDOFF_FAILURES} value={configDraft.localRetryHandoffAfterFailures}
                      onChange={(event) => setConfigDraft((p) => ({ ...p, localRetryHandoffAfterFailures: Math.max(1, Math.min(MAX_LOCAL_RETRY_HANDOFF_FAILURES, Number(event.target.value) || 2)) }))} />
                  </label>
                  <ToggleRow disabled={!externalEnabled || directPolicyActive} label="模型不支持时使用外部账号" checked={configDraft.fallbackOnUnsupportedModel} onChange={(v) => setConfigDraft((p) => ({ ...p, fallbackOnUnsupportedModel: v }))} />
                </div>
              </FormSection>
              <FormSection title="显式直连" description="开关打开即全量直连外部账号；模型和路径规则只用于细分记录的直连原因。">
                <div className="grid gap-3 sm:grid-cols-2">
                  <ToggleRow disabled={!externalEnabled} label="启用显式直连" checked={configDraft.externalDirectPolicyEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, externalDirectPolicyEnabled: v }))} />
                  <ToggleRow disabled={!directPolicyActive} label="记录本地保护原因" checked={configDraft.directExternalOnLocalMaintenance} onChange={(v) => setConfigDraft((p) => ({ ...p, directExternalOnLocalMaintenance: v }))} />
                </div>
                <div className="mt-3 grid gap-3 sm:grid-cols-2">
                  <TextAreaBox disabled={!directPolicyActive} label="模型原因规则" value={modelRulesText} onChange={setModelRulesText} />
                  <TextAreaBox disabled={!directPolicyActive} label="路径原因规则" value={pathRulesText} onChange={setPathRulesText} />
                </div>
                <div className="mt-3 grid gap-3 md:grid-cols-2 xl:grid-cols-4">
                  <ToggleRow label="启用本地保护统计" checked={configDraft.localPoolCircuitEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, localPoolCircuitEnabled: v }))} />
                  <NumberBox disabled={!configDraft.localPoolCircuitEnabled} label="统计窗口" suffix="秒" value={configDraft.localPoolCircuitWindowSecs} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, localPoolCircuitWindowSecs: v }))} />
                  <NumberBox disabled={!configDraft.localPoolCircuitEnabled} label="至少被风控账号" suffix="个" value={configDraft.localPoolCircuitRequireDistinctCredentials} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, localPoolCircuitRequireDistinctCredentials: v, localPoolCircuitOpenAfterFailures: v }))} />
                  <NumberBox disabled={!configDraft.localPoolCircuitEnabled} label="且占可用账号" suffix="%" value={configDraft.localPoolCircuitMinRatioPercent} min={0} max={100} onChange={(v) => setConfigDraft((p) => ({ ...p, localPoolCircuitMinRatioPercent: v }))} />
                  <NumberBox disabled={!configDraft.localPoolCircuitEnabled} label="暂停时长" suffix="秒" value={configDraft.localPoolCircuitOpenSecs} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, localPoolCircuitOpenSecs: v }))} />
                  <NumberBox disabled={!configDraft.localPoolCircuitEnabled} label="恢复时探测请求" suffix="个" value={configDraft.localPoolCircuitHalfOpenProbes} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, localPoolCircuitHalfOpenProbes: v }))} />
                </div>
              </FormSection>
            </div>
          </PolicyBlock>

          <PolicyBlock
            title="调度策略"
            titleSuffix={!externalEnabled ? '需先启用外部账号' : undefined}
            active={externalEnabled}
            description="控制外部账号自己的并发、排队、重试和超时。"
          >
            <div className="space-y-4">
              <FormSection title="容量与排队" description={waitModeActive ? '外部账号满并发时会等待容量。' : '外部账号满并发时不会排队。'}>
                <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
                  <SelectBox disabled={!externalEnabled} label="满并发处理" value={configDraft.externalPoolCapacityMode} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolCapacityMode: v as ExternalPoolsConfig['externalPoolCapacityMode'] }))}>
                    <SelectItem value="fail_fast">立即失败</SelectItem>
                    <SelectItem value="wait">等待容量</SelectItem>
                  </SelectBox>
                  <NumberBox disabled={!externalEnabled} label="全局并发上限" description="限制同时进行的外部账号请求数；不是 RPM。0 表示不限。" suffix="并发" value={configDraft.externalPoolGlobalMaxConcurrentRequests} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolGlobalMaxConcurrentRequests: v }))} />
                  <NumberBox disabled={!waitModeActive} label="外部池排队上限" description="externalPoolMaxQueuedRequests；只限制外部池 wait 队列，不是本地账号 dispatch 队列。" suffix="请求" value={configDraft.externalPoolMaxQueuedRequests} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolMaxQueuedRequests: v }))} />
                  <NumberBox disabled={!externalEnabled} label="估算输入上限（兼容）" description="保留历史配置；不再作为本地发送前拒绝条件，真实上下文超限以上游响应和请求大小保护为准。" suffix="Token" value={configDraft.externalPoolMaxInputTokens} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolMaxInputTokens: v }))} />
                  <NumberBox disabled={!waitModeActive} label="最大等待" description="必须大于 0；旧配置中的 0 按安全默认值 30 秒处理。" suffix="秒" min={1} value={configDraft.externalPoolDispatchMaxWaitSecs} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolDispatchMaxWaitSecs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="外部池最多尝试" description="含首个账号。0 表示自动换池，连续同类失败时短暂跳过失败备选。1 表示仅尝试一个账号。" suffix="池" value={configDraft.externalPoolRetryMaxAttempts} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolRetryMaxAttempts: v }))} />
                  <ToggleRow label="网络错误跨池重试" description="连接、DNS、超时等没有 HTTP 状态码的错误，是否允许切换其他外部池。" checked={configDraft.externalPoolRetryOnNetworkError} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolRetryOnNetworkError: v }))} />
                  <ToggleRow label="协议错误跨池重试" description="成功状态码但返回错误信封或协议污染时，是否允许切换其他外部池。" checked={configDraft.externalPoolRetryOnProtocolError} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolRetryOnProtocolError: v }))} />
                  <TextAreaBox disabled={!externalEnabled} label="跨池重试状态码" value={retryStatusCodesText} onChange={setRetryStatusCodesText} />
                  <NumberBox disabled={!externalEnabled} label="同池重试次数" description="0 关闭。开启后，命中可重试状态码时在同一账号最多重试 1 次。自动换池模式下，连续同类失败会暂停同池重试。" suffix="次" value={configDraft.externalPoolSamePoolRetryCount} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolSamePoolRetryCount: v }))} />
                  <NumberBox disabled={!externalEnabled || configDraft.externalPoolSamePoolRetryCount <= 0} label="同池重试间隔" suffix="毫秒" value={configDraft.externalPoolSamePoolRetryDelayMs} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolSamePoolRetryDelayMs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="失败池临时降权" description="每个瞬态失败窗口内的失败次数都会临时增加有效优先级；默认 20，可让优先级 1 的故障池让位给 10/20 的健康池，0 表示关闭。" suffix="优先级" min={0} value={configDraft.externalPoolTransientFailurePriorityPenalty} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolTransientFailurePriorityPenalty: v }))} />
                  <NumberBox disabled={!externalEnabled} label="连续失败计数（兼容）" description="保留旧配置字段；普通瞬态失败只降低调度优先级，不会触发池级冷却。池级冷却仅用于模型不可用、端点错误或自动禁用等极端状态。" suffix="次" min={0} value={configDraft.externalPoolTransientFailureCooldownThreshold} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolTransientFailureCooldownThreshold: v }))} />
                  <TextAreaBox disabled={!externalEnabled || configDraft.externalPoolSamePoolRetryCount <= 0} label="同池重试状态码" value={samePoolRetryStatusCodesText} onChange={setSamePoolRetryStatusCodesText} />
                </div>
              </FormSection>
              <FormSection title="冷却与超时">
                <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
                  <NumberBox disabled={!externalEnabled} label="429 冷却" suffix="秒" value={configDraft.externalPoolRateLimitCooldownSecs} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolRateLimitCooldownSecs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="5xx 冷却" suffix="秒" value={configDraft.externalPoolServerErrorCooldownSecs} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolServerErrorCooldownSecs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="网络错误冷却" suffix="秒" value={configDraft.externalPoolNetworkErrorCooldownSecs} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolNetworkErrorCooldownSecs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="协议/认证冷却" suffix="秒" value={configDraft.externalPoolProtocolErrorCooldownSecs} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolProtocolErrorCooldownSecs: v }))} />
                  <SelectBox disabled={!externalEnabled} label="模型不可用冷却范围" value={configDraft.externalPoolModelUnavailableCooldownMode} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolModelUnavailableCooldownMode: v as ExternalPoolsConfig['externalPoolModelUnavailableCooldownMode'] }))}>
                    <SelectItem value="model">仅当前模型</SelectItem>
                    <SelectItem value="pool">整个外部账号</SelectItem>
                    <SelectItem value="disabled">不写冷却</SelectItem>
                  </SelectBox>
                  <NumberBox disabled={!externalEnabled || configDraft.externalPoolModelUnavailableCooldownMode === 'disabled'} label="模型不可用冷却" suffix="秒" value={configDraft.externalPoolModelUnavailableCooldownSecs} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolModelUnavailableCooldownSecs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="非流式总超时" suffix="秒" value={configDraft.externalPoolRequestTimeoutSecs} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolRequestTimeoutSecs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="流式总超时" suffix="秒" value={configDraft.externalPoolStreamRequestTimeoutSecs} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolStreamRequestTimeoutSecs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="流式空闲超时" suffix="秒" value={configDraft.externalPoolStreamIdleTimeoutSecs} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolStreamIdleTimeoutSecs: v }))} />
                  <NumberBox disabled={!externalEnabled} label="首个输出超时" suffix="秒" value={configDraft.externalPoolStreamFirstOutputTimeoutSecs} onChange={(v) => setConfigDraft((prev) => ({ ...prev, externalPoolStreamFirstOutputTimeoutSecs: v }))} />
                  <ToggleRow disabled={!externalEnabled} label="流式首输出前错误换池" description="stream 已返回 200 但还没提交 content、thinking 或 tool_use 前遇到 error、断流、EOF 或空闲超时时，允许在外部账号内换池。" checked={configDraft.externalPoolStreamPreOutputRetryEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolStreamPreOutputRetryEnabled: v }))} />
                </div>
              </FormSection>
              <FormSection title="流式 SSE 默认转发" description="作为外部账号默认值；单个外部账号仍可在编辑弹窗中覆盖。">
                <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
                  <SelectBox
                    disabled={!externalEnabled}
                    label="SSE 默认转发"
                    value={configDraft.externalPoolStreamResponseMode}
                    onChange={(v) => setConfigDraft((p) => ({
                      ...p,
                      externalPoolStreamResponseMode: v as ExternalPoolsConfig['externalPoolStreamResponseMode'],
                    }))}
                  >
                    <SelectItem value="event_passthrough">SSE 事件级透传</SelectItem>
                  </SelectBox>
                </div>
              </FormSection>
              <FormSection title="外部账号失败后回本地" description="仅对本地优先 fallback 到外部账号的请求生效；显式直连开启时不会回本地。">
                <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
                  <ToggleRow disabled={!externalEnabled || directPolicyActive} label="启用回本地" checked={configDraft.externalPoolLocalRescueEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolLocalRescueEnabled: v }))} />
                  <ToggleRow disabled={!localRescueActive} label="429 时回本地" checked={configDraft.externalPoolLocalRescueOnRateLimit} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolLocalRescueOnRateLimit: v }))} />
                  <ToggleRow disabled={!localRescueActive} label="超时时回本地" checked={configDraft.externalPoolLocalRescueOnTimeout} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolLocalRescueOnTimeout: v }))} />
                  <ToggleRow disabled={!localRescueActive} label="容量失败回本地" checked={configDraft.externalPoolLocalRescueOnCapacity} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolLocalRescueOnCapacity: v }))} />
                  <NumberBox disabled={!localRescueActive} label="回本地最多等待" suffix="秒" value={configDraft.externalPoolLocalRescueMaxWaitSecs} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolLocalRescueMaxWaitSecs: v }))} />
                </div>
              </FormSection>
            </div>
          </PolicyBlock>

          <PolicyBlock
            title="自动禁用"
            titleSuffix={!externalEnabled ? '需先启用外部账号' : undefined}
            active={autoDisableActive}
            description="自动禁用只作用于外部账号本身；单个外部账号可选择继承、强制启用或关闭。"
          >
            <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
              <ToggleRow disabled={!externalEnabled} label="启用自动禁用" checked={configDraft.externalPoolAutoDisableEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableEnabled: v }))} />
              <ToggleRow disabled={!autoDisableActive} label="认证错误" checked={configDraft.externalPoolAutoDisableOnAuthError} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableOnAuthError: v }))} />
              <ToggleRow disabled={!autoDisableActive} label="安全锁定" checked={configDraft.externalPoolAutoDisableOnSecurityLock} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableOnSecurityLock: v }))} />
              <ToggleRow disabled={!autoDisableActive} label="额度耗尽" checked={configDraft.externalPoolAutoDisableOnQuotaExhausted} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableOnQuotaExhausted: v }))} />
              <ToggleRow disabled={!autoDisableActive} label="配置错误" checked={configDraft.externalPoolAutoDisableOnMisconfiguredEndpoint} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableOnMisconfiguredEndpoint: v }))} />
              <ToggleRow disabled={!autoDisableActive} label="通道禁用" checked={configDraft.externalPoolAutoDisableOnChannelDisabled} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableOnChannelDisabled: v }))} />
              <NumberBox disabled={!autoDisableActive} label="触发阈值" suffix="次" value={configDraft.externalPoolAutoDisableFailureThreshold} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableFailureThreshold: v }))} />
              <NumberBox disabled={!autoDisableActive} label="统计窗口" suffix="秒" value={configDraft.externalPoolAutoDisableWindowSecs} min={1} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableWindowSecs: v }))} />
              <NumberBox disabled={!autoDisableActive} label="禁用时长" suffix="秒" value={configDraft.externalPoolAutoDisableDurationSecs} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolAutoDisableDurationSecs: v }))} />
            </div>
          </PolicyBlock>

          <PolicyBlock
            title="用量补偿"
            titleSuffix={!externalEnabled ? '需先启用外部账号' : undefined}
            active={externalEnabled && usageCompensationActive}
            description={'仅对下游 usage 口径为“按当前入口路径整理 usage”的外部账号生效；选择“透传上游 usage”的账号不受影响。'}
          >
            <div className="space-y-4">
              <FormSection title="成本底线" description="用最终返回给调用方的 usage 覆盖原始上游成本；有上游缓存证据时优先补缓存字段，并遵守当前路径上限。">
                <div className="grid gap-3 sm:grid-cols-2">
                  <ToggleRow disabled={!externalEnabled} label="启用成本底线" checked={Boolean(configDraft.externalPoolUsageProjectionCostFloorEnabled)} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageProjectionCostFloorEnabled: v }))} />
                  <NumberBox disabled={!externalEnabled || !configDraft.externalPoolUsageProjectionCostFloorEnabled} label="成本补齐余量" suffix="%" min={0} value={configDraft.externalPoolUsageProjectionCostFloorMarginPercent} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageProjectionCostFloorMarginPercent: v }))} />
                </div>
              </FormSection>
              <div className="grid gap-4 lg:grid-cols-2">
                <FormSection title="缓存读写补偿">
                  <div className="grid gap-3 sm:grid-cols-2">
                    <ToggleRow disabled={!externalEnabled} label="启用缓存补偿" checked={cacheUpliftActive} onChange={setCacheUpliftEnabled} />
                    <NumberBox disabled={!cacheUpliftActive} label="放大百分比" suffix="%" value={configDraft.externalPoolUsageProjectionUpliftPercent} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageProjectionUpliftPercent: v }))} />
                  </div>
                </FormSection>
                <FormSection title="输出用量补偿">
                  <div className="grid gap-3 sm:grid-cols-3">
                    <ToggleRow disabled={!externalEnabled} label="启用输出补偿" checked={outputUpliftActive} onChange={setOutputUpliftEnabled} />
                    <NumberBox disabled={!outputUpliftActive} label="输出阈值" suffix="Token" value={configDraft.externalPoolUsageProjectionOutputUpliftMinTokens} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageProjectionOutputUpliftMinTokens: v }))} />
                    <NumberBox disabled={!outputUpliftActive} label="放大百分比" suffix="%" value={configDraft.externalPoolUsageProjectionOutputUpliftPercent} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageProjectionOutputUpliftPercent: v }))} />
                  </div>
                </FormSection>
              </div>
            </div>
          </PolicyBlock>

          <PolicyBlock
            title="诊断记录"
            titleSuffix={!externalEnabled ? '需先启用外部账号' : undefined}
            active={usageDebugActive}
            description="临时保存外部池上游原始响应/SSE usage 样本、请求关联信息和本系统解析结果；用于排查 output_tokens 为 0 等异常。"
          >
            <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
              <ToggleRow disabled={!externalEnabled} label="启用 usage 原始数据诊断" checked={configDraft.externalPoolUsageDebugEnabled} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageDebugEnabled: v }))} />
              <TextBox className="xl:col-span-3" disabled={!usageDebugActive} label="诊断目录" description="容器内路径；记录失败只写服务日志，不影响请求。" value={configDraft.externalPoolUsageDebugDir} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageDebugDir: v }))} />
              <NumberBox disabled={!usageDebugActive} label="单条原始片段上限" suffix="Bytes" value={configDraft.externalPoolUsageDebugMaxBodyBytes} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageDebugMaxBodyBytes: v }))} />
              <NumberBox disabled={!usageDebugActive} label="最多诊断文件" suffix="个" value={configDraft.externalPoolUsageDebugMaxFiles} onChange={(v) => setConfigDraft((p) => ({ ...p, externalPoolUsageDebugMaxFiles: v }))} />
            </div>
          </PolicyBlock>
        </div>
      </SectionCard>

    </PageContainer>
  )
}
