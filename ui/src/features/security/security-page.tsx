import { accessRoutePrefix, clientAccessExamples, DEFAULT_ACCESS_PREFIXES } from "./client-access"
import { routePlatform } from "@/features/routes/route-platforms"
import { PlatformBadge } from "@/features/shared/platform-filter"
import { displayRoutePrefix, routeCustomName } from "@/features/routes/route-utils"
import { useAccessKeys, useRequestKeyUsageLimits } from '@/hooks/use-security'
import { createRequestApiKey,deleteRequestApiKey,resetRequestKeyUsage,updateAdminApiKey,updateRequestApiKey } from '@/api/security'
import {
Callout,
ErrorState,
LoadingState,
PageContainer,
PageHeader,
SectionCard,
ToolbarSearch,
useConfirm,
} from '@/components/patterns'
import {
Badge,
Button,
Checkbox,
Dialog,
DialogBody,
DialogContent,
DialogDescription,
DialogFooter,
DialogHeader,
DialogTitle,
Input,
Select,
SelectContent,
SelectItem,
SelectTrigger,
SelectValue,
Spinner,
Switch,
Tooltip,
} from '@/components/ui'
import { useRoutes } from '@/hooks/use-routes'
import { formatDate, formatNumber } from '@/lib/format'
import { storage } from '@/lib/storage'
import { extractErrorMessage } from '@/lib/utils'
import { SEARCH_THRESHOLD, matchesQuery } from '@/lib/select-search'
import type {
AccessKeysResponse,
KeyLimitMetric,
KeyLimitPeriod,
KeyUsageLimit,
RequestAdmissionConfig,
RequestApiKeyItem,
RequestKeyUsageLimitItem,
} from '@/types/api'
import {
Copy,
Edit3,
Eye,
EyeOff,
KeyRound,
Plus,
RotateCcw,
Save,
Trash2,
Wand2,
X,
} from 'lucide-react'
import { useEffect,useState } from 'react'
import { toast } from 'sonner'
import {
METRIC_OPTIONS,
PERIOD_OPTIONS,
formatLimitValue,
metricLabel,
nextDraft,
parseDrafts,
periodLabel,
toDrafts,
usageView,
type LimitDraft,
} from './key-limits'

interface RequestKeyPolicyDraft {
  allowedRoutes: string[]
  apiKey: string
  name: string
  enabled: boolean
  requestAdmission: RequestAdmissionConfig
  usageLimits: KeyUsageLimit[]
}

const DEFAULT_REQUEST_ADMISSION: RequestAdmissionConfig = {
  rpm: 300,
  maxConcurrentRequests: 32,
  maxQueuedRequests: 64,
  queueTimeoutMs: 1000,
}

// ─── 工具 ──────────────────────────────────────────────────────────────────────

const REQUEST_API_KEY_PREFIX = 'sk-claude-pool-'

function generateLocalRequestApiKey(): string {
  const bytes = new Uint8Array(32)
  const cryptoApi = globalThis.crypto
  if (!cryptoApi?.getRandomValues) throw new Error('当前环境不支持安全随机数生成')
  cryptoApi.getRandomValues(bytes)
  const binary = Array.from(bytes, (b) => String.fromCharCode(b)).join('')
  return `${REQUEST_API_KEY_PREFIX}${btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '')}`
}

function fillWithGeneratedKey(setValue: (value: string) => void) {
  try {
    setValue(generateLocalRequestApiKey())
  } catch (error) {
    toast.error(error instanceof Error ? error.message : '无法安全生成请求 Key')
  }
}

function accessKeyItems(response: AccessKeysResponse | null): RequestApiKeyItem[] {
  if (!response) return []
  if (response.requestApiKeys?.length) {
    return response.requestApiKeys.map((item, index) => ({
      ...item,
      name: item.name ?? `请求 Key ${index + 1}`,
      enabled: item.enabled ?? true,
      usageLimits: item.usageLimits ?? [],
    }))
  }
  if (!response.requestApiKey) return []
  return [{
    allowedRoutes: [],
    id: 'legacy-primary',
    apiKey: response.requestApiKey,
    maskedApiKey: response.maskedRequestApiKey,
    primary: true,
    name: '兼容旧主 Key',
    enabled: true,
    usageLimits: [],
  }]
}

async function copyText(label: string, value?: string) {
  if (!value) { toast.error(`${label} 为空，无法复制`); return }
  try {
    await navigator.clipboard.writeText(value)
    toast.success(`${label} 已复制`)
  } catch (e) {
    toast.error(`复制失败: ${extractErrorMessage(e)}`)
  }
}

