import { officialCreditRateLabel } from '@/lib/official-model-rates'
import officialCatalog from '@/data/kiro-official-models.json'
import { canonicalModelId, modelQuerySpellings } from '@/lib/model-identity'
import { useEffect, useMemo, useState } from 'react'
import {
  Pencil,
  Plus,
  RefreshCw,
  Search,
  Trash2,
} from 'lucide-react'
import { toast } from 'sonner'
import {
  EmptyState,
  ErrorState,
  LoadingState,
  PageContainer,
  ModalShell,
  PageHeader,
  SectionCard,
  useConfirm,
} from '@/components/patterns'
import {
  Badge,
  Button,
  Checkbox,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Label,
  Spinner,
  Switch,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  Textarea,
} from '@/components/ui'
import { extractErrorMessage } from '@/lib/utils'
import { formatNumber } from '@/lib/format'
import { credentialSubscriptionLabel } from '@/features/credentials/credential-utils'
import {
  useDeleteManualModel,
  useDeleteManualModelPrice,
  useModelCapabilities,
  useSetModelListed,
  useModelPricing,
  useSyncModelCapabilities,
  useSyncModelPricing,
  useUpsertManualModel,
  useUpsertManualModelPrice,
} from '@/hooks/use-usage'
import { useCredentialList } from '@/hooks/use-credentials'
import type { ModelCapabilityItem, ModelPriceItem, ModelPricing, UpsertManualModelPriceRequest, UpsertManualModelRequest } from '@/types/api'
import { SubscriptionModelListsSection } from './subscription-model-lists'

// ─── 工具 ──────────────────────────────────────────────────────────────────────

function isManual(item: ModelCapabilityItem): boolean {
  return item.source === 'manual'
}

