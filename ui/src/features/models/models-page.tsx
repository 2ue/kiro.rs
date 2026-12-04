import {
EmptyState,
ErrorState,
Field,
FieldGrid,
LoadingState,
ModalShell,
PageContainer,
PageHeader,
SectionCard,
Toolbar,
ToolbarActions,
ToolbarSearch,
useConfirm,
} from '@/components/patterns'
import {
Badge,
Button,
Checkbox,
Input,
Spinner,
Switch,
Table,
TableBody,
TableCell,
TableHead,
TableHeader,
TableRow,
Textarea,
Tabs,
TabsList,
TabsTrigger,
} from '@/components/ui'
import { useAdoptModelCatalog, useDiscoverModelCatalog, useSetModelListed } from '@/hooks/use-models'
import {
useDeleteManualModel,
useModelCapabilities,
useModelPricing,
useSyncModelPricing,
useUpsertManualModel,
} from '@/hooks/use-usage'
import { formatDate, formatNumber } from '@/lib/format'
import { extractErrorMessage } from '@/lib/utils'
import type { ModelCapabilityItem,ModelCatalogCandidate,ModelCatalogDiscoverResponse,ModelPriceItem,ModelPricing,UpsertManualModelRequest } from '@/types/api'
import {
CloudDownload,
Pencil,
Plus,
RefreshCw,
Trash2,
} from 'lucide-react'
import { useEffect,useMemo,useState } from 'react'
import { toast } from 'sonner'
import { useSearchParams } from 'react-router-dom'
import type { Platform } from '@/types/routes'
import { buildManualPayload, formFromModel, normalizeModelKey, type ManualModelForm } from './model-form'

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
  switch (source) {
    case 'manual': return '手动添加'
    case 'synced': return '同步加入'
    case 'anthropic-seed':
    case 'built-in': return '内置'
    case 'litellm': return '价格源'
    case undefined: return '同步'
    default: return source
  }
}

function sourceTone(source?: string): 'neutral' | 'primary' | 'secondary' | 'success' | 'warning' | 'error' | 'info' {
  if (source === 'manual') return 'primary'
  if (source === 'synced') return 'info'
  if (source === 'built-in' || source === 'anthropic-seed') return 'secondary'
  if (source === 'litellm') return 'success'
  return 'neutral'
}

function addModelKeyAliases(model: string, target: Set<string>) {
  const normalized = model.trim().toLowerCase()
  if (!normalized) return
  target.add(normalized)
  const slashIndex = normalized.lastIndexOf('/')
  if (slashIndex >= 0 && slashIndex + 1 < normalized.length) {
    target.add(normalized.slice(slashIndex + 1))
  }
  for (const value of Array.from(target)) {
    const dotVersion = value.match(/^(claude-(?:opus|sonnet|haiku)-\d+)-(\d+)(-.+)?$/)
    if (dotVersion) {
      target.add(`${dotVersion[1]}.${dotVersion[2]}${dotVersion[3] ?? ''}`)
    }
    const dashVersion = value.match(/^(claude-(?:opus|sonnet|haiku)-\d+)\.(\d+)(-.+)?$/)
    if (dashVersion) {
      target.add(`${dashVersion[1]}-${dashVersion[2]}${dashVersion[3] ?? ''}`)
    }
  }
}

function modelKeyAliases(model: string, platform: Platform): string[] {
  if (platform === 'gemini') return [normalizeModelKey(model, platform)]
  const aliases = new Set<string>()
  addModelKeyAliases(model, aliases)
  return Array.from(aliases)
}

function pricingIndex(items: ModelPriceItem[], platform: Platform): Map<string, ModelPriceItem> {
  const map = new Map<string, ModelPriceItem>()
  for (const item of items) {
    for (const alias of modelKeyAliases(item.model, platform)) {
      if (!map.has(alias)) map.set(alias, item)
    }
  }
  return map
}

function findPricing(index: Map<string, ModelPriceItem>, model: string, platform: Platform): ModelPriceItem | undefined {
  for (const alias of modelKeyAliases(model, platform)) {
    const item = index.get(alias)
    if (item) return item
  }
  return undefined
}

// ─── SyncCapabilitiesDialog ──────────────────────────────────────────────────

// ─── ModelsPage ───────────────────────────────────────────────────────────────

