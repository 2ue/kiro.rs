import { useEffect, useState } from 'react'
import { ArrowDown, ArrowUp, Check, Pin, RefreshCw, RotateCcw, X } from 'lucide-react'
import { toast } from 'sonner'
import { Button, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue, Switch } from '@/components/ui'
import { extractErrorMessage } from '@/lib/utils'
import {
  useApplyKiroClientVersion,
  useCheckKiroClientVersion,
  usePinKiroClientVersion,
  useRollbackKiroClientVersion,
} from '@/hooks/use-credentials'
import type { KiroAgentModeStrategy, KiroVersionLifecycleSnapshot, RuntimeConfig } from '@/types/api'

type EndpointOption = {
  value: string
  label: string
  desc: string
  family: 'cli' | 'ide' | 'compat'
}

const ENDPOINT_OPTIONS: EndpointOption[] = [
  { value: 'cli-responses', label: 'CLI · 最新 /v1/responses', desc: 'runtime.{region}.kiro.dev/v1/responses，KIRO_CLI 身份 + SSE', family: 'cli' },
  { value: 'cli', label: 'CLI · 旧版', desc: 'runtime.{region}.kiro.dev 根路径，conversationState + AWS Event Stream', family: 'cli' },
  { value: 'ide-responses', label: 'IDE · 最新 /v1/responses', desc: '同一 /v1/responses 端点，AI_EDITOR 身份 + SSE', family: 'ide' },
  { value: 'ide', label: 'IDE · 旧版', desc: 'q.{region}.amazonaws.com/generateAssistantResponse，conversationState', family: 'ide' },
  { value: 'responses', label: 'Responses 兼容', desc: '按凭据类型自动选 CLI / IDE 身份', family: 'compat' },
  { value: 'runtime', label: 'Runtime 兼容', desc: 'runtime.{region}.kiro.dev/generateAssistantResponse', family: 'compat' },
  { value: 'codewhisperer', label: 'CodeWhisperer 兼容', desc: 'codewhisperer / q 域名 generateAssistantResponse', family: 'compat' },
  { value: 'amazonq', label: 'Amazon Q 兼容', desc: 'q 域名 SendMessage 兼容路由', family: 'compat' },
]

const FALLBACK_ENDPOINTS = ENDPOINT_OPTIONS.filter((item) => item.value !== 'cli' && item.value !== 'ide')

const PROTOCOL_CHOICES = [
  {
    value: 'cli-responses', family: 'cli', versionKey: 'cliProtocolVersion', versionValue: 'responses',
    label: 'CLI · 最新 /v1/responses', desc: 'runtime.{region}.kiro.dev/v1/responses，KIRO_CLI 身份 + SSE',
  },
  {
    value: 'cli', family: 'cli', versionKey: 'cliProtocolVersion', versionValue: 'legacy',
    label: 'CLI · 旧版', desc: 'runtime.{region}.kiro.dev 根路径，conversationState + AWS Event Stream',
  },
  {
    value: 'ide-responses', family: 'ide', versionKey: 'ideProtocolVersion', versionValue: 'responses',
    label: 'IDE · 最新 /v1/responses', desc: '同一 /v1/responses 端点，AI_EDITOR 身份 + SSE',
  },
  {
    value: 'ide', family: 'ide', versionKey: 'ideProtocolVersion', versionValue: 'legacy',
    label: 'IDE · 旧版', desc: 'q.{region}.amazonaws.com/generateAssistantResponse，conversationState',
  },
] as const

function sourceLabel(source: string): string {
  if (source === 'pinned') return '固定'
  if (source === 'applied' || source === 'auto' || source === 'auto_applied') return '已应用'
  return '配置'
}

function formatCheckedAt(value?: string | null): string {
  if (!value) return '尚未检查'
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString()
}

function resolveDefaultEndpoint(draft: RuntimeConfig): string {
  const endpoint = (draft.defaultEndpoint || 'cli').trim()
  if (endpoint === 'cli') {
    return (draft.cliProtocolVersion || 'responses').toLowerCase() === 'legacy' ? 'cli' : 'cli-responses'
  }
  if (endpoint === 'ide') {
    return (draft.ideProtocolVersion || 'legacy').toLowerCase() === 'responses' ? 'ide-responses' : 'ide'
  }
  return endpoint
}

function endpointLabelOf(value: string): string {
  return ENDPOINT_OPTIONS.find((item) => item.value === value)?.label ?? value
}