function formatTokens(v?: number): string {
  if (v == null) return '—'
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(1)}M`
  if (v >= 1000) return `${(v / 1000).toFixed(0)}K`
  return String(v)
}

function formatUsdPerM(perToken?: number): string {
  if (perToken == null) return '—'
  return `$${(perToken * 1_000_000).toFixed(2)}`
}

function sourceLabel(source?: string): string {
  if (!source) return '同步'
  if (source === 'manual') return '手动'
  if (source === 'built-in') return 'Claude API 基线'
  if (source === 'litellm') return '价格源'
  return source
}

function sourceTone(source?: string): 'neutral' | 'primary' | 'secondary' | 'success' | 'warning' | 'error' | 'info' {
  if (source === 'manual') return 'primary'
  if (source === 'built-in') return 'secondary'
  if (source === 'litellm') return 'success'
  return 'neutral'
}

function modelKeyAliases(model: string): string[] { return modelQuerySpellings(model) }

function pricingIndex(items: ModelPriceItem[]): Map<string, ModelPriceItem> {
  const map = new Map<string, ModelPriceItem>(items.map((item) => [item.model.trim().toLowerCase(), item]))
  for (const item of items) {
    for (const alias of modelKeyAliases(item.model)) {
      const existing = map.get(alias)
      if (!existing || (item.source === 'manual' && existing.source !== 'manual')) {
        map.set(alias, item)
      }
    }
  }
  return map
}

function findPricing(index: Map<string, ModelPriceItem>, model: string): ModelPriceItem | undefined {
  for (const alias of modelKeyAliases(model)) {
    const item = index.get(alias)
    if (item) return item
  }
  return undefined
}

function dollarsPerMillion(value?: number): string {
  if (value == null || !Number.isFinite(value)) return ''
  return String(Number((value * 1_000_000).toFixed(6)))
}

function optionalNumber(value: string): number | undefined {
  const trimmed = value.trim()
  if (!trimmed) return undefined
  const parsed = Number(trimmed)
  return Number.isFinite(parsed) ? parsed : Number.NaN
}

function positiveInteger(value: string): number | undefined {
  const parsed = optionalNumber(value)
  if (parsed === undefined) return undefined
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : Number.NaN
}

type ManualModelForm = {
  model: string
  displayName: string
  description: string
  maxInputTokens: string
  maxOutputTokens: string
  supportsPromptCaching: boolean
  supportedInputTypes: {
    TEXT: boolean
    IMAGE: boolean
  }
  includePricing: boolean
  inputCostPerMillion: string
  outputCostPerMillion: string
  cacheCreationInputCostPerMillion: string
  cacheCreation1hInputCostPerMillion: string
  cacheReadInputCostPerMillion: string
}

const emptyManualForm = (): ManualModelForm => ({
  model: '',
  displayName: '',
  description: '',
  maxInputTokens: '200000',
  maxOutputTokens: '64000',
  supportsPromptCaching: true,
  supportedInputTypes: {
    TEXT: true,
    IMAGE: true,
  },
  includePricing: false,
  inputCostPerMillion: '',
  outputCostPerMillion: '',
  cacheCreationInputCostPerMillion: '',
  cacheCreation1hInputCostPerMillion: '',
  cacheReadInputCostPerMillion: '',
})

function formFromModel(item?: ModelCapabilityItem, price?: ModelPricing): ManualModelForm {
  if (!item) return emptyManualForm()
  return {
    model: item.model,
    displayName: item.displayName || item.model,
    description: item.description || '',
    maxInputTokens: item.maxInputTokens ? String(item.maxInputTokens) : '',
    maxOutputTokens: item.maxOutputTokens ? String(item.maxOutputTokens) : '',
    supportsPromptCaching: item.supportsPromptCaching ?? true,
    supportedInputTypes: {
      TEXT: item.supportedInputTypes?.some((type) => type.toUpperCase() === 'TEXT') ?? true,
      IMAGE: item.supportedInputTypes?.some((type) => type.toUpperCase() === 'IMAGE') ?? false,
    },
    includePricing: Boolean(price),
    inputCostPerMillion: dollarsPerMillion(price?.inputCostPerToken),
    outputCostPerMillion: dollarsPerMillion(price?.outputCostPerToken),
    cacheCreationInputCostPerMillion: dollarsPerMillion(price?.cacheCreationInputTokenCost),
    cacheCreation1hInputCostPerMillion: dollarsPerMillion(price?.cacheCreation1hInputTokenCost),
    cacheReadInputCostPerMillion: dollarsPerMillion(price?.cacheReadInputTokenCost),
  }
}

function buildManualPayload(form: ManualModelForm): UpsertManualModelRequest {
  const supportedInputTypes = Object.entries(form.supportedInputTypes)
    .filter(([, enabled]) => enabled)
    .map(([type]) => type)
  const maxInputTokens = positiveInteger(form.maxInputTokens)
  const maxOutputTokens = positiveInteger(form.maxOutputTokens)
  if (Number.isNaN(maxInputTokens) || Number.isNaN(maxOutputTokens)) {
    throw new Error('输入上限和输出上限必须是大于 0 的整数，或留空')
  }
  const payload: UpsertManualModelRequest = {
    model: form.model.trim().toLowerCase(),
    displayName: form.displayName.trim() || undefined,
    description: form.description.trim() || undefined,
    maxInputTokens,
    maxOutputTokens,
    supportsPromptCaching: form.supportsPromptCaching,
    supportedInputTypes,
    clearPricing: !form.includePricing,
  }
  if (form.includePricing) {
    const input = optionalNumber(form.inputCostPerMillion)
    const output = optionalNumber(form.outputCostPerMillion)
    const cacheCreation = optionalNumber(form.cacheCreationInputCostPerMillion)
    const cacheCreation1h = optionalNumber(form.cacheCreation1hInputCostPerMillion)
    const cacheRead = optionalNumber(form.cacheReadInputCostPerMillion)
    if (
      !Number.isFinite(input) ||
      !Number.isFinite(output) ||
      (input as number) < 0 ||
      (output as number) < 0 ||
      (cacheCreation !== undefined && (!Number.isFinite(cacheCreation) || cacheCreation < 0)) ||
      (cacheCreation1h !== undefined && (!Number.isFinite(cacheCreation1h) || cacheCreation1h < 0)) ||
      (cacheRead !== undefined && (!Number.isFinite(cacheRead) || cacheRead < 0))
    ) {
      throw new Error('价格必须是有效数字')
    }
    payload.pricing = {
      inputCostPerMillion: input as number,
      outputCostPerMillion: output as number,
      cacheCreationInputCostPerMillion: cacheCreation,
      cacheCreation1hInputCostPerMillion: cacheCreation1h,
      cacheReadInputCostPerMillion: cacheRead,
    }
  }
  return payload
}

// ─── SyncCapabilitiesDialog ──────────────────────────────────────────────────

type SyncMode = 'auto' | 'manual'

function SyncCapabilitiesDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const syncCap = useSyncModelCapabilities()
  const credentialList = useCredentialList({ page: 1, limit: 500 })
  const [mode, setMode] = useState<SyncMode>('auto')
  const [query, setQuery] = useState('')
  const [selected, setSelected] = useState<Set<number>>(new Set())

  useEffect(() => {
    if (!open) return
    setMode('auto')
    setQuery('')
    setSelected(new Set())
  }, [open])

  const credentials = credentialList.data?.items ?? []
  const filtered = useMemo(() => {
    const keyword = query.trim().toLowerCase()
    if (!keyword) return credentials
    return credentials.filter((credential) =>
      [String(credential.id), credential.email, credential.maskedApiKey, credential.subscriptionTitle, credential.authMethod]
        .some((value) => value?.toLowerCase().includes(keyword)),
    )
  }, [credentials, query])
  const selectable = filtered.filter((credential) => !credential.disabled)
  const allFilteredSelected = selectable.length > 0 && selectable.every((credential) => selected.has(credential.id))

  const toggle = (id: number, checked: boolean) => {
    setSelected((prev) => {
      const next = new Set(prev)
      if (checked) next.add(id)
      else next.delete(id)
      return next
    })
  }
  const toggleAllFiltered = (checked: boolean) => {
    setSelected((prev) => {
      const next = new Set(prev)
      selectable.forEach((credential) => (checked ? next.add(credential.id) : next.delete(credential.id)))
      return next
    })
  }

  const credentialIds = mode === 'manual' ? Array.from(selected) : []
  const canSubmit = !syncCap.isPending && (mode === 'auto' || credentialIds.length > 0)
  const submit = () => {
    syncCap.mutate({ credentialIds }, {
      onSuccess: (status) => {
        if (status.lastError) toast.warning(`模型能力同步失败，继续使用当前目录: ${status.lastError}`)
        else toast.success(
          `${credentialIds.length ? `已按 ${credentialIds.length} 个账号` : '已按自动策略'}同步能力目录：${status.modelCount} 个模型`,
        )
        onClose()
      },
      onError: (e) => toast.error(`同步失败: ${extractErrorMessage(e)}`),
    })
  }

  const modeOption = (value: SyncMode, title: string, description: string) => (
    <button
      type="button"
      onClick={() => setMode(value)}
      disabled={syncCap.isPending}
      aria-pressed={mode === value}
      className={
        'flex-1 rounded-lg border p-3 text-left transition-colors ' +
        (mode === value ? 'border-primary bg-primary/5' : 'border-border hover:bg-muted/40')
      }
    >
      <div className="text-sm font-medium">{title}</div>
      <div className="mt-1 text-xs text-muted-foreground">{description}</div>
    </button>
  )

  return (
    <ModalShell
      open={open}
      onClose={onClose}
      title="同步模型能力"
      description="从 Kiro 上游拉取可用模型和能力参数。"
      width="max-w-xl"
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={onClose} disabled={syncCap.isPending}>取消</Button>
          <Button size="sm" onClick={submit} disabled={!canSubmit}>
            {syncCap.isPending ? <Spinner size="sm" /> : <RefreshCw className="h-4 w-4" />}
            {mode === 'manual' ? `同步（${credentialIds.length} 个账号）` : '开始同步'}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <div className="flex gap-3">
          {modeOption('auto', '自动选择', '按账号能力分组各取样本账号，推荐。')}
          {modeOption('manual', '指定账号', '只用选中的账号拉取模型目录。')}
        </div>

        {mode === 'manual' && (
          <div className="space-y-2">
            <div className="relative">
              <Search className="pointer-events-none absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-muted-foreground" />
              <Input
                className="h-9 pl-8 text-sm"
                placeholder="搜索账号 ID、邮箱、订阅类型"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
              />
            </div>
            <div className="flex items-center justify-between text-xs text-muted-foreground">
              <label className="flex items-center gap-2">
                <Checkbox
                  checked={allFilteredSelected}
                  disabled={selectable.length === 0 || syncCap.isPending}
                  onCheckedChange={(checked) => toggleAllFiltered(checked === true)}
                />
                全选当前结果
              </label>
              <span>已选 {selected.size} 个</span>
            </div>
            <div className="max-h-72 overflow-y-auto rounded-lg border divide-y">
              {credentialList.isLoading && (
                <div className="flex items-center justify-center gap-2 p-6 text-sm text-muted-foreground">
                  <Spinner size="sm" />加载账号...
                </div>
              )}
              {!credentialList.isLoading && filtered.length === 0 && (
                <div className="p-6 text-center text-sm text-muted-foreground">没有匹配的账号</div>
              )}
              {filtered.map((credential) => {
                const account = credential.email || credential.maskedApiKey || `账号 #${credential.id}`
                return (
                  <label
                    key={credential.id}
                    className={
                      'flex items-center gap-3 px-3 py-2 text-sm ' +
                      (credential.disabled ? 'cursor-not-allowed opacity-50' : 'cursor-pointer hover:bg-muted/40')
                    }
                  >
                    <Checkbox
                      checked={selected.has(credential.id)}
                      disabled={credential.disabled || syncCap.isPending}
                      onCheckedChange={(checked) => toggle(credential.id, checked === true)}
                    />
                    <span className="w-12 shrink-0 font-mono text-xs text-muted-foreground">#{credential.id}</span>
                    <span className="min-w-0 flex-1 truncate">{account}</span>
                    <Badge tone="neutral">{credentialSubscriptionLabel(credential.subscriptionTitle)}</Badge>
                    {credential.disabled && <Badge tone="error">已禁用</Badge>}
                  </label>
                )
              })}
            </div>
          </div>
        )}
      </div>
    </ModalShell>
  )
}