export function ModelsPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const platform: Platform = searchParams.get('platform') === 'gemini' ? 'gemini' : 'claude'
  return <ModelsPlatformPage key={platform} platform={platform} onPlatformChange={(value) => {
    const next = new URLSearchParams(searchParams)
    next.set('platform', value)
    setSearchParams(next, { replace: true })
  }} />
}

function ModelsPlatformPage({ platform, onPlatformChange }: { platform: Platform; onPlatformChange: (value: Platform) => void }) {
  const listedMutation = useSetModelListed()
  const capabilities = useModelCapabilities(platform)
  const pricing = useModelPricing(60000, platform)
  const syncPrice = useSyncModelPricing(platform)
  const deleteModel = useDeleteManualModel()
  const discover = useDiscoverModelCatalog()
  const confirm = useConfirm()

  const [editTarget, setEditTarget] = useState<ModelCapabilityItem | null>(null)
  const [addOpen, setAddOpen] = useState(false)
  const [discovered, setDiscovered] = useState<ModelCatalogDiscoverResponse | null>(null)
  const [search, setSearch] = useState('')
  const [onlyListed, setOnlyListed] = useState(false)
  const [priceSearch, setPriceSearch] = useState('')

  const capStatus = capabilities.data?.byPlatform?.[platform] ?? capabilities.data
  const priceStatus = pricing.data?.byPlatform?.[platform] ?? pricing.data
  const models = (capStatus?.models ?? []).filter((item) => item.platform === platform)
  const priceIndex = useMemo(() => pricingIndex((priceStatus?.models ?? []).filter((item) => item.platform === platform), platform), [priceStatus?.models, platform])
  const keyword = search.trim().toLowerCase()
  const visible = models.filter((m) =>
    (!keyword || `${m.model} ${m.displayName}`.toLowerCase().includes(keyword)) && (!onlyListed || m.listed),
  )
  const listedCount = models.filter((m) => m.listed).length
  const priceKeyword = priceSearch.trim().toLowerCase()
  const visiblePrices = (priceStatus?.models ?? []).filter((item) => item.platform === platform && (!priceKeyword || item.model.toLowerCase().includes(priceKeyword)))

  const handleDelete = async (item: ModelCapabilityItem) => {
    const ok = await confirm({
      title: '删除模型',
      message: `确定删除「${item.model}」？此操作无法撤销。`,
      confirmText: '删除',
      tone: 'danger',
    })
    if (!ok) return
    deleteModel.mutate({ model: item.model, platform: item.platform }, {
      onSuccess: () => toast.success(`已删除模型 ${item.model}`),
      onError: (e) => toast.error(`删除失败: ${extractErrorMessage(e)}`),
    })
  }

  const startDiscover = () =>
    discover.mutate(platform, {
      onSuccess: (data) => {
        if (data.platform !== platform) return toast.error('来源返回的平台与当前平台不一致')
        setDiscovered(data)
      },
      onError: (e) => toast.error(`拉取模型来源失败: ${extractErrorMessage(e)}`),
    })

  const capLastSync = capStatus?.lastSyncedAt ? formatDate(capStatus.lastSyncedAt) : '—'
  const priceLastSync = priceStatus?.lastSyncedAt ? formatDate(priceStatus.lastSyncedAt) : '—'

  return (
    <PageContainer>
      <PageHeader
        actions={
          <div className="flex items-center gap-2">
            <Button
              variant="outline"
              disabled={syncPrice.isPending}
              onClick={() =>
                syncPrice.mutate(undefined, {
                  onSuccess: (status) => {
                    const current = status.byPlatform?.[platform] ?? status
                    if (current.lastError) toast.warning(`价格同步失败，继续使用当前价格: ${current.lastError}`)
                    else toast.success('价格目录已同步')
                  },
                  onError: (e) => toast.error(`同步失败: ${extractErrorMessage(e)}`),
                })
              }
            >
              {syncPrice.isPending ? <Spinner size="sm" /> : <RefreshCw />}
              同步价格
            </Button>
            <Button variant="outline" disabled={discover.isPending} onClick={startDiscover}>
              {discover.isPending ? <Spinner size="sm" /> : <CloudDownload />}
              从来源同步模型
            </Button>
            <Button onClick={() => setAddOpen(true)}>
              <Plus />
              手动添加
            </Button>
          </div>
        }
      />

      <Tabs value={platform} onValueChange={(value) => onPlatformChange(value as Platform)}>
        <TabsList><TabsTrigger value="claude">Claude</TabsTrigger><TabsTrigger value="gemini">Gemini</TabsTrigger></TabsList>
      </Tabs>
      <div className="grid gap-3 sm:grid-cols-2">
        <SectionCard title="模型目录" description={`来源: ${sourceLabel(capStatus?.source)} · 最后同步: ${capLastSync}`}>
          <div className="space-y-2">
            <div className="flex items-center gap-2">
              <Badge tone={capStatus?.available ? 'success' : 'error'}>{capStatus?.available ? '可用' : '不可用'}</Badge>
              <span className="text-sm text-muted-foreground">共 {formatNumber(models.length)} 个模型，对外列出 {formatNumber(listedCount)} 个</span>
            </div>
            {capStatus?.lastError && (
              <div className="whitespace-pre-wrap break-words rounded-lg border border-destructive/30 bg-destructive/5 p-2 text-xs text-destructive">{capStatus.lastError}</div>
            )}
          </div>
        </SectionCard>
        <SectionCard title="价格目录" description={`来源: ${sourceLabel(priceStatus?.source)} · 最后同步: ${priceLastSync}`}>
          <div className="space-y-2">
            <div className="flex items-center gap-2">
              <Badge tone={priceStatus?.available ? 'success' : 'error'}>{priceStatus?.available ? '可用' : '不可用'}</Badge>
              <span className="text-sm text-muted-foreground">共 {formatNumber(priceStatus?.modelCount ?? 0)} 个模型有价格</span>
            </div>
            {priceStatus?.lastError && (
              <div className="whitespace-pre-wrap break-words rounded-lg border border-destructive/30 bg-destructive/5 p-2 text-xs text-destructive">{priceStatus.lastError}</div>
            )}
          </div>
        </SectionCard>
      </div>

      <SectionCard
        title="模型清单"
        description={`对外 ${platform === 'gemini' ? '/v1beta/models' : '/v1/models'} 只返回“列出”打开的模型。手动模型可编辑或删除；价格只在当前平台内匹配。`}
        noPadding
      >
        <div className="border-b px-4 py-3">
          <Toolbar>
            <ToolbarSearch value={search} onChange={setSearch} placeholder="搜索模型 ID 或显示名" />
            <ToolbarActions>
              <label className="flex items-center gap-2 text-sm">
                <Switch checked={onlyListed} onCheckedChange={setOnlyListed} aria-label="只看已列出" />
                只看已列出
              </label>
              <span className="text-xs text-muted-foreground">{visible.length} / {models.length}</span>
            </ToolbarActions>
          </Toolbar>
        </div>
        {capabilities.isLoading ? (
          <LoadingState text="加载模型列表..." className="py-8" />
        ) : capabilities.error ? (
          <ErrorState message={extractErrorMessage(capabilities.error)} />
        ) : models.length === 0 ? (
          <EmptyState title="暂无模型" description="从来源同步，或手动添加" action={<Button size="sm" onClick={startDiscover}><CloudDownload />从来源同步模型</Button>} />
        ) : visible.length === 0 ? (
          <EmptyState title="没有匹配的模型" description="换个关键字或取消筛选。" />
        ) : (
          <div className="scrollbar-thin overflow-x-auto">
            <Table className="min-w-[960px]">
              <TableHeader>
                <TableRow>
                  <TableHead className="w-10 text-right">#</TableHead>
                  <TableHead>模型 ID</TableHead>
                  <TableHead>显示名称</TableHead>
                  <TableHead className="text-right">最大输入</TableHead>
                  <TableHead className="text-right">最大输出</TableHead>
                  <TableHead>缓存</TableHead>
                  <TableHead className="text-right">输入 $/M</TableHead>
                  <TableHead className="text-right">输出 $/M</TableHead>
                  <TableHead className="text-right">缓存读 $/M</TableHead>
                  <TableHead>列出</TableHead>
                  <TableHead>来源</TableHead>
                  <TableHead className="w-20" />
                </TableRow>
              </TableHeader>
              <TableBody>
                {visible.map((item, index) => {
                  const price = findPricing(priceIndex, item.model, platform)?.pricing
                  const manual = isManual(item)
                  return (
                    <TableRow key={item.model} className={item.listed ? undefined : 'opacity-60'}>
                      <TableCell className="text-right font-mono text-xs tabular-nums text-muted-foreground">{index + 1}</TableCell>
                      <TableCell className="font-mono text-xs max-w-[220px]"><div className="truncate" title={item.model}>{item.model}</div></TableCell>
                      <TableCell className="text-sm text-muted-foreground max-w-[160px]"><div className="truncate">{item.displayName || '—'}</div></TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">{formatTokens(item.maxInputTokens)}</TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">{formatTokens(item.maxOutputTokens)}</TableCell>
                      <TableCell>{item.supportsPromptCaching ? <Badge size="xs" tone="success">支持</Badge> : <span className="text-xs text-muted-foreground/50">—</span>}</TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(price?.inputCostPerToken)}</TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(price?.outputCostPerToken)}</TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(price?.cacheReadInputTokenCost)}</TableCell>
                      <TableCell>
                        <Switch
                          checked={item.listed}
                          disabled={listedMutation.isPending}
                          aria-label={`对外列出 ${item.model}`}
                          onCheckedChange={(listed) =>
                            listedMutation.mutate({ model: item.model, listed, platform: item.platform }, {
                              onSuccess: () => toast.success(listed ? `${item.model} 已对外列出` : `${item.model} 已隐藏`),
                              onError: (error) => toast.error(extractErrorMessage(error)),
                            })
                          }
                        />
                      </TableCell>
                      <TableCell><Badge size="xs" tone={sourceTone(manual ? 'manual' : item.source)}>{sourceLabel(manual ? 'manual' : item.source)}</Badge></TableCell>
                      <TableCell>
                        {manual && (
                          <div className="flex items-center gap-1">
                            <Button variant="ghost" size="icon-xs" title="编辑" aria-label={`编辑 ${item.model}`} onClick={() => setEditTarget(item)}><Pencil /></Button>
                            <Button variant="ghost" size="icon-xs" className="text-destructive hover:text-destructive" title="删除" aria-label={`删除 ${item.model}`} onClick={() => handleDelete(item)}><Trash2 /></Button>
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

      <SectionCard
        title="价格目录"
        description={priceStatus?.sourceUrl || '同步后展示用于计费和成本估算的模型价格'}
        noPadding
      >
        {pricing.isLoading ? (
          <LoadingState text="加载价格目录..." className="py-8" />
        ) : pricing.error ? (
          <ErrorState message={extractErrorMessage(pricing.error)} />
        ) : !priceStatus?.models.length ? (
          <EmptyState title="暂无价格数据" description="点击「同步价格」获取模型价格目录" />
        ) : (
          <>
          <div className="px-5 pt-4">
            <Toolbar>
              <ToolbarSearch value={priceSearch} onChange={setPriceSearch} placeholder="搜索价格目录里的模型 ID" />
              <ToolbarActions>
                <span className="text-xs text-muted-foreground">{visiblePrices.length} / {priceStatus?.models.length ?? 0}</span>
              </ToolbarActions>
            </Toolbar>
          </div>
          {visiblePrices.length === 0 ? (
            <EmptyState title="没有匹配的模型" description="换个关键字。" />
          ) : (
          <div className="scrollbar-thin overflow-x-auto">
            <Table className="min-w-[860px]">
              <TableHeader>
                <TableRow>
                  <TableHead className="w-10 text-right">#</TableHead>
                  <TableHead>模型 ID</TableHead>
                  <TableHead>来源</TableHead>
                  <TableHead className="text-right">输入 $/M</TableHead>
                  <TableHead className="text-right">输出 $/M</TableHead>
                  {platform === 'claude' && <TableHead className="text-right">缓存写 5 分钟 $/M</TableHead>}
                  {platform === 'claude' && <TableHead className="text-right">缓存写 1 小时 $/M</TableHead>}
                  <TableHead className="text-right">缓存读 $/M</TableHead>
                  <TableHead className="text-right">分档阈值 / 高档输入·输出·读 $/M</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {visiblePrices.map((item, index) => (
                  <TableRow key={item.model}>
                    <TableCell className="text-right font-mono text-xs tabular-nums text-muted-foreground">{index + 1}</TableCell>
                    <TableCell className="font-mono text-xs max-w-[260px]"><div className="truncate" title={item.model}>{item.model}</div></TableCell>
                    <TableCell><Badge size="xs" tone={sourceTone(item.source)}>{sourceLabel(item.source)}</Badge></TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing.inputCostPerToken)}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing.outputCostPerToken)}</TableCell>
                    {platform === 'claude' && <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing.cacheCreationInputTokenCost)}</TableCell>}
                    {platform === 'claude' && <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing.cacheCreation1hInputTokenCost)}</TableCell>}
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing.cacheReadInputTokenCost)}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{item.pricing.tierThresholdTokens == null ? '—' : `${formatNumber(item.pricing.tierThresholdTokens)} / ${formatUsdPerM(item.pricing.inputCostPerTokenAboveThreshold ?? item.pricing.inputCostPerToken)} · ${formatUsdPerM(item.pricing.outputCostPerTokenAboveThreshold ?? item.pricing.outputCostPerToken)} · ${formatUsdPerM(item.pricing.cacheReadInputTokenCostAboveThreshold ?? item.pricing.cacheReadInputTokenCost)}`}</TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </div>
          )}
          </>
        )}
      </SectionCard>

      <EditModelDialog platform={platform} open={addOpen} onClose={() => setAddOpen(false)} />
      {editTarget && (
        <EditModelDialog platform={platform} open initial={editTarget} initialPricing={findPricing(priceIndex, editTarget.model, platform)?.pricing} onClose={() => setEditTarget(null)} />
      )}
      {discovered && <DiscoverDialog platform={platform} data={discovered} onClose={() => setDiscovered(null)} />}
    </PageContainer>
  )
}