function RequestApiKeyDialog({
  open,
  item,
  initialApiKey,
  defaultAdmission,
  saving,
  onOpenChange,
  onSave,
}: {
  open: boolean
  item?: RequestApiKeyItem
  defaultAdmission: RequestAdmissionConfig
  initialApiKey?: string
  saving: boolean
  onOpenChange: (open: boolean) => void
  onSave: (policy: RequestKeyPolicyDraft) => void
}) {
  const routes = useRoutes()
  const [allowedRoutes, setAllowedRoutes] = useState<string[]>((item?.allowedRoutes ?? []).map(prefix => prefix || '/'))
  const [routeSearch, setRouteSearch] = useState('')
  const isEdit = Boolean(item)
  const admission = item?.requestAdmission ?? defaultAdmission
  const [apiKey, setApiKey] = useState(initialApiKey ?? item?.apiKey ?? '')
  const [name, setName] = useState(item?.name ?? '新请求 Key')
  const [enabled, setEnabled] = useState(item?.enabled ?? true)
  const [rpm, setRpm] = useState(admission.rpm)
  const [concurrent, setConcurrent] = useState(admission.maxConcurrentRequests)
  const [queued, setQueued] = useState(admission.maxQueuedRequests)
  const [timeout, setTimeout] = useState(admission.queueTimeoutMs)
  const [limitDrafts, setLimitDrafts] = useState<LimitDraft[]>(() => toDrafts(item?.usageLimits))

  useEffect(() => {
    setAllowedRoutes((item?.allowedRoutes ?? []).map(prefix => prefix || '/'))
    setLimitDrafts(toDrafts(item?.usageLimits))
  }, [open, item?.id, item?.usageLimits])

  const parsedLimits = parseDrafts(limitDrafts)
  const updateLimit = (index: number, patch: Partial<LimitDraft>) =>
    setLimitDrafts((prev) => prev.map((draft, i) => (i === index ? { ...draft, ...patch } : draft)))
  const addLimit = () => {
    const next = nextDraft(limitDrafts)
    if (next) setLimitDrafts((prev) => [...prev, next])
  }

  useEffect(() => {
    setApiKey(initialApiKey ?? item?.apiKey ?? '')
    setName(item?.name ?? '新请求 Key')
    setEnabled(item?.enabled ?? true)
    setRpm(admission.rpm)
    setConcurrent(admission.maxConcurrentRequests)
    setQueued(admission.maxQueuedRequests)
    setTimeout(admission.queueTimeoutMs)
  }, [open, initialApiKey, item?.id, item?.apiKey, item?.name, item?.enabled, admission.rpm, admission.maxConcurrentRequests, admission.maxQueuedRequests, admission.queueTimeoutMs])

  const numeric = (value: string, max: number) =>
    Math.min(max, Math.max(0, Number.parseInt(value, 10) || 0))

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent width="max-w-2xl">
        <DialogHeader>
          <DialogTitle>{isEdit ? '编辑请求 Key' : '新增请求 Key'}</DialogTitle>
          <DialogDescription>
            每个请求 Key 可单独设置名称、启用状态、RPM、并发和队列限制。
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <div className="grid gap-4 sm:grid-cols-2">
            <label className="space-y-1 text-xs text-muted-foreground sm:col-span-2">
              <span>请求 Key</span>
              <div className="flex gap-2">
                <Input value={apiKey} disabled={saving} className="font-mono text-xs" onChange={(event) => setApiKey(event.target.value)} />
                <Button type="button" variant="outline" size="sm" disabled={saving} onClick={() => fillWithGeneratedKey(setApiKey)}>
                  <Wand2 className="h-4 w-4" />随机生成
                </Button>
              </div>
            </label>
            <label className="space-y-1 text-xs text-muted-foreground">
              <span>名称</span>
              <Input value={name} maxLength={80} disabled={saving} onChange={(event) => setName(event.target.value)} />
            </label>
            <div className="flex items-end justify-between gap-3 pb-1">
              <span className="text-sm">启用此 Key</span>
              <Switch checked={enabled} disabled={saving} onCheckedChange={setEnabled} />
            </div>
            <label className="space-y-1 text-xs text-muted-foreground">
              <span>每分钟请求数，0 为不限</span>
              <Input type="number" min={0} max={1_000_000} value={rpm} disabled={saving} onChange={(event) => setRpm(numeric(event.target.value, 1_000_000))} />
            </label>
            <label className="space-y-1 text-xs text-muted-foreground">
              <span>同时请求数，0 为不限</span>
              <Input type="number" min={0} max={10_000} value={concurrent} disabled={saving} onChange={(event) => setConcurrent(numeric(event.target.value, 10_000))} />
            </label>
            <label className="space-y-1 text-xs text-muted-foreground">
              <span>最多排队数</span>
              <Input type="number" min={0} max={100_000} value={queued} disabled={saving} onChange={(event) => setQueued(numeric(event.target.value, 100_000))} />
            </label>
            <label className="space-y-1 text-xs text-muted-foreground">
              <span>最长等待毫秒</span>
              <Input type="number" min={0} max={300_000} value={timeout} disabled={saving} onChange={(event) => setTimeout(numeric(event.target.value, 300_000))} />
            </label>
          </div>
          <p className="mt-4 text-xs leading-5 text-muted-foreground">
            此上限按实例、按 Key 生效；排队请求不会自动切换到账号。
          </p>

          <div className="mt-5 space-y-3 border-t pt-4">
            <div className="flex items-center justify-between gap-3">
              <div>
                <div className="text-sm font-semibold">用量限额</div>
                <div className="text-xs text-muted-foreground">按计费金额、账号成本或 Token 限制，达到后返回 429，到期后自动恢复。</div>
              </div>
              <Button type="button" variant="outline" size="xs" disabled={saving || !nextDraft(limitDrafts)} onClick={addLimit}>
                <Plus className="h-3.5 w-3.5" />添加限额
              </Button>
            </div>
            {limitDrafts.length === 0 ? (
              <p className="text-xs text-muted-foreground">未设置，不限用量。</p>
            ) : (
              <div className="space-y-2">
                {limitDrafts.map((draft, index) => (
                  <div key={index} className="grid grid-cols-[7rem_8rem_1fr_auto] items-center gap-2">
                    <Select value={draft.period} disabled={saving} onValueChange={(period) => updateLimit(index, { period: period as KeyLimitPeriod })}>
                      <SelectTrigger size="sm" aria-label="周期"><SelectValue /></SelectTrigger>
                      <SelectContent>
                        {PERIOD_OPTIONS.map((option) => <SelectItem key={option.value} value={option.value}>{option.label}</SelectItem>)}
                      </SelectContent>
                    </Select>
                    <Select value={draft.metric} disabled={saving} onValueChange={(metric) => updateLimit(index, { metric: metric as KeyLimitMetric })}>
                      <SelectTrigger size="sm" aria-label="限制项"><SelectValue /></SelectTrigger>
                      <SelectContent>
                        {METRIC_OPTIONS.map((option) => <SelectItem key={option.value} value={option.value}>{option.label}</SelectItem>)}
                      </SelectContent>
                    </Select>
                    <div className="flex items-center gap-1.5">
                      <Input
                        type="number"
                        min={0}
                        step={draft.metric === 'tokens' ? 1 : 'any'}
                        className="h-8"
                        aria-label="上限"
                        value={draft.value}
                        disabled={saving}
                        placeholder="上限"
                        onChange={(event) => updateLimit(index, { value: event.target.value })}
                      />
                      <span className="shrink-0 text-xs text-muted-foreground">{METRIC_OPTIONS.find((option) => option.value === draft.metric)?.unit}</span>
                    </div>
                    <Button type="button" variant="ghost" size="icon-xs" aria-label="删除这条限额" disabled={saving} onClick={() => setLimitDrafts((prev) => prev.filter((_, i) => i !== index))}>
                      <X className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                ))}
              </div>
            )}
            {parsedLimits.error && <p className="text-xs text-destructive">{parsedLimits.error}</p>}
            <p className="text-xs leading-5 text-muted-foreground">
              计费金额取用量记录里的估算计费，账号成本取上游原始成本乘以账号倍率，Token 为输入、输出和缓存读写之和。每天、每月按北京时间零点重置。
              用量在请求结束后计入，并发请求可能让用量略超上限；计数服务不可用时，设置了限额的 Key 会被拒绝。
            </p>
          </div>
          <section className="space-y-3"><div className="flex flex-wrap items-center justify-between gap-2"><h3 className="text-sm font-medium">允许的路由（未选表示全部）</h3>{(routes.data?.length ?? 0) >= SEARCH_THRESHOLD && <ToolbarSearch className="w-56 flex-none" value={routeSearch} onChange={setRouteSearch} placeholder="搜索路由" />}</div><div className="grid gap-3 sm:grid-cols-2">{(routes.data ?? []).filter(route => matchesQuery(`${displayRoutePrefix(route.prefix)} ${routeCustomName(route) ?? ''}`, routeSearch)).map(route => <label key={route.prefix} className="flex items-center gap-2 text-sm"><Checkbox checked={allowedRoutes.includes(route.prefix || '/')} onCheckedChange={checked => setAllowedRoutes(prev => checked ? [...prev, route.prefix || '/'] : prev.filter(prefix => prefix !== (route.prefix || '/')))}/><span className="font-mono">{displayRoutePrefix(route.prefix)}</span> {routeCustomName(route)}<PlatformBadge size="xs" platform={routePlatform(route)} /></label>)}</div></section>
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={saving} onClick={() => onOpenChange(false)}>取消</Button>
          <Button
            type="button"
            disabled={saving || apiKey.trim().length < 8 || Boolean(parsedLimits.error)}
            onClick={() => onSave({
              apiKey: apiKey.trim(),
              name: name.trim(),
              enabled,
              requestAdmission: {
                rpm,
                maxConcurrentRequests: concurrent,
                maxQueuedRequests: queued,
                queueTimeoutMs: timeout,
              },
              usageLimits: parsedLimits.limits,
              allowedRoutes,
            })}
          >
            {saving ? <Spinner size="sm" /> : <Save className="h-4 w-4" />}保存
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

// ─── KeyUsageLimitsView ───────────────────────────────────────────────────────

const USAGE_TONE_CLASS = { success: 'bg-success', warning: 'bg-warning', error: 'bg-destructive' } as const

/** Used / limit bars for one key; reset clears the current window of that period. */
function KeyUsageLimitsView({
  item,
  usage,
  onReset,
}: {
  item: RequestApiKeyItem
  usage?: RequestKeyUsageLimitItem
  onReset: (item: RequestApiKeyItem, period: KeyLimitPeriod) => void
}) {
  if (item.usageLimits.length === 0) return null
  if (usage?.error) {
    return (
      <div className="mt-3 border-l-2 border-destructive/60 pl-3 text-xs text-destructive">
        用量计数读取失败，此 Key 的请求会被拒绝：{usage.error}
      </div>
    )
  }
  return (
    <div className="mt-3 grid gap-2 sm:grid-cols-2 xl:grid-cols-3">
      {item.usageLimits.map((limit) => {
        const status = usage?.statuses.find((entry) => entry.metric === limit.metric && entry.period === limit.period)
        const view = status ? usageView(status) : null
        return (
          <div key={`${limit.period}:${limit.metric}`} className="border-l-2 border-border py-0.5 pl-3">
            <div className="flex items-center justify-between gap-2 text-xs">
              <span className="font-medium">{periodLabel(limit.period)} {metricLabel(limit.metric)}</span>
              <span className={`tabular-nums ${status?.exceeded ? 'font-semibold text-destructive' : 'text-muted-foreground'}`}>
                {status ? formatLimitValue(limit.metric, status.used) : '…'} / {formatLimitValue(limit.metric, limit.limit)}
              </span>
            </div>
            <div
              role="progressbar"
              aria-label={`${periodLabel(limit.period)}${metricLabel(limit.metric)}用量`}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={Math.round(view?.percent ?? 0)}
              className="mt-1.5 h-1.5 overflow-hidden rounded-full bg-muted"
            >
              <div className={`h-full rounded-full ${USAGE_TONE_CLASS[view?.tone ?? 'success']}`} style={{ width: `${view?.percent ?? 0}%` }} />
            </div>
            <div className="mt-1 flex items-center justify-between gap-2 text-[0.68rem] text-muted-foreground">
              <span>
                {status?.exceeded ? '已达上限，请求被拒绝' : status?.resetsAt ? `${formatDate(status.resetsAt)} 重置` : '累计不重置'}
              </span>
              <Button type="button" variant="ghost" size="xs" className="h-5 px-1.5 text-[0.68rem]" onClick={() => onReset(item, limit.period)}>
                <RotateCcw className="h-3 w-3" />清零
              </Button>
            </div>
          </div>
        )
      })}
    </div>
  )
}

// ─── RequestKeysSection ───────────────────────────────────────────────────────

interface RequestKeysSectionProps {
  keys: AccessKeysResponse | null
  loading: boolean
  creating: boolean
  processingKeyId: string | null
  visibleIds: Set<string>
  onOpenCreate: (initialApiKey?: string) => void
  onOpenEdit: (item: RequestApiKeyItem) => void
  onToggleVisible: (id: string) => void
  onDelete: (item: RequestApiKeyItem) => void
  defaultAdmission: RequestAdmissionConfig
  usageByKey: Map<string, RequestKeyUsageLimitItem>
  onResetUsage: (item: RequestApiKeyItem, period: KeyLimitPeriod) => void
}

function RequestKeysSection({
  keys,
  loading,
  creating,
  processingKeyId,
  visibleIds,
  onOpenCreate,
  onOpenEdit,
  onToggleVisible,
  onDelete,
  defaultAdmission,
  usageByKey,
  onResetUsage,
}: RequestKeysSectionProps) {
  const requestKeys = accessKeyItems(keys)

  return (
    <SectionCard
      title="请求调用 Key"
      description="给客户端调用模型接口时使用。可以按客户端分配不同 Key，新增或删除后立即生效。"
      actions={
        <Button size="sm" disabled={loading || creating} onClick={() => onOpenCreate()}>
          <Plus className="h-4 w-4" />
          新增 Key
        </Button>
      }
    >
      {/* Key 列表：每个 Key 一行，策略编辑默认收起。 */}
      <div className="mt-3 overflow-hidden border-y">
        <div className="hidden grid-cols-[minmax(0,1.35fr)_minmax(0,1.4fr)_minmax(0,1fr)_auto] gap-3 border-b px-4 py-2 text-[11px] font-medium text-muted-foreground md:grid">
          <span>名称 / 状态</span>
          <span>请求 Key</span>
          <span>准入策略</span>
          <span className="text-right">操作</span>
        </div>
        {loading && <div className="px-4 py-3 text-sm text-muted-foreground">加载中...</div>}
        {!loading && requestKeys.length === 0 && (
          <div className="px-4 py-3 text-sm text-destructive">未配置请求 Key，请先生成或手动添加。</div>
        )}
        {!loading && requestKeys.map((item) => {
          const visible = visibleIds.has(item.id)
          const busy = processingKeyId === item.id
          const admission = item.requestAdmission ?? defaultAdmission
          // 后端对每个 Key 都回用量条目（没配限额的 limits 为空），24h 拒绝数对所有 Key 显示；
          // 老后端只回有限额的 Key，没有条目时不显示。
          const rejected24h = usageByKey.get(item.id)?.rejectedRequests24h
          return (
            <div key={item.id} role="listitem" className="border-t px-4 py-3 first:border-t-0">
              <div className="grid gap-3 md:grid-cols-[minmax(0,1.35fr)_minmax(0,1.4fr)_minmax(0,1fr)_auto] md:items-center">
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="truncate text-sm font-semibold">{item.name}</span>
                    {!item.enabled && <Badge tone="error" className="cursor-default">已停用</Badge>}
                    {item.primary && (
                      <Tooltip label="兼容旧 apiKey 字段的主 Key">
                        <Badge tone="primary" className="cursor-default">主 Key</Badge>
                      </Tooltip>
                    )}
                  </div>
                  <div className="mt-1 font-mono text-[0.68rem] text-muted-foreground">ID {item.id.slice(0, 12)}</div>
                </div>
                <div className="min-w-0">
                  <Input
                    readOnly
                    aria-label={`${item.name} 请求调用 Key`}
                    className="w-full min-w-0 font-mono text-xs"
                    value={visible ? item.apiKey : item.maskedApiKey}
                    disabled={busy}
                  />
                </div>
                <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground">
                  <span className="px-2 py-1">RPM {admission.rpm || '不限'}</span>
                  <span className="px-2 py-1">并发 {admission.maxConcurrentRequests || '不限'}</span>
                  <span className="px-2 py-1">队列 {admission.maxQueuedRequests || 0}</span>
                  {item.usageLimits.length > 0 && (
                    <span className="rounded border border-primary/30 bg-primary/5 px-2 py-1 text-primary">限额 {item.usageLimits.length} 项</span>
                  )}
                  {typeof rejected24h === 'number' && (
                    <span
                      className={rejected24h > 0
                        ? 'rounded border border-destructive/30 px-2 py-1 text-destructive'
                        : 'px-2 py-1'}
                      title="最近 24 小时被准入拒绝（限额、RPM、并发、队列等）的请求数"
                    >
                      24h 拒绝 {formatNumber(rejected24h)} 次
                    </span>
                  )}
                </div>
                <div className="flex flex-wrap justify-start gap-1.5 md:justify-end">
                  <Button variant="outline" size="xs" disabled={busy} onClick={() => onToggleVisible(item.id)} title={visible ? '隐藏 Key' : '显示 Key'}>
                    {visible ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
                    <span className="hidden lg:inline">{visible ? '隐藏' : '显示'}</span>
                  </Button>
                  <Button variant="outline" size="xs" disabled={busy} onClick={() => copyText('请求 Key', item.apiKey)}>
                    <Copy className="h-3.5 w-3.5" /><span className="hidden lg:inline">复制</span>
                  </Button>
                  <Button variant="ghost" size="xs" disabled={busy} onClick={() => onOpenEdit(item)}>
                    <Edit3 className="h-3.5 w-3.5" /><span className="hidden lg:inline">编辑</span>
                  </Button>
                  <Button variant="outline" size="xs" className="text-destructive hover:text-destructive" disabled={busy || requestKeys.length <= 1} onClick={() => onDelete(item)}>
                    <Trash2 className="h-3.5 w-3.5" /><span className="hidden lg:inline">删除</span>
                  </Button>
                </div>
              </div>
              <KeyUsageLimitsView item={item} usage={usageByKey.get(item.id)} onReset={onResetUsage} />
            </div>
          )
        })}
      </div>
    </SectionCard>
  )
}

// ─── SecurityPage ─────────────────────────────────────────────────────────────

export function SecurityPage() {
  const [keys, setKeys] = useState<AccessKeysResponse | null>(null)
  const accessKeysQuery = useAccessKeys()
  const usageQuery = useRequestKeyUsageLimits()
  const routesQuery = useRoutes()
  const loading = accessKeysQuery.isLoading
  const [saving, setSaving] = useState(false)
  const [showAdminKey, setShowAdminKey] = useState(false)
  const [creating, setCreating] = useState(false)
  const [processingKeyId, setProcessingKeyId] = useState<string | null>(null)
  const [visibleIds, setVisibleIds] = useState<Set<string>>(new Set())
  const [keyDialogOpen, setKeyDialogOpen] = useState(false)
  const [keyDialogItem, setKeyDialogItem] = useState<RequestApiKeyItem | undefined>()
  const [keyDialogInitialApiKey, setKeyDialogInitialApiKey] = useState('')
  const [nextAdminKey, setNextAdminKey] = useState('')
  const [newKeyPlaintext, setNewKeyPlaintext] = useState<string | null>(null)
  const confirm = useConfirm()
  const [usageByKey, setUsageByKey] = useState<Map<string, RequestKeyUsageLimitItem>>(new Map())

  const loadUsage = () => usageQuery.refetch()
  useEffect(() => {
    if (usageQuery.data) setUsageByKey(new Map(usageQuery.data.items.map(entry => [entry.keyId, entry])))
  }, [usageQuery.data])
  useEffect(() => {
    if (accessKeysQuery.data) setKeys(accessKeysQuery.data)
  }, [accessKeysQuery.data])

  const handleResetUsage = async (item: RequestApiKeyItem, period: KeyLimitPeriod) => {
    const ok = await confirm({
      title: '清零用量',
      message: `把「${item.name}」${periodLabel(period)}的用量计数清零？清零后该周期从 0 重新计算，历史用量记录不受影响。`,
      confirmText: '清零',
      tone: 'danger',
    })
    if (!ok) return
    try {
      await resetRequestKeyUsage(item.id, period)
      toast.success('用量已清零')
      void loadUsage()
    } catch (e) { toast.error(`清零失败: ${extractErrorMessage(e)}`) }
  }

  const setKeysAndReset = (response: AccessKeysResponse) => {
    setKeys(response)
    setVisibleIds((prev) => {
      const valid = new Set(accessKeyItems(response).map((i) => i.id))
      return new Set(Array.from(prev).filter((id) => valid.has(id)))
    })
  }

  const openCreateDialog = (initialApiKey = '') => {
    setKeyDialogItem(undefined)
    setKeyDialogInitialApiKey(initialApiKey || generateLocalRequestApiKey())
    setKeyDialogOpen(true)
  }

  const openEditDialog = (item: RequestApiKeyItem) => {
    setKeyDialogItem(item)
    setKeyDialogInitialApiKey(item.apiKey)
    setKeyDialogOpen(true)
  }

  const handleSaveKeyDialog = async (policy: RequestKeyPolicyDraft) => {
    setCreating(true)
    try {
      const response = keyDialogItem
        ? await updateRequestApiKey(keyDialogItem.id, policy)
        : await createRequestApiKey(policy)
      setKeysAndReset(response)
      setKeyDialogOpen(false)
      // New limits start from usage already recorded in the period; give that a moment.
      window.setTimeout(() => { void loadUsage() }, 1_500)
      if (!keyDialogItem) {
        const created = accessKeyItems(response).find((item) => item.apiKey === policy.apiKey)
        if (created) {
          setNewKeyPlaintext(created.apiKey)
          setVisibleIds((prev) => new Set(prev).add(created.id))
        }
      }
      toast.success(keyDialogItem ? '请求 Key 已保存并立即生效' : '请求 Key 已新增并立即生效')
    } catch (e) { toast.error(`${keyDialogItem ? '保存' : '新增'}失败: ${extractErrorMessage(e)}`) }
    finally { setCreating(false) }
  }

  const handleDelete = async (item: RequestApiKeyItem) => {
    const requestKeys = accessKeyItems(keys)
    if (requestKeys.length <= 1) return toast.error('至少需要保留一个请求 Key')
    const ok = await confirm({
      title: '删除请求 Key',
      message: `确认删除 ${item.maskedApiKey}？删除后，使用该 Key 的客户端会立即认证失败。`,
      confirmText: '删除',
      tone: 'danger',
    })
    if (!ok) return
    setProcessingKeyId(item.id)
    try {
      const response = await deleteRequestApiKey(item.id)
      setKeysAndReset(response)
      toast.success('请求 Key 已删除')
    } catch (e) { toast.error(`删除失败: ${extractErrorMessage(e)}`) }
    finally { setProcessingKeyId(null) }
  }

  const handleSaveAdminKey = async () => {
    const adminApiKey = nextAdminKey.trim()
    if (!adminApiKey) return toast.error('请输入新的登录 Key')
    if (adminApiKey.length < 8) return toast.error('登录 Key 至少需要 8 个字符')
    const ok = await confirm({
      title: '修改登录 Key（高危操作）',
      message: '保存后，旧的登录 Key 立即失效。当前页面会自动切换到新 Key，但其他已登录会话会立即失效。确认继续？',
      confirmText: '确认修改',
      tone: 'danger',
    })
    if (!ok) return
    setSaving(true)
    try {
      const response = await updateAdminApiKey({ adminApiKey })
      storage.setApiKey(response.adminApiKey)
      window.dispatchEvent(new CustomEvent('claude-pool-admin-key-updated'))
      setKeysAndReset(response)
      setNextAdminKey('')
      toast.success('登录 Key 已更新，当前会话已自动切换')
    } catch (e) { toast.error(`更新失败: ${extractErrorMessage(e)}`) }
    finally { setSaving(false) }
  }

  if (loading) return <LoadingState text="加载访问密钥..." />
  // 接口失败时不能把"没拿到数据"显示成"未配置 Key"，那会误导管理员去重建密钥。
  if (accessKeysQuery.isError && !keys)
    return (
      <ErrorState
        title="读取访问密钥失败"
        message={extractErrorMessage(accessKeysQuery.error)}
        action={<Button variant="outline" onClick={() => accessKeysQuery.refetch()}>重试</Button>}
      />
    )

  // 一条路由只绑定一个平台：示例分别指向绑定了 Claude / Gemini 的路由。
  const accessPrefixes = routesQuery.data
    ? { claude: accessRoutePrefix(routesQuery.data, 'claude'), gemini: accessRoutePrefix(routesQuery.data, 'gemini') }
    : DEFAULT_ACCESS_PREFIXES
  const accessExamples = clientAccessExamples(window.location.origin, accessPrefixes)
  const adminKeyValue = showAdminKey ? keys?.adminApiKey : keys?.maskedAdminApiKey

  return (
    <PageContainer>
      <PageHeader
        title="安全"
        subtitle="请求 Key 用于客户端调用模型接口，登录 Key 用于后台管理登录，两者相互独立"
      />

      {/* 新增 Key 一次性明文提示 */}
      {newKeyPlaintext && (
        <Callout tone="warning">
          <div className="space-y-2">
            <div className="font-semibold text-sm">新请求 Key 已生成，请立即复制保存</div>
            <div className="flex items-center gap-2">
              <code className="flex-1 rounded bg-muted px-2 py-1 font-mono text-xs break-all">{newKeyPlaintext}</code>
              <Button size="xs" variant="outline" onClick={() => copyText('新请求 Key', newKeyPlaintext ?? undefined)}>
                <Copy className="h-3.5 w-3.5" />复制
              </Button>
              <Button size="xs" variant="ghost" onClick={() => setNewKeyPlaintext(null)}>
                <X className="h-3.5 w-3.5" />
              </Button>
            </div>
            <div className="text-xs text-muted-foreground">关闭后无法再次查看完整 Key。</div>
          </div>
        </Callout>
      )}

      {/* 请求 Key 管理 */}
      <RequestKeysSection
        keys={keys}
        loading={loading}
        creating={creating}
        processingKeyId={processingKeyId}
        visibleIds={visibleIds}
        onOpenCreate={openCreateDialog}
        onOpenEdit={openEditDialog}
        onToggleVisible={(id) => setVisibleIds((prev) => { const next = new Set(prev); next.has(id) ? next.delete(id) : next.add(id); return next })}
        onDelete={handleDelete}
        defaultAdmission={keys?.defaultRequestAdmission ?? DEFAULT_REQUEST_ADMISSION}
        usageByKey={usageByKey}
        onResetUsage={handleResetUsage}
      />

      <RequestApiKeyDialog
        open={keyDialogOpen}
        item={keyDialogItem}
        initialApiKey={keyDialogInitialApiKey}
        defaultAdmission={keys?.defaultRequestAdmission ?? DEFAULT_REQUEST_ADMISSION}
        saving={creating}
        onOpenChange={setKeyDialogOpen}
        onSave={handleSaveKeyDialog}
      />

      {/* 登录 Key 管理 */}
      <SectionCard
        title="后台登录 Key"
        description="这是登录页输入的密码，也用于管理后台的后续操作。修改后当前浏览器会自动切换新 Key。"
      >
        {/* 当前值查看 */}
        <div className="flex flex-col gap-2 sm:flex-row">
          <Input
            readOnly
            aria-label="当前后台登录 Key"
            className="w-full min-w-0 flex-1 font-mono text-xs"
            value={loading ? '加载中...' : adminKeyValue ?? '未配置'}
          />
          <div className="flex gap-2 sm:shrink-0">
            <Button size="sm" onClick={() => setShowAdminKey((v) => !v)}>
              {showAdminKey ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
              {showAdminKey ? '隐藏' : '显示'}
            </Button>
            <Button size="sm" variant="outline" onClick={() => copyText('登录 Key', keys?.adminApiKey)}>
              <Copy className="h-4 w-4" />复制
            </Button>
          </div>
        </div>

        {/* 修改区域 */}
        <div className="mt-5 space-y-2">
          <div className="text-sm font-semibold">修改登录 Key</div>
          <div className="border-l-2 border-warning/60 pl-3 text-xs leading-5 text-warning">
            高危操作：保存后旧 Key 立即失效；所有其他已登录会话需重新登录。当前页面会自动写入新 Key。
          </div>
          <div className="flex flex-col gap-2 sm:flex-row">
            <Input
              type="password"
              className="w-full min-w-0 flex-1"
              value={nextAdminKey}
              placeholder="输入新的登录 Key（至少 8 个字符）"
              disabled={saving}
              onChange={(e) => setNextAdminKey(e.target.value)}
            />
            <Button
              size="sm"
              className="shrink-0"
              disabled={saving || !nextAdminKey.trim()}
              onClick={handleSaveAdminKey}
            >
              {saving ? <Spinner size="sm" /> : <KeyRound className="h-4 w-4" />}
              修改登录 Key
            </Button>
          </div>
        </div>
      </SectionCard>


      {/* 接入说明 */}
      <SectionCard title="客户端接入说明">
        <div className="space-y-3 text-sm text-muted-foreground">
          <p>将客户端的 API Base URL 设置为本代理的路由地址，API Key 设置为上方任意一个「请求调用 Key」。一条路由只绑定一个平台：Claude 客户端指向绑定 Claude 的路由，Gemini 客户端指向绑定 Gemini 的路由。</p>
          <div className="grid gap-4 lg:grid-cols-2">
            <section className="space-y-2">
              <div><PlatformBadge platform="claude" /></div>
              {accessPrefixes.claude === null && <p className="text-xs text-warning">还没有启用的 Claude 路由：在路由页启用或新建一条 Claude 路由，再把下面的 &lt;路由名&gt; 换成它。</p>}
              <p className="break-words text-xs">{accessExamples.claude.auth}</p>
              <pre className="overflow-x-auto border-l-2 border-border py-0.5 pl-3 font-mono text-xs">{accessExamples.claude.env}</pre>
              <pre className="overflow-x-auto border-l-2 border-border py-0.5 pl-3 font-mono text-xs">{accessExamples.claude.curl}</pre>
            </section>
            <section className="space-y-2">
              <div><PlatformBadge platform="gemini" /></div>
              {accessPrefixes.gemini === null && <p className="text-xs text-warning">还没有启用的 Gemini 路由：在路由页新建一条并把平台选成 Gemini，再把下面的 &lt;路由名&gt; 换成它。</p>}
              <p className="break-words text-xs">{accessExamples.gemini.auth}</p>
              <pre className="overflow-x-auto border-l-2 border-border py-0.5 pl-3 font-mono text-xs">{accessExamples.gemini.curl}</pre>
              <p className="break-words text-xs">生成内容使用 {accessExamples.gemini.generate}；流式使用 :streamGenerateContent?alt=sse。其他 Gemini 路由的地址见路由页。</p>
            </section>
          </div>
        </div>
      </SectionCard>
    </PageContainer>
  )
}