// ─── ModelsPage ───────────────────────────────────────────────────────────────

export function ModelsPage() {
  const listed = useSetModelListed()
  const capabilities = useModelCapabilities()
  const pricing = useModelPricing()
  const syncCap = useSyncModelCapabilities()
  const syncPrice = useSyncModelPricing()
  const deleteModel = useDeleteManualModel()
  const upsertPrice = useUpsertManualModelPrice()
  const deletePrice = useDeleteManualModelPrice()
  const confirm = useConfirm()

  const [editTarget, setEditTarget] = useState<ModelCapabilityItem | null>(null)
  const [addOpen, setAddOpen] = useState(false)
  const [syncOpen, setSyncOpen] = useState(false)
  const [priceDialogModel, setPriceDialogModel] = useState<string | null>(null)

  const [priceSearch, setPriceSearch] = useState('')
  const [priceView, setPriceView] = useState<'official' | 'all'>('official')
  const [priceLimit, setPriceLimit] = useState(100)

  const models = capabilities.data?.models ?? []
  const priceIndex = useMemo(() => pricingIndex(pricing.data?.models ?? []), [pricing.data?.models])
  const filteredPrices = useMemo(() => {
    const query = priceSearch.trim().toLowerCase()
    const rows: { model: string; pricing?: ModelPricing; source?: string; creditRate?: string; context?: string; officialName?: string }[] = priceView === 'official'
      ? officialCatalog.models.map((item) => ({
        model: item.model ? canonicalModelId(item.model) : item.name,
        officialName: item.name,
        pricing: item.model ? findPricing(priceIndex, item.model)?.pricing : undefined,
        source: item.model ? findPricing(priceIndex, item.model)?.source : undefined,
        creditRate: officialCreditRateLabel(item.creditRate, 'creditRateBands' in item ? item.creditRateBands : undefined), context: item.context,
      }))
      : pricing.data?.models ?? []
    return rows.filter((item) => `${item.model} ${item.officialName || ''}`.toLowerCase().includes(query))
  }, [pricing.data?.models, priceSearch, priceView, priceIndex])

  const handleDelete = async (item: ModelCapabilityItem) => {
    const ok = await confirm({
      title: '删除手动模型',
      message: `确定删除手动添加的模型 "${item.model}"？此操作无法撤销。`,
      confirmText: '删除',
      tone: 'danger',
    })
    if (!ok) return
    deleteModel.mutate(item.model, {
      onSuccess: () => toast.success(`已删除模型 ${item.model}`),
      onError: (e) => toast.error(`删除失败: ${extractErrorMessage(e)}`),
    })
  }

  const handleDeletePrice = async (item: ModelPriceItem) => {
    const ok = await confirm({
      title: '删除手动价格',
      message: `确定删除 ${item.model} 的手动价格覆盖？删除后将回退到公开价格或内置价格。`,
      confirmText: '删除',
      tone: 'danger',
    })
    if (!ok) return
    deletePrice.mutate(item.model, {
      onSuccess: () => toast.success(`已删除 ${item.model} 的手动价格`),
      onError: (e) => toast.error(`删除失败: ${extractErrorMessage(e)}`),
    })
  }

  const capLastSync = capabilities.data?.lastSyncedAt
    ? new Date(capabilities.data.lastSyncedAt).toLocaleString('zh-CN')
    : '—'
  const priceLastSync = pricing.data?.lastSyncedAt
    ? new Date(pricing.data.lastSyncedAt).toLocaleString('zh-CN')
    : '—'

  return (
    <PageContainer>
      <PageHeader
        title="模型能力"
        subtitle="查看同步来的模型列表、手动维护能力参数；价格会用于用量页的成本估算和明细分析"
        actions={
          <div className="flex items-center gap-2">
            <Button
              variant="outline"
              size="sm"
              disabled={syncCap.isPending}
              onClick={() => setSyncOpen(true)}
            >
              {syncCap.isPending ? <Spinner size="sm" /> : <RefreshCw className="h-4 w-4" />}
              同步能力
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={syncPrice.isPending}
              onClick={() =>
                syncPrice.mutate(undefined, {
                  onSuccess: (status) =>
                    status.lastError
                      ? toast.warning(`价格同步失败，继续使用当前价格: ${status.lastError}`)
                      : toast.success('价格目录已同步'),
                  onError: (e) => toast.error(`同步失败: ${extractErrorMessage(e)}`),
                })
              }
            >
              {syncPrice.isPending ? <Spinner size="sm" /> : <RefreshCw className="h-4 w-4" />}
              同步公开价格
            </Button>
            <Button size="sm" onClick={() => setAddOpen(true)}>
              <Plus className="h-4 w-4" />
              手动添加
            </Button>
          </div>
        }
      />

      {/* 同步状态摘要 */}
      <div className="grid gap-3 sm:grid-cols-2">
        <SectionCard title="能力目录" description={`来源: ${capabilities.data?.source ?? '—'} · 最后同步: ${capLastSync}`}>
          <div className="space-y-2">
            <div className="flex items-center gap-2">
              <Badge tone={capabilities.data?.available ? 'success' : 'error'}>
                {capabilities.data?.available ? '可用' : '不可用'}
              </Badge>
              <span className="text-sm text-muted-foreground">
                共 {formatNumber(capabilities.data?.modelCount ?? 0)} 个模型
              </span>
            </div>
            {capabilities.data?.lastError && (
              <div className="whitespace-pre-wrap break-words rounded-lg border border-destructive/30 bg-destructive/5 p-2 text-xs text-destructive">
                {capabilities.data.lastError}
              </div>
            )}
          </div>
        </SectionCard>
        <SectionCard title="价格目录" description={`来源: ${pricing.data?.source ?? '—'} · 最后同步: ${priceLastSync}`}>
          <div className="space-y-2">
            <div className="flex items-center gap-2">
              <Badge tone={pricing.data?.available ? 'success' : 'error'}>
                {pricing.data?.available ? '可用' : '不可用'}
              </Badge>
              <span className="text-sm text-muted-foreground">
                共 {formatNumber(pricing.data?.modelCount ?? 0)} 个模型
              </span>
            </div>
            {pricing.data?.lastError && (
              <div className="whitespace-pre-wrap break-words rounded-lg border border-destructive/30 bg-destructive/5 p-2 text-xs text-destructive">
                {pricing.data.lastError}
              </div>
            )}
            {(pricing.data?.unpricedModels?.length ?? 0) > 0 && (
              <div className="flex flex-wrap items-center gap-2 rounded-lg border border-warning/30 bg-warning/5 p-2 text-xs text-warning">
                <span>未配置价格</span>
                {pricing.data?.unpricedModels.map((model) => (
                  <Button key={model} variant="outline" size="xs" onClick={() => setPriceDialogModel(model)}>
                    {model}
                  </Button>
                ))}
              </div>
            )}
          </div>
        </SectionCard>
      </div>

      {/* 模型能力清单 */}
      <SectionCard
        title="模型价格目录"
        description="独立同步文本模型价格，无需本地账号；手动覆盖优先级最高"
        actions={
          <Button size="sm" variant="outline" onClick={() => setPriceDialogModel('')}>
            <Plus className="h-4 w-4" />添加价格
          </Button>
        }
        noPadding
      >
        <div className="space-y-2 border-b p-4">
          <div className="flex gap-2"><Button size="xs" variant={priceView === 'official' ? 'default' : 'outline'} onClick={() => { setPriceView('official'); setPriceLimit(100) }}>Kiro 官方支持</Button><Button size="xs" variant={priceView === 'all' ? 'default' : 'outline'} onClick={() => { setPriceView('all'); setPriceLimit(100) }}>完整价格库</Button></div>
          {priceView === 'official' && <p className="text-xs text-muted-foreground">官方目录快照：{officialCatalog.fetchedOn} · <a href={officialCatalog.sourceUrl} target="_blank" rel="noreferrer" className="underline">来源</a>。积分倍率与美元 Token 单价独立；缺少单价显示未定价。{officialCatalog.creditRateNotice}</p>}
          {priceView === 'official' && pricing.error && <p role="status" className="text-xs text-amber-600">价格加载失败：{extractErrorMessage(pricing.error)}。官方目录仍可查看，单价以最近成功数据为准。</p>}
          <div className="relative">
            <Search className="absolute left-3 top-2.5 h-4 w-4 text-muted-foreground" />
            <Input
              className="pl-9"
              aria-label="搜索模型价格"
              placeholder="搜索模型 ID 或供应商前缀"
              value={priceSearch}
              onChange={(event) => { setPriceSearch(event.target.value); setPriceLimit(100) }}
            />
          </div>
          {pricing.data?.sourceUrl && <p className="break-all text-xs text-muted-foreground">来源：{pricing.data.sourceUrl}</p>}
        </div>
        {priceView === 'all' && pricing.isLoading ? (
          <LoadingState text="加载价格目录..." className="py-8" />
        ) : priceView === 'all' && pricing.error ? (
          <ErrorState message={extractErrorMessage(pricing.error)} />
        ) : priceView === 'all' && !pricing.data?.models.length ? (
          <EmptyState title="暂无价格数据" description="点击「同步价格」获取模型价格目录" />
        ) : !filteredPrices.length ? (
          <EmptyState title="没有匹配的价格" description="尝试其它型号或供应商前缀" />
        ) : (
          <div className="scrollbar-thin overflow-x-auto">
            <Table className="min-w-[1020px]">
              <TableHeader>
                <TableRow>
                  <TableHead>模型 ID</TableHead>
                  <TableHead>来源</TableHead>
                  {priceView === 'official' && <><TableHead className="text-right">官方积分倍率</TableHead><TableHead className="text-right">窗口</TableHead></>}
                  <TableHead className="text-right">输入价格/M</TableHead>
                  <TableHead className="text-right">输出价格/M</TableHead>
                  <TableHead className="text-right">缓存写入 5 分钟/M</TableHead>
                  <TableHead className="text-right">缓存写入 1 小时/M</TableHead>
                  <TableHead className="text-right">缓存读取/M</TableHead>
                  <TableHead className="w-20" />
                </TableRow>
              </TableHeader>
              <TableBody>
                {filteredPrices.slice(0, priceLimit).map((item) => (
                  <TableRow key={item.model}>
                    <TableCell className="font-mono text-xs max-w-[260px]">
                      <div className="truncate" title={item.model}>{item.officialName && !officialCatalog.models.some((model) => model.model === item.model) ? item.officialName : canonicalModelId(item.model)}</div>
                    </TableCell>
                    <TableCell>
                      <Badge tone={item.pricing ? sourceTone(item.source) : 'warning'}>{item.pricing ? sourceLabel(item.source) : '未定价'}</Badge>
                    </TableCell>
                    {priceView === 'official' && <><TableCell className="text-right font-mono text-xs tabular-nums">{item.creditRate}</TableCell><TableCell className="text-right font-mono text-xs tabular-nums">{item.context}</TableCell></>}
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing?.inputCostPerToken)}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing?.outputCostPerToken)}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing?.cacheCreationInputTokenCost)}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing?.cacheCreation1hInputTokenCost)}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing?.cacheReadInputTokenCost)}</TableCell>
                    <TableCell>
                      <div className="flex items-center justify-end gap-1">
                        <Button variant="ghost" size="xs" title="编辑价格" onClick={() => setPriceDialogModel(item.model)}>
                          <Pencil className="h-3.5 w-3.5" />
                        </Button>
                        {item.source === 'manual' && (
                          <Button
                            variant="ghost"
                            size="xs"
                            className="text-destructive hover:text-destructive"
                            title="删除手动价格"
                            disabled={deletePrice.isPending}
                            onClick={() => { if (item.pricing) void handleDeletePrice({ ...item, pricing: item.pricing }) }}
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </Button>
                        )}
                      </div>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
            <div className="flex items-center justify-between gap-3 border-t p-3">
              <span className="text-xs text-muted-foreground">显示 {formatNumber(Math.min(priceLimit, filteredPrices.length))} / {formatNumber(filteredPrices.length)} 条价格</span>
              {priceLimit < filteredPrices.length && <Button variant="outline" size="sm" onClick={() => setPriceLimit((limit) => limit + 100)}>加载更多</Button>}
            </div>
          </div>
        )}
      </SectionCard>

      <SubscriptionModelListsSection />

      <SectionCard
        title="模型清单"
        description="对外列出仅控制 /v1/models 可发现性，不改变调用权限或计价；手动模型可编辑或删除"
        noPadding
      >
        {capabilities.isLoading ? (
          <LoadingState text="加载模型列表..." className="py-8" />
        ) : capabilities.error ? (
          <ErrorState message={extractErrorMessage(capabilities.error)} />
        ) : models.length === 0 ? (
          <EmptyState
            title="暂无模型"
            description="点击「同步能力」获取最新模型列表，或手动添加"
            action={
              <Button size="sm" onClick={() => setAddOpen(true)}>
                <Plus className="h-4 w-4" />手动添加
              </Button>
            }
          />
        ) : (
          <div className="scrollbar-thin overflow-x-auto">
            <Table className="min-w-[1100px]">
              <TableHeader>
                <TableRow>
                  <TableHead>模型 ID</TableHead>
                  <TableHead>对外列出</TableHead>
                  <TableHead>显示名称</TableHead>
                  <TableHead className="text-right">最大输入</TableHead>
                  <TableHead className="text-right">最大输出</TableHead>
                  <TableHead>缓存支持</TableHead>
                  <TableHead>输入类型</TableHead>
                  <TableHead className="text-right">输入价格/M</TableHead>
                  <TableHead className="text-right">输出价格/M</TableHead>
                  <TableHead className="text-right">缓存写入 5 分钟/M</TableHead>
                  <TableHead className="text-right">缓存写入 1 小时/M</TableHead>
                  <TableHead className="text-right">缓存读取/M</TableHead>
                  <TableHead>来源</TableHead>
                  <TableHead className="w-20" />
                </TableRow>
              </TableHeader>
              <TableBody>
                {models.map((item) => {
                  const priceItem = findPricing(priceIndex, item.model)
                  const price = priceItem?.pricing
                  const manual = isManual(item)
                  return (
                    <TableRow key={item.model}>
                      <TableCell className="font-mono text-xs max-w-[180px]">
                        <div className="truncate" title={item.model}>{canonicalModelId(item.model)}</div>
                      </TableCell>
                      <TableCell><Switch checked={item.listed !== false} disabled={listed.isPending} aria-label={`列出 ${item.model}`} onCheckedChange={(value) => listed.mutate({ model: item.model, listed: value }, { onError: (error) => toast.error(extractErrorMessage(error)) })} /></TableCell>
                      <TableCell className="text-sm text-muted-foreground max-w-[140px]">
                        <div className="truncate">{item.displayName || '—'}</div>
                      </TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">
                        {formatTokens(item.maxInputTokens)}
                      </TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">
                        {formatTokens(item.maxOutputTokens)}
                      </TableCell>
                      <TableCell>
                        {item.supportsPromptCaching ? (
                          <Badge tone="success">支持</Badge>
                        ) : (
                          <span className="text-xs text-muted-foreground/50">—</span>
                        )}
                      </TableCell>
                      <TableCell className="max-w-[140px] text-xs text-muted-foreground">
                        <div className="truncate" title={item.supportedInputTypes?.join(', ') || ''}>
                          {item.supportedInputTypes?.length ? item.supportedInputTypes.join(', ') : '—'}
                        </div>
                      </TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">
                        {formatUsdPerM(price?.inputCostPerToken)}
                      </TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">
                        {formatUsdPerM(price?.outputCostPerToken)}
                      </TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">
                        {formatUsdPerM(price?.cacheCreationInputTokenCost)}
                      </TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">
                        {formatUsdPerM(price?.cacheCreation1hInputTokenCost)}
                      </TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">
                        {formatUsdPerM(price?.cacheReadInputTokenCost)}
                      </TableCell>
                      <TableCell>
                        <Badge tone={sourceTone(item.source)}>
                          {sourceLabel(manual ? 'manual' : item.source)}
                        </Badge>
                      </TableCell>
                      <TableCell>
                        {manual && (
                          <div className="flex items-center gap-1">
                            <Button
                              variant="ghost"
                              size="xs"
                              onClick={() => setEditTarget(item)}
                            >
                              编辑
                            </Button>
                            <Button
                              variant="ghost"
                              size="xs"
                              className="text-destructive hover:text-destructive"
                              onClick={() => handleDelete(item)}
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </Button>
                          </div>
                        )}
                      </TableCell>
                    </TableRow>
                  )
                })}
              </TableBody>
            </Table>
          </div>
        )}
      </SectionCard>

      {/* 弹窗 */}
      <EditModelDialog
        open={addOpen}
        onClose={() => setAddOpen(false)}
      />
      {editTarget && (
        <EditModelDialog
          open
          initial={editTarget}
          initialPricing={findPricing(priceIndex, editTarget.model)?.pricing}
          onClose={() => setEditTarget(null)}
        />
      )}
      <SyncCapabilitiesDialog open={syncOpen} onClose={() => setSyncOpen(false)} />
      {priceDialogModel !== null && (
        <EditModelPriceDialog
          initialModel={priceDialogModel}
          initialPricing={priceDialogModel ? findPricing(priceIndex, priceDialogModel)?.pricing : undefined}
          pending={upsertPrice.isPending}
          onClose={() => setPriceDialogModel(null)}
          onSave={(payload) => upsertPrice.mutate(payload, {
            onSuccess: () => {
              toast.success(`已保存 ${payload.model} 的价格`)
              setPriceDialogModel(null)
            },
            onError: (error) => toast.error(`保存失败: ${extractErrorMessage(error)}`),
          })}
        />
      )}
    </PageContainer>
  )
}