// ─── 从来源同步：弹层确认 ────────────────────────────────────────────────────

function DiscoverDialog({ platform, data, onClose }: { platform: Platform; data: ModelCatalogDiscoverResponse; onClose: () => void }) {
  const adopt = useAdoptModelCatalog()
  const candidates = data.candidates.filter((c) => c.platform === platform)
  const fresh = candidates.filter((c) => !c.inCatalog)
  const [selected, setSelected] = useState<Set<string>>(() => new Set(fresh.map((c) => c.model)))
  const [listed, setListed] = useState(true)
  const toggle = (model: string, on: boolean) =>
    setSelected((prev) => {
      const next = new Set(prev)
      if (on) next.add(model)
      else next.delete(model)
      return next
    })
  const row = (c: ModelCatalogCandidate) => (
    <div key={c.model} className={`flex items-center gap-3 px-3 py-2 ${c.inCatalog ? 'opacity-60' : 'hover:bg-muted/30'}`}>
      <Checkbox checked={c.inCatalog || selected.has(c.model)} disabled={c.inCatalog} onCheckedChange={(v) => toggle(c.model, v === true)} aria-label={`选择 ${c.model}`} />
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-mono text-sm">{c.model}</span>
          <span className="text-xs text-muted-foreground">{c.displayName}</span>
          {c.inCatalog && <Badge size="xs" tone="neutral">已在目录</Badge>}
          {!c.hasPricing && <Badge size="xs" tone="warning">无价格</Badge>}
        </div>
      </div>
      <span className="shrink-0 font-mono text-xs text-muted-foreground">{formatTokens(c.maxInputTokens)} / {formatTokens(c.maxOutputTokens)}</span>
    </div>
  )
  return (
    <ModalShell
      open
      onClose={onClose}
      title="从来源同步模型"
      description={`来源 ${data.source}，${formatDate(data.fetchedAt)} 拉取。勾选要加入目录的模型，确认后才会写入；已在目录里的不会被改动。`}
      width="max-w-3xl"
      footer={
        <>
          <label className="mr-auto flex items-center gap-2 text-sm">
            <Switch checked={listed} onCheckedChange={setListed} aria-label="加入后对外列出" />
            加入后对外列出
          </label>
          <Button variant="outline" onClick={onClose} disabled={adopt.isPending}>取消</Button>
          <Button
            disabled={adopt.isPending || selected.size === 0}
            onClick={() =>
              adopt.mutate({ models: Array.from(selected), listed, platform }, {
                onSuccess: (res) => {
                  toast.success(`已加入 ${res.added.length} 个模型${res.skipped.length ? `，跳过 ${res.skipped.length} 个` : ''}`)
                  onClose()
                },
                onError: (e) => toast.error(`加入失败: ${extractErrorMessage(e)}`),
              })
            }
          >
            {adopt.isPending ? <Spinner size="sm" /> : <Plus />}
            加入所选（{selected.size}）
          </Button>
        </>
      }
    >
      {candidates.length === 0 ? (
        <EmptyState title={`来源里没有可用的 ${platform === 'gemini' ? 'Gemini' : 'Claude'} 模型`} />
      ) : (
        <div className="space-y-4">
          {fresh.length > 0 && (
            <div>
              <div className="mb-2 flex items-center justify-between text-xs text-muted-foreground">
                <span>可加入（{fresh.length}）</span>
                <span className="flex gap-2">
                  <Button size="xs" variant="ghost" onClick={() => setSelected(new Set(fresh.map((c) => c.model)))}>全选</Button>
                  <Button size="xs" variant="ghost" onClick={() => setSelected(new Set())}>清空</Button>
                </span>
              </div>
              <div className="divide-y rounded-md border">{fresh.map(row)}</div>
            </div>
          )}
          {candidates.some((c) => c.inCatalog) && (
            <div>
              <div className="mb-2 text-xs text-muted-foreground">已在目录（{candidates.filter((c) => c.inCatalog).length}）</div>
              <div className="divide-y rounded-md border">{candidates.filter((c) => c.inCatalog).map(row)}</div>
            </div>
          )}
          <p className="text-xs text-muted-foreground">来源地址：<span className="break-all font-mono">{data.sourceUrl}</span></p>
        </div>
      )}
    </ModalShell>
  )
}