function OptionCard({
  active,
  title,
  desc,
  onClick,
}: {
  active: boolean
  title: string
  desc: string
  onClick: () => void
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className={`rounded-md border px-3 py-2 text-left transition-colors ${
        active ? 'border-primary bg-primary/10 text-foreground' : 'border-border bg-background hover:bg-muted/40'
      }`}
    >
      <div className="flex items-center gap-2 text-sm font-medium">
        <span
          className={`inline-flex h-3.5 w-3.5 items-center justify-center rounded-full border ${
            active ? 'border-primary' : 'border-muted-foreground/50'
          }`}
        >
          {active && <span className="h-2 w-2 rounded-full bg-primary" />}
        </span>
        {title}
      </div>
      <div className="mt-1 pl-5 text-xs leading-5 text-muted-foreground">{desc}</div>
    </button>
  )
}

export function VersionEndpointSection({
  draft,
  setConfig,
  onLifecycle,
}: {
  draft: RuntimeConfig
  setConfig: <K extends keyof RuntimeConfig>(key: K) => (value: RuntimeConfig[K]) => void
  onLifecycle: (snapshot: KiroVersionLifecycleSnapshot) => void
}) {
  const lifecycle = draft.kiroVersionLifecycle
  const [pinVersion, setPinVersion] = useState(lifecycle.activeVersion)
  const [endpointToAdd, setEndpointToAdd] = useState('')
  const check = useCheckKiroClientVersion()
  const apply = useApplyKiroClientVersion()
  const pin = usePinKiroClientVersion()
  const rollback = useRollbackKiroClientVersion()
  const busy = check.isPending || apply.isPending || pin.isPending || rollback.isPending

  useEffect(() => {
    setPinVersion(lifecycle.activeVersion)
  }, [lifecycle.activeVersion])

  const run = async (
    action: () => Promise<KiroVersionLifecycleSnapshot>,
    success: string,
  ) => {
    try {
      const result = await action()
      onLifecycle(result)
      toast.success(success)
    } catch (error) {
      toast.error(`版本操作失败: ${extractErrorMessage(error)}`)
    }
  }

  const candidate = lifecycle.candidateVersion
  const canApply = Boolean(candidate && candidate !== lifecycle.activeVersion)
  const resolvedEndpoint = resolveDefaultEndpoint(draft)
  const fallbackOrder = draft.kiroEndpointFallbackOrder ?? []

  return (
    <div className="space-y-5">
      <section className="space-y-4 rounded-lg border bg-muted/10 p-4">
        <div>
          <div className="text-sm font-semibold">全局默认路线（未指定端点的凭据走这里）</div>
          <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
            决定凭据未显式指定端点时走哪套协议，四选一，选完即生效。凭据卡片里的「请求端点」优先于这里的全局设置。
          </div>
        </div>
        <div className="grid gap-2 sm:grid-cols-2">
          {PROTOCOL_CHOICES.map((choice) => (
            <OptionCard
              key={choice.value}
              active={resolvedEndpoint === choice.value}
              title={choice.label}
              desc={choice.desc}
              onClick={() => {
                setConfig('defaultEndpoint')(choice.family)
                setConfig(choice.versionKey)(choice.versionValue as RuntimeConfig['cliProtocolVersion'] & RuntimeConfig['ideProtocolVersion'])
              }}
            />
          ))}
        </div>
        <div className="rounded-md border bg-background px-3 py-2 text-xs leading-5 text-muted-foreground">
          <div className="font-medium text-foreground">凭据类型与端点绑定（服务端强制校验）</div>
          <div className="mt-1">API Key 凭据（ksk_ 开头）只能走 <code>cli-responses</code> 和 <code>cli</code> 两个端点。</div>
          <div className="mt-1">OAuth 凭据（Builder ID / IDC / 外部 IdP）可用除 <code>cli</code> 之外的全部端点：<code>cli-responses</code>、<code>ide-responses</code>、<code>ide</code> 和四个兼容端点。</div>
          <div className="mt-1">凭据未显式指定端点时，按上表绑定使用此处的全局默认。</div>
        </div>
      </section>

      <section className="space-y-4 rounded-lg border bg-muted/10 p-4">
        <div>
          <div className="text-sm font-semibold">单账号覆盖说明</div>
          <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
            每个凭据可在凭据编辑里单独指定端点（留空跟随全局）。API Key 凭据默认 <code>cli-responses</code>；OAuth 凭据留空时跟随全局默认端点。凭据级设置优先于全局端点与协议版本。
          </div>
        </div>
      </section>

      <section className="space-y-4 rounded-lg border bg-muted/10 p-4">
        <div className="space-y-2 border-t pt-3 first:border-t-0 first:pt-0">
          <div className="text-sm font-semibold">Kiro 工作模式</div>
          <Select value={draft.kiroAgentModeStrategy} onValueChange={(v) => setConfig('kiroAgentModeStrategy')(v as KiroAgentModeStrategy)}>
            <SelectTrigger size="sm" className="w-60"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="vibe">Vibe</SelectItem>
              <SelectItem value="spec">Spec</SelectItem>
              <SelectItem value="auto">自动</SelectItem>
            </SelectContent>
          </Select>
          <div className="text-xs leading-5 text-muted-foreground">
            {draft.kiroAgentModeStrategy === 'auto'
              ? '根据请求内容自动选择工作方式。'
              : draft.kiroAgentModeStrategy === 'spec'
                ? '偏向规格化流程，适合明确需求和分步骤实现。'
                : '偏向自由对话流程，适合快速探索和直接执行。'}
          </div>
        </div>
        <div className="flex items-start justify-between gap-4 border-t pt-3">
          <div>
            <div className="text-sm font-semibold">对话改走 Kiro 新域名</div>
            <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
              默认关闭。打开后 IDE 端点的对话和联网搜索改发到 runtime.{'{'}区域{'}'}.kiro.dev，请求头不变；模型列表、额度查询、令牌刷新不受影响。注意：实测 FREE 账号打开后对话全部被新域名限流（429），打开前请先用自己的账号小范围验证。
            </div>
          </div>
          <Switch checked={draft.kiroRuntimeDomainEnabled} onCheckedChange={setConfig('kiroRuntimeDomainEnabled')} />
        </div>
        <div className="flex items-start justify-between gap-4 border-t pt-3">
          <div>
            <div className="text-sm font-semibold">单账号画像自洽校验</div>
            <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
              默认关闭。打开后，凭据编辑里单独填写的 Kiro 版本 / 系统版本串会先做自洽校验：Kiro 版本必须在已核实的 streaming SDK 配对表里，系统版本串必须是「OS#版本号」形态（如 win32#10.0.22631）。校验不通过的覆盖项回退全局值并在日志与账号画像快照里留痕；关闭时按原行为放行。
            </div>
          </div>
          <Switch checked={draft.profileSelfConsistencyEnabled} onCheckedChange={setConfig('profileSelfConsistencyEnabled')} />
        </div>
      </section>

      <section className="space-y-4 rounded-lg border bg-muted/10 p-4">
        <div>
          <div className="text-sm font-semibold">故障兜底链（仅端点故障时同账号内切备用通道，不是选主路线）</div>
          <div className="mt-1 text-xs leading-5 text-muted-foreground">
            这不是选主路线：仅在确认是 endpoint 或 host 故障、且候选端点支持当前认证类型时，在同一账号内尝试下一端点。账号鉴权、额度、风控和普通 429 仍交给账号调度。
          </div>
        </div>
        <div className="flex items-start justify-between gap-4">
          <div>
            <div className="text-sm font-semibold">启用同账号端点 fallback</div>
            <div className="mt-1 text-xs leading-5 text-muted-foreground">关闭时保持账号原端点行为。当前支持的候选由服务端 registry 校验。</div>
          </div>
          <Switch checked={draft.kiroEndpointFallbackEnabled} onCheckedChange={setConfig('kiroEndpointFallbackEnabled')} />
        </div>
        <div className="space-y-2">
          <div className="text-sm font-semibold">候选端点顺序</div>
          <div className="space-y-1.5">
            {fallbackOrder.map((endpoint, index) => (
              <div key={endpoint} className="flex items-center gap-2 rounded-md border bg-background px-2 py-1.5">
                <span className="w-6 text-center text-xs tabular-nums text-muted-foreground">{index + 1}</span>
                <span className="min-w-0 flex-1 text-sm">{endpointLabelOf(endpoint)}</span>
                <Button size="icon-xs" variant="ghost" title="上移" disabled={!draft.kiroEndpointFallbackEnabled || index === 0} onClick={() => {
                  const order = [...fallbackOrder]
                  ;[order[index - 1], order[index]] = [order[index]!, order[index - 1]!]
                  setConfig('kiroEndpointFallbackOrder')(order)
                }}><ArrowUp /></Button>
                <Button size="icon-xs" variant="ghost" title="下移" disabled={!draft.kiroEndpointFallbackEnabled || index === fallbackOrder.length - 1} onClick={() => {
                  const order = [...fallbackOrder]
                  ;[order[index], order[index + 1]] = [order[index + 1]!, order[index]!]
                  setConfig('kiroEndpointFallbackOrder')(order)
                }}><ArrowDown /></Button>
                <Button size="icon-xs" variant="ghost" title="移除" disabled={!draft.kiroEndpointFallbackEnabled} onClick={() => setConfig('kiroEndpointFallbackOrder')(fallbackOrder.filter((name) => name !== endpoint))}><X /></Button>
              </div>
            ))}
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <Select value={endpointToAdd} onValueChange={setEndpointToAdd} disabled={!draft.kiroEndpointFallbackEnabled || fallbackOrder.length >= FALLBACK_ENDPOINTS.length}>
              <SelectTrigger className="h-8 w-60"><SelectValue placeholder="添加候选端点" /></SelectTrigger>
              <SelectContent>
                {FALLBACK_ENDPOINTS.filter((item) => !fallbackOrder.includes(item.value)).map((item) => <SelectItem key={item.value} value={item.value}>{item.label} · {item.value}</SelectItem>)}
              </SelectContent>
            </Select>
            <Button size="sm" variant="outline" disabled={!draft.kiroEndpointFallbackEnabled || !endpointToAdd} onClick={() => {
              if (fallbackOrder.includes(endpointToAdd)) return
              setConfig('kiroEndpointFallbackOrder')([...fallbackOrder, endpointToAdd])
              setEndpointToAdd('')
            }}>添加</Button>
          </div>
          <div className="text-xs leading-5 text-muted-foreground">候选必须支持当前凭据认证类型：API Key 账号只能走 CLI 族端点，OAuth 账号只能走 IDE 族与兼容端点。</div>
        </div>
      </section>

      <section className="space-y-4 rounded-lg border bg-muted/10 p-4">
        <div>
          <div className="text-sm font-semibold">狂暴模式与端点轮换</div>
          <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
            狂暴模式按「账号 × Region × 轮次」轮换；协议端点 fallback 独立于狂暴模式，仅在确认是端点或 host 故障时在同一账号内切换。两者可同时开启。
          </div>
        </div>
        <div className="flex items-start justify-between gap-4">
          <div>
            <div className="text-sm font-semibold">狂暴模式（429 暴力轮换）</div>
            <div className="mt-1 text-xs leading-5 text-muted-foreground">仅作用于本地账号。普通 429 优先换号重试，账号池耗尽后进入下一轮；风控型 429 与带 Retry-After 的 429 不受影响。</div>
          </div>
          <Switch checked={draft.localBerserkModeEnabled} onCheckedChange={setConfig('localBerserkModeEnabled')} />
        </div>
        <div className="grid gap-3 sm:grid-cols-2">
          <div className="space-y-1.5">
            <div className="text-xs font-medium text-muted-foreground">最多轮换轮数（1-10）</div>
            <Input
              type="number"
              min={1}
              max={10}
              disabled={!draft.localBerserkModeEnabled}
              value={draft.localBerserkMaxRounds}
              onChange={(event) => setConfig('localBerserkMaxRounds')(Math.min(10, Math.max(1, Number(event.target.value) || 1)))}
            />
          </div>
          <div className="space-y-1.5">
            <div className="text-xs font-medium text-muted-foreground">轮次间隔（毫秒，0-60000）</div>
            <Input
              type="number"
              min={0}
              max={60000}
              disabled={!draft.localBerserkModeEnabled}
              value={draft.localBerserkRoundDelayMs}
              onChange={(event) => setConfig('localBerserkRoundDelayMs')(Math.min(60000, Math.max(0, Number(event.target.value) || 0)))}
            />
          </div>
        </div>
        <div className="flex items-start justify-between gap-4 border-t pt-3">
          <div>
            <div className="text-sm font-semibold">跨 Region 轮换</div>
            <div className="mt-1 text-xs leading-5 text-muted-foreground">同一协议端点按账号 Region 在 us-east-1 / eu-central-1 间尝试；与协议端点 fallback 分开生效。</div>
          </div>
          <Switch checked={draft.kiroUpstreamRegionRotationEnabled} onCheckedChange={setConfig('kiroUpstreamRegionRotationEnabled')} />
        </div>
        <div className="flex items-start justify-between gap-4">
          <div>
            <div className="text-sm font-semibold">允许 Profile ARN 跨 Region</div>
            <div className="mt-1 text-xs leading-5 text-muted-foreground">仅当跨 Region 轮换开启时生效；允许使用与 Profile ARN 所在 Region 不同的候选。</div>
          </div>
          <Switch
            checked={draft.kiroRegionProfileArnMismatchAllowed}
            disabled={!draft.kiroUpstreamRegionRotationEnabled}
            onCheckedChange={setConfig('kiroRegionProfileArnMismatchAllowed')}
          />
        </div>
      </section>

      <section className="space-y-3 rounded-lg border bg-muted/10 p-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <div className="text-sm font-semibold">Kiro 客户端版本生命周期</div>
            <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
              自动检查只读取官方版本并保存 candidate，不会自动替换 active。关闭检查也不会回退已应用版本；应用或固定版本后，可用回退按钮返回上一个版本。
            </div>
          </div>
          <Button
            size="sm"
            variant="outline"
            disabled={busy}
            onClick={() => void run(() => check.mutateAsync(), '已读取官方版本 candidate')}
          >
            <RefreshCw className={check.isPending ? 'animate-spin' : ''} />
            立即检查
          </Button>
        </div>
        <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <div className="rounded-md border bg-background p-3">
            <div className="text-[11px] text-muted-foreground">当前生效</div>
            <div className="mt-1 font-mono text-sm">{lifecycle.activeVersion}</div>
            <div className="mt-1 text-xs text-muted-foreground">来源：{sourceLabel(lifecycle.activeSource)}</div>
          </div>
          <div className="rounded-md border bg-background p-3">
            <div className="text-[11px] text-muted-foreground">配置版本</div>
            <div className="mt-1 font-mono text-sm">{lifecycle.configuredVersion}</div>
          </div>
          <div className="rounded-md border bg-background p-3">
            <div className="text-[11px] text-muted-foreground">candidate</div>
            <div className="mt-1 font-mono text-sm">{candidate || '-'}</div>
            <div className="mt-1 text-xs text-muted-foreground">检查：{formatCheckedAt(lifecycle.checkedAt)}</div>
          </div>
          <div className="rounded-md border bg-background p-3">
            <div className="text-[11px] text-muted-foreground">上一个版本</div>
            <div className="mt-1 font-mono text-sm">{lifecycle.previousVersion || '-'}</div>
            {lifecycle.lastError && <div className="mt-1 truncate text-xs text-destructive" title={lifecycle.lastError}>{lifecycle.lastError}</div>}
          </div>
        </div>
        <div className="flex flex-wrap items-end gap-2">
          <Button
            size="sm"
            disabled={!canApply || busy}
            onClick={() => void run(() => apply.mutateAsync(undefined), `已应用 ${candidate}`)}
          >
            <Check />
            应用 candidate
          </Button>
          <div className="flex min-w-[15rem] flex-1 items-center gap-2 sm:flex-none">
            <Input
              aria-label="固定 Kiro 客户端版本"
              className="h-8 font-mono text-xs"
              value={pinVersion}
              onChange={(event) => setPinVersion(event.target.value)}
              placeholder="例如 0.11.107"
            />
            <Button
              size="sm"
              variant="outline"
              disabled={!pinVersion.trim() || busy}
              onClick={() => void run(() => pin.mutateAsync(pinVersion.trim()), `已固定 ${pinVersion.trim()}`)}
            >
              <Pin />
              固定
            </Button>
          </div>
          <Button
            size="sm"
            variant="outline"
            disabled={!lifecycle.previousVersion || busy}
            onClick={() => void run(() => rollback.mutateAsync(), '已回退到上一个版本')}
          >
            <RotateCcw />
            回退
          </Button>
        </div>
        <div className="flex items-center justify-between gap-4 border-t pt-3">
          <div>
            <div className="text-sm font-semibold">自动检查版本</div>
            <div className="mt-1 text-xs leading-5 text-muted-foreground">每 12 小时发现 candidate。保存后后台生效，active 仍需显式应用。</div>
          </div>
          <Switch checked={draft.kiroVersionAutoSyncEnabled} onCheckedChange={setConfig('kiroVersionAutoSyncEnabled')} />
        </div>
      </section>
    </div>
  )
}