// ─── 能力编辑弹窗 ─────────────────────────────────────────────────────────────

interface EditModelDialogProps {
  open: boolean
  initial?: ModelCapabilityItem
  initialPricing?: ModelPricing
  onClose: () => void
}

function EditModelDialog({ open, initial, initialPricing, onClose }: EditModelDialogProps) {
  const upsert = useUpsertManualModel()
  const [form, setForm] = useState<ManualModelForm>(() => formFromModel(initial, initialPricing))

  useEffect(() => {
    if (open) setForm(formFromModel(initial, initialPricing))
  }, [initial, initialPricing, open])

  const update = <K extends keyof ManualModelForm>(key: K, value: ManualModelForm[K]) =>
    setForm((prev) => ({ ...prev, [key]: value }))

  const updateInputType = (type: keyof ManualModelForm['supportedInputTypes'], enabled: boolean) =>
    setForm((prev) => ({
      ...prev,
      supportedInputTypes: { ...prev.supportedInputTypes, [type]: enabled },
    }))

  const handleSave = () => {
    if (!form.model.trim()) return toast.error('模型名称不能为空')
    let payload: UpsertManualModelRequest
    try {
      payload = buildManualPayload(form)
    } catch (error) {
      toast.error(extractErrorMessage(error))
      return
    }
    upsert.mutate(payload, {
      onSuccess: () => {
        toast.success(`模型 ${payload.model} 已保存`)
        onClose()
      },
      onError: (e) => toast.error(`保存失败: ${extractErrorMessage(e)}`),
    })
  }

  return (
    <Dialog open={open} onOpenChange={(v) => !v && onClose()}>
      <DialogContent width="max-w-4xl">
        <DialogHeader>
          <DialogTitle>{initial ? '编辑模型能力' : '手动添加模型'}</DialogTitle>
        </DialogHeader>
        <DialogBody className="space-y-4">
          <div className="grid gap-3 md:grid-cols-2">
            <div className="space-y-1.5">
              <Label>模型 ID</Label>
              <Input
                value={form.model}
                placeholder="claude-opus-4-5"
                disabled={!!initial || upsert.isPending}
                onChange={(e) => update('model', e.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label>显示名称（可选）</Label>
              <Input
                value={form.displayName}
                placeholder="Claude Opus 4.5"
                disabled={upsert.isPending}
                onChange={(e) => update('displayName', e.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label>最大输入 Token</Label>
              <Input
                type="number"
                min={1}
                value={form.maxInputTokens}
                placeholder="200000"
                disabled={upsert.isPending}
                onChange={(e) => update('maxInputTokens', e.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label>最大输出 Token</Label>
              <Input
                type="number"
                min={1}
                value={form.maxOutputTokens}
                placeholder="64000"
                disabled={upsert.isPending}
                onChange={(e) => update('maxOutputTokens', e.target.value)}
              />
            </div>
            <div className="space-y-1.5">
              <Label>输入类型</Label>
              <div className="flex h-9 items-center gap-4">
                {(['TEXT', 'IMAGE'] as const).map((type) => (
                  <label key={type} className="flex items-center gap-2 text-sm">
                    <Checkbox
                      checked={form.supportedInputTypes[type]}
                      disabled={upsert.isPending}
                      onCheckedChange={(checked) => updateInputType(type, checked === true)}
                    />
                    {type}
                  </label>
                ))}
              </div>
            </div>
            <div className="flex items-center gap-3">
              <Switch
                checked={form.supportsPromptCaching}
                disabled={upsert.isPending}
                onCheckedChange={(checked) => update('supportsPromptCaching', checked)}
              />
              <span className="text-sm">支持 Prompt Caching</span>
            </div>
            <div className="space-y-1.5 md:col-span-2">
              <Label>描述（可选）</Label>
              <Textarea
                rows={3}
                value={form.description}
                disabled={upsert.isPending}
                placeholder="用于说明模型能力或适用场景"
                onChange={(e) => update('description', e.target.value)}
              />
            </div>
          </div>

          <div className="rounded-lg bg-muted/30 p-3">
            <label className="flex items-center gap-2 text-sm font-medium">
              <Checkbox
                checked={form.includePricing}
                disabled={upsert.isPending}
                onCheckedChange={(checked) => update('includePricing', checked === true)}
              />
              同时维护价格
            </label>
            <p className="mt-1 text-xs text-muted-foreground">
              关闭后保存会清除该手动模型的价格；开启后按每百万 Token 填写，缓存价格留空时使用后端默认规则。
            </p>
            {form.includePricing && (
              <div className="mt-3 grid gap-3 md:grid-cols-4">
                <div className="space-y-1.5">
                  <Label>输入 $/M</Label>
                  <Input
                    type="number"
                    min={0}
                    step="0.000001"
                    value={form.inputCostPerMillion}
                    disabled={upsert.isPending}
                    onChange={(e) => update('inputCostPerMillion', e.target.value)}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label>输出 $/M</Label>
                  <Input
                    type="number"
                    min={0}
                    step="0.000001"
                    value={form.outputCostPerMillion}
                    disabled={upsert.isPending}
                    onChange={(e) => update('outputCostPerMillion', e.target.value)}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label>缓存写入 5 分钟 $/M</Label>
                  <Input
                    type="number"
                    min={0}
                    step="0.000001"
                    value={form.cacheCreationInputCostPerMillion}
                    disabled={upsert.isPending}
                    placeholder="留空按输入 × 1.25"
                    onChange={(e) => update('cacheCreationInputCostPerMillion', e.target.value)}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label>缓存写入 1 小时 $/M</Label>
                  <Input
                    type="number"
                    min={0}
                    step="0.000001"
                    value={form.cacheCreation1hInputCostPerMillion}
                    disabled={upsert.isPending}
                    placeholder="留空按输入 × 2"
                    onChange={(e) => update('cacheCreation1hInputCostPerMillion', e.target.value)}
                  />
                </div>
                <div className="space-y-1.5">
                  <Label>缓存读取 $/M</Label>
                  <Input
                    type="number"
                    min={0}
                    step="0.000001"
                    value={form.cacheReadInputCostPerMillion}
                    disabled={upsert.isPending}
                    onChange={(e) => update('cacheReadInputCostPerMillion', e.target.value)}
                  />
                </div>
              </div>
            )}
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" size="sm" onClick={onClose}>取消</Button>
          <Button size="sm" disabled={upsert.isPending} onClick={handleSave}>
            {upsert.isPending ? <Spinner size="sm" /> : null}
            保存
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

interface EditModelPriceDialogProps {
  initialModel: string
  initialPricing?: ModelPricing
  pending: boolean
  onClose: () => void
  onSave: (payload: UpsertManualModelPriceRequest) => void
}

function EditModelPriceDialog({
  initialModel,
  initialPricing,
  pending,
  onClose,
  onSave,
}: EditModelPriceDialogProps) {
  const [model, setModel] = useState(initialModel)
  const [input, setInput] = useState(dollarsPerMillion(initialPricing?.inputCostPerToken))
  const [output, setOutput] = useState(dollarsPerMillion(initialPricing?.outputCostPerToken))
  const [cache5m, setCache5m] = useState(dollarsPerMillion(initialPricing?.cacheCreationInputTokenCost))
  const [cache1h, setCache1h] = useState(dollarsPerMillion(initialPricing?.cacheCreation1hInputTokenCost))
  const [cacheRead, setCacheRead] = useState(dollarsPerMillion(initialPricing?.cacheReadInputTokenCost))

  const handleSave = () => {
    const modelId = model.trim().toLowerCase()
    const values = [input, output, cache5m, cache1h, cacheRead].map(optionalNumber)
    const [inputPrice, outputPrice, cache5mPrice, cache1hPrice, cacheReadPrice] = values
    if (!modelId) return toast.error('模型 ID 不能为空')
    if (
      inputPrice === undefined || outputPrice === undefined ||
      values.some((value) => value !== undefined && (!Number.isFinite(value) || value < 0)) ||
      (inputPrice === 0 && outputPrice === 0)
    ) {
      return toast.error('输入价和输出价必须填写有效价格，且不能同时为 0')
    }
    onSave({
      model: modelId,
      pricing: {
        inputCostPerMillion: inputPrice,
        outputCostPerMillion: outputPrice,
        cacheCreationInputCostPerMillion: cache5mPrice,
        cacheCreation1hInputCostPerMillion: cache1hPrice,
        cacheReadInputCostPerMillion: cacheReadPrice,
      },
    })
  }

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent width="max-w-2xl">
        <DialogHeader>
          <DialogTitle>{initialPricing ? '编辑模型价格' : '添加模型价格'}</DialogTitle>
        </DialogHeader>
        <DialogBody className="space-y-4">
          <div className="space-y-1.5">
            <Label>模型 ID</Label>
            <Input
              value={model}
              placeholder="claude-fable-5-1"
              disabled={pending || Boolean(initialModel)}
              onChange={(event) => setModel(event.target.value)}
            />
          </div>
          <div className="grid gap-3 md:grid-cols-2">
            <PriceInput label="输入 $/M" value={input} pending={pending} onChange={setInput} />
            <PriceInput label="输出 $/M" value={output} pending={pending} onChange={setOutput} />
            <PriceInput label="缓存写入 5 分钟 $/M" value={cache5m} pending={pending} placeholder="留空按输入 × 1.25" onChange={setCache5m} />
            <PriceInput label="缓存写入 1 小时 $/M" value={cache1h} pending={pending} placeholder="留空按输入 × 2" onChange={setCache1h} />
            <PriceInput label="缓存读取 $/M" value={cacheRead} pending={pending} placeholder="留空按输入 × 0.1" onChange={setCacheRead} />
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" size="sm" onClick={onClose}>取消</Button>
          <Button size="sm" disabled={pending} onClick={handleSave}>
            {pending ? <Spinner size="sm" /> : null}
            保存价格
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

function PriceInput({
  label,
  value,
  pending,
  placeholder,
  onChange,
}: {
  label: string
  value: string
  pending: boolean
  placeholder?: string
  onChange: (value: string) => void
}) {
  return (
    <div className="space-y-1.5">
      <Label>{label}</Label>
      <Input
        type="number"
        min={0}
        step="0.000001"
        value={value}
        placeholder={placeholder}
        disabled={pending}
        onChange={(event) => onChange(event.target.value)}
      />
    </div>
  )
}