// ─── 能力编辑弹窗 ─────────────────────────────────────────────────────────────

interface EditModelDialogProps {
  platform: Platform
  open: boolean
  initial?: ModelCapabilityItem
  initialPricing?: ModelPricing
  onClose: () => void
}

function EditModelDialog({ platform, open, initial, initialPricing, onClose }: EditModelDialogProps) {
  const upsert = useUpsertManualModel()
  const [form, setForm] = useState<ManualModelForm>(() => formFromModel(platform, initial, initialPricing))

  useEffect(() => {
    if (open) setForm(formFromModel(platform, initial, initialPricing))
  }, [platform, initial, initialPricing, open])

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
      payload = buildManualPayload(form, platform)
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

  const num = (key: 'maxInputTokens' | 'maxOutputTokens' | 'inputCostPerMillion' | 'outputCostPerMillion' | 'cacheCreationInputCostPerMillion' | 'cacheCreation1hInputCostPerMillion' | 'cacheReadInputCostPerMillion' | 'tierThresholdTokens' | 'inputCostPerMillionAboveThreshold' | 'outputCostPerMillionAboveThreshold' | 'cacheReadInputCostPerMillionAboveThreshold', label: string, unit: string, extra?: { placeholder?: string; description?: string; step?: string }) => (
    <Field label={label} htmlFor={`model-${key}`} description={extra?.description}>
      <div className="flex min-h-9 items-center gap-2">
        <Input id={`model-${key}`} type="number" inputMode="decimal" className="w-36 shrink-0 tabular-nums" min={0} step={extra?.step ?? '1'} value={form[key]} placeholder={extra?.placeholder} disabled={upsert.isPending} onChange={(e) => update(key, e.target.value)} />
        <span className="shrink-0 text-xs text-muted-foreground">{unit}</span>
      </div>
    </Field>
  )
  return (
    <ModalShell
      open={open}
      onClose={onClose}
      title={initial ? `编辑模型 · ${initial.model}` : `手动添加 ${platform === 'gemini' ? 'Gemini' : 'Claude'} 模型`}
      description={initial ? '只能修改能力参数与价格；模型 ID 不可改。' : '手动添加的模型可随时编辑或删除；价格可选。'}
      width="max-w-3xl"
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={upsert.isPending}>取消</Button>
          <Button disabled={upsert.isPending || !form.model.trim()} onClick={handleSave}>
            {upsert.isPending ? <Spinner size="sm" /> : null}
            保存
          </Button>
        </>
      }
    >
      <div className="space-y-6">
        <FieldGrid min="16rem">
          <Field label="模型 ID" htmlFor="model-id" required description={platform === 'gemini' ? '使用真实模型 ID；仅去除 models/ 前缀，不使用 Claude 别名' : '小写，横杠分隔，例如 claude-opus-4-5'}>
            <Input id="model-id" value={form.model} placeholder={platform === 'gemini' ? '填写真实 Gemini 模型 ID' : 'claude-opus-4-5'} disabled={!!initial || upsert.isPending} onChange={(e) => update('model', e.target.value)} />
          </Field>
          <Field label="显示名称" htmlFor="model-display" description="留空按模型 ID 推导">
            <Input id="model-display" value={form.displayName} placeholder={platform === 'gemini' ? '留空使用模型 ID' : 'Claude Opus 4.5'} disabled={upsert.isPending} onChange={(e) => update('displayName', e.target.value)} />
          </Field>
          {num('maxInputTokens', '最大输入', 'Token', { placeholder: platform === 'gemini' ? '留空表示未知' : '200000' })}
          {num('maxOutputTokens', '最大输出', 'Token', { placeholder: platform === 'gemini' ? '留空表示未知' : '64000' })}
          <Field label="输入类型">
            <div className="flex min-h-9 items-center gap-4">
              {(['TEXT', 'IMAGE'] as const).map((type) => (
                <label key={type} className="flex items-center gap-2 text-sm">
                  <Checkbox checked={form.supportedInputTypes[type]} disabled={upsert.isPending} onCheckedChange={(checked) => updateInputType(type, checked === true)} />
                  {type === 'TEXT' ? '文本' : '图片'}
                </label>
              ))}
            </div>
          </Field>
          <Field label="Prompt Caching" htmlFor="model-caching">
            <div className="flex min-h-9 items-center gap-2">
              <Switch id="model-caching" checked={form.supportsPromptCaching} disabled={upsert.isPending} onCheckedChange={(checked) => update('supportsPromptCaching', checked)} />
              <span className="text-xs text-muted-foreground">{form.supportsPromptCaching ? '支持' : '不支持'}</span>
            </div>
          </Field>
        </FieldGrid>
        <Field label="描述" htmlFor="model-desc">
          <Textarea id="model-desc" rows={2} value={form.description} disabled={upsert.isPending} placeholder="用于说明模型能力或适用场景" onChange={(e) => update('description', e.target.value)} />
        </Field>

        <section className="space-y-4 rounded-lg border bg-muted/20 p-4">
          <Field label="同时维护价格" htmlFor="model-pricing-toggle" description={platform === 'gemini' ? '按每百万 Token 填写；Gemini 缓存写入价固定为 0。分档高价留空时使用对应基础价；关闭会清除手动价格。' : '关闭后保存会清除该模型的手动价格；缓存价格留空时按后端默认规则推导，分档高价留空使用基础价。'}>
            <div className="flex min-h-9 items-center gap-2">
              <Switch id="model-pricing-toggle" checked={form.includePricing} disabled={upsert.isPending} onCheckedChange={(checked) => update('includePricing', checked)} />
              <span className="text-xs text-muted-foreground">{form.includePricing ? '维护' : '不维护'}</span>
            </div>
          </Field>
          {form.includePricing && (
            <FieldGrid min="14rem">
              {num('inputCostPerMillion', '输入', '$/M', { step: '0.000001' })}
              {num('outputCostPerMillion', '输出', '$/M', { step: '0.000001' })}
              {platform === 'claude' && num('cacheCreationInputCostPerMillion', '缓存写 5 分钟', '$/M', { step: '0.000001', placeholder: '输入 × 1.25' })}
              {platform === 'claude' && num('cacheCreation1hInputCostPerMillion', '缓存写 1 小时', '$/M', { step: '0.000001', placeholder: '输入 × 2' })}
              {num('cacheReadInputCostPerMillion', '缓存读', '$/M', { step: '0.000001' })}
              {num('tierThresholdTokens', '分档输入阈值', 'Token', { description: '正整数；留空表示无分档' })}
              {num('inputCostPerMillionAboveThreshold', '高档输入', '$/M', { step: '0.000001', placeholder: '留空继承基础输入价' })}
              {num('outputCostPerMillionAboveThreshold', '高档输出', '$/M', { step: '0.000001', placeholder: '留空继承基础输出价' })}
              {num('cacheReadInputCostPerMillionAboveThreshold', '高档缓存读', '$/M', { step: '0.000001', placeholder: '留空继承基础读取价' })}
            </FieldGrid>
          )}
        </section>
      </div>
    </ModalShell>
  )
}
