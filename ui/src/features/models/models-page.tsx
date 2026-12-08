import {
EmptyState,
ErrorState,
Field,
FieldGrid,
LoadingState,
ModalShell,
PageContainer,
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
DropdownMenu,
DropdownMenuContent,
DropdownMenuItem,
DropdownMenuLabel,
DropdownMenuTrigger,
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
import { useAdoptModelCatalog, useDiscoverModelCatalog, useRemoveCatalogModels, useSetModelListed } from '@/hooks/use-models'
import {
useModelCapabilities,
useModelPricing,
useSyncModelPricing,
useUpsertManualModel,
} from '@/hooks/use-usage'
import { formatDate, formatNumber } from '@/lib/format'
import { extractErrorMessage } from '@/lib/utils'
import type { ModelCapabilityItem,ModelCatalogCandidate,ModelCatalogDiscoverResponse,ModelPriceItem,ModelPricing,UpsertManualModelRequest } from '@/types/api'
import {
ChevronDown,
CloudDownload,
Pencil,
Plus,
RefreshCw,
Trash2,
} from 'lucide-react'
import { useEffect,useMemo,useState,type ComponentProps,type ReactNode } from 'react'
import { toast } from 'sonner'
import { useSearchParams } from 'react-router-dom'
import type { Platform } from '@/types/routes'
import { buildManualPayload, formFromModel, normalizeModelKey, type ManualModelForm } from './model-form'
import { MODEL_PLATFORMS, capabilityStatusFor, modelTabCounts, modelTabFromParam, pricingStatusFor, tabModels, tabPlatforms, tabPrices, type ModelTab } from './model-tabs'
import { PlatformBadge, PlatformMark } from '@/features/shared/platform-filter'
import { AdmissionBadge, CatalogMaintenance } from './catalog-maintenance'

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
    case 'gemini-seed':
    case 'built-in': return '内置'
    case 'litellm': return '价格源'
    case undefined: return '同步'
    default: return source
  }
}

function sourceTone(source?: string): 'neutral' | 'primary' | 'secondary' | 'success' | 'warning' | 'error' | 'info' {
  if (source === 'manual') return 'primary'
  if (source === 'synced') return 'info'
  if (source === 'built-in' || source === 'anthropic-seed' || source === 'gemini-seed') return 'secondary'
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

// ─── ModelsPage ───────────────────────────────────────────────────────────────

const PLATFORM_NAME: Record<Platform, string> = { claude: 'Claude', gemini: 'Gemini' }
const MODELS_ENDPOINT: Record<Platform, string> = { claude: '/v1/models', gemini: '/v1beta/models' }

export function ModelsPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const tab = modelTabFromParam(searchParams.get('platform'))
  return <ModelsCatalogPage key={tab} tab={tab} onTabChange={(value) => {
    const next = new URLSearchParams(searchParams)
    if (value === 'all') next.delete('platform')
    else next.set('platform', value)
    setSearchParams(next, { replace: true })
  }} />
}

/** 平台相关的操作按钮：页签是某个平台时直接执行；在“全部”页签里先选平台。 */
function PlatformActionButton({
  tab,
  onRun,
  children,
  ...button
}: {
  tab: ModelTab
  onRun: (platform: Platform) => void
  children: ReactNode
} & Pick<ComponentProps<typeof Button>, 'variant' | 'size' | 'disabled'>) {
  if (tab !== 'all') return <Button {...button} onClick={() => onRun(tab)}>{children}</Button>
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button {...button}>{children}<ChevronDown className="opacity-60" /></Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuLabel>选择平台</DropdownMenuLabel>
        {MODEL_PLATFORMS.map((platform) => (
          <DropdownMenuItem key={platform} onSelect={() => onRun(platform)}>
            <PlatformMark platform={platform} />
            {PLATFORM_NAME[platform]}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/**
 * 目录状态的一行：状态徽标、数量；“全部”页签里每个平台一行，前面带平台标识，来源和同步时间跟在后面。
 * `badge` 不传时显示“可用 / 不可用”；`children` 是这一行下面的操作按钮。
 */
function CatalogStatusLine({
  platform,
  showPlatform,
  status,
  summary,
  badge,
  children,
}: {
  platform: Platform
  showPlatform: boolean
  status?: { available: boolean; source: string; lastSyncedAt?: string; lastError?: string }
  summary: string
  badge?: ReactNode
  children?: ReactNode
}) {
  return (
    <div className="space-y-2">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        {showPlatform && <PlatformBadge platform={platform} />}
        {badge ?? <Badge tone={status?.available ? 'success' : 'error'}>{status?.available ? '可用' : '不可用'}</Badge>}
        <span className="text-sm text-muted-foreground">{summary}</span>
        {showPlatform && (
          <span className="text-xs text-muted-foreground/80">
            来源: {sourceLabel(status?.source)} · 最后同步: {status?.lastSyncedAt ? formatDate(status.lastSyncedAt) : '—'}
          </span>
        )}
      </div>
      {status?.lastError && (
        <div className="whitespace-pre-wrap break-words rounded-lg border border-destructive/30 bg-destructive/5 p-2 text-xs text-destructive">{status.lastError}</div>
      )}
      {children}
    </div>
  )
}

function ModelsCatalogPage({ tab, onTabChange }: { tab: ModelTab; onTabChange: (value: ModelTab) => void }) {
  const listedMutation = useSetModelListed()
  // 一次取全两个平台，页签只是换一个视图；页签上的数量也来自这里。
  const capabilities = useModelCapabilities('all')
  const pricing = useModelPricing(60000, 'all')
  const syncClaudePrice = useSyncModelPricing('claude')
  const syncGeminiPrice = useSyncModelPricing('gemini')
  const removeModels = useRemoveCatalogModels()
  const discover = useDiscoverModelCatalog()
  const confirm = useConfirm()

  const [editTarget, setEditTarget] = useState<ModelCapabilityItem | null>(null)
  const [addPlatform, setAddPlatform] = useState<Platform | null>(null)
  const [discovered, setDiscovered] = useState<ModelCatalogDiscoverResponse | null>(null)
  const [search, setSearch] = useState('')
  const [onlyListed, setOnlyListed] = useState(false)
  const [priceSearch, setPriceSearch] = useState('')

  const platforms = tabPlatforms(tab)
  const showPlatform = tab === 'all'
  const counts = modelTabCounts(capabilities.data)
  const models = tabModels(capabilities.data, tab)
  const prices = tabPrices(pricing.data, tab)
  const priceIndexes = useMemo<Record<Platform, Map<string, ModelPriceItem>>>(() => ({
    claude: pricingIndex(tabPrices(pricing.data, 'claude'), 'claude'),
    gemini: pricingIndex(tabPrices(pricing.data, 'gemini'), 'gemini'),
  }), [pricing.data])
  const priceOf = (item: ModelCapabilityItem) => findPricing(priceIndexes[item.platform], item.model, item.platform)?.pricing
  const keyword = search.trim().toLowerCase()
  const visible = models.filter((m) =>
    (!keyword || `${m.model} ${m.displayName}`.toLowerCase().includes(keyword)) && (!onlyListed || m.listed),
  )
  const priceKeyword = priceSearch.trim().toLowerCase()
  const visiblePrices = prices.filter((item) => !priceKeyword || item.model.toLowerCase().includes(priceKeyword))
  // 缓存写入价只有 Claude 有；“全部”页签里保留这两列，Gemini 的行显示为空。
  const showCacheWrite = platforms.includes('claude')
  const syncingPrice = syncClaudePrice.isPending || syncGeminiPrice.isPending

  const handleDelete = async (item: ModelCapabilityItem) => {
    const platformName = PLATFORM_NAME[item.platform]
    const remaining = tabModels(capabilities.data, item.platform).length - 1
    const ok = await confirm({
      title: '从清单里删除模型',
      message: remaining > 0
        ? `删除「${item.model}」后，${platformName} 不再放行这个名字，请求它会得到“模型不可用”。${isManual(item) ? '手动填的价格一并删除。' : '内置模型以后可以用“快捷添加”或“恢复内置”加回来。'}`
        : `「${item.model}」是 ${platformName} 清单里最后一个模型。删除后清单为空，${platformName} 不再限制模型。`,
      confirmText: '删除',
      tone: 'danger',
    })
    if (!ok) return
    removeModels.mutate({ models: [item.model], platform: item.platform }, {
      onSuccess: () => toast.success(`已从清单删除 ${item.model}`),
      onError: (e) => toast.error(`删除失败: ${extractErrorMessage(e)}`),
    })
  }

  const startDiscover = (platform: Platform) =>
    discover.mutate(platform, {
      onSuccess: (data) => {
        if (data.platform !== platform) return toast.error('来源返回的平台与所选平台不一致')
        setDiscovered(data)
      },
      onError: (e) => toast.error(`拉取模型来源失败: ${extractErrorMessage(e)}`),
    })

  const syncPrice = (platform: Platform) =>
    (platform === 'gemini' ? syncGeminiPrice : syncClaudePrice).mutate(undefined, {
      onSuccess: (status) => {
        const current = status.byPlatform?.[platform] ?? status
        if (current.lastError) toast.warning(`${PLATFORM_NAME[platform]} 价格同步失败，继续使用当前价格: ${current.lastError}`)
        else toast.success(`${PLATFORM_NAME[platform]} 价格目录已同步`)
      },
      onError: (e) => toast.error(`同步失败: ${extractErrorMessage(e)}`),
    })

  const singlePricing = showPlatform ? undefined : pricingStatusFor(pricing.data, tab)
  const sourceLine = (status?: { source: string; lastSyncedAt?: string }) =>
    `来源: ${sourceLabel(status?.source)} · 最后同步: ${status?.lastSyncedAt ? formatDate(status.lastSyncedAt) : '—'}`

  return (
    <PageContainer>
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-2">
        <Tabs value={tab} onValueChange={(value) => onTabChange(value as ModelTab)}>
          <TabsList className="h-10">
            <TabsTrigger value="all" className="h-8 gap-1.5 px-3.5">
              全部
              <span className="text-xs tabular-nums text-muted-foreground">{formatNumber(counts.all)}</span>
            </TabsTrigger>
            {MODEL_PLATFORMS.map((platform) => (
              <TabsTrigger key={platform} value={platform} className="h-8 gap-1.5 px-3.5">
                <PlatformMark platform={platform} className="size-3" />
                {PLATFORM_NAME[platform]}
                <span className="text-xs tabular-nums text-muted-foreground">{formatNumber(counts[platform])}</span>
              </TabsTrigger>
            ))}
          </TabsList>
        </Tabs>
        <div className="flex flex-wrap items-center gap-2">
          <PlatformActionButton tab={tab} variant="outline" disabled={syncingPrice} onRun={syncPrice}>
            {syncingPrice ? <Spinner size="sm" /> : <RefreshCw />}
            同步价格
          </PlatformActionButton>
          <PlatformActionButton tab={tab} variant="outline" disabled={discover.isPending} onRun={startDiscover}>
            {discover.isPending ? <Spinner size="sm" /> : <CloudDownload />}
            从来源同步模型
          </PlatformActionButton>
          <PlatformActionButton tab={tab} onRun={setAddPlatform}>
            <Plus />
            手动添加
          </PlatformActionButton>
        </div>
      </div>

      <div className="grid gap-3 sm:grid-cols-2">
        <SectionCard
          title="清单与放行"
          description={showPlatform
            ? '每个平台各有一份清单，互不影响。清单同时是放行名单：有内容时只放行清单里的名字，为空时不限制模型。'
            : '清单同时是放行名单：有内容时只放行清单里的名字（按请求里的原名精确比对），为空时不限制模型。'}
        >
          <div className="space-y-3">
            {platforms.map((platform) => {
              const items = tabModels(capabilities.data, platform)
              return (
                <CatalogStatusLine
                  key={platform}
                  platform={platform}
                  showPlatform={showPlatform}
                  status={capabilityStatusFor(capabilities.data, platform)}
                  badge={<AdmissionBadge models={items} />}
                  summary={items.length === 0
                    ? '清单为空'
                    : `共 ${formatNumber(items.length)} 个模型，对外列出 ${formatNumber(items.filter((m) => m.listed).length)} 个`}
                >
                  <CatalogMaintenance platform={platform} models={items} />
                </CatalogStatusLine>
              )
            })}
          </div>
        </SectionCard>
        <SectionCard title="价格目录" description={showPlatform ? '价格只在各自平台内匹配。' : sourceLine(singlePricing)}>
          <div className="space-y-2.5">
            {platforms.map((platform) => (
              <CatalogStatusLine
                key={platform}
                platform={platform}
                showPlatform={showPlatform}
                status={pricingStatusFor(pricing.data, platform)}
                summary={`共 ${formatNumber(tabPrices(pricing.data, platform).length)} 个模型有价格`}
              />
            ))}
          </div>
        </SectionCard>
      </div>

      <SectionCard
        title="模型清单"
        description={showPlatform
          ? '两个平台的模型合在一起看。对外的模型列表按路由所在的平台分别返回：“列出”打开、并且有账号能接的模型。任何条目都可以删除，手动添加的还可以编辑。'
          : `对外 ${MODELS_ENDPOINT[tab]} 返回“列出”打开、并且有账号能接的模型；关掉“列出”的模型仍然放行。任何条目都可以删除，手动添加的还可以编辑；价格只在当前平台内匹配。`}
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
          <EmptyState
            title="清单为空：不限制模型"
            description="任何模型名都会放行，由账号自己的名单和映射决定能不能接。要限制放行范围，用上面的“恢复内置”“快捷添加”“同步号池上游”，或从来源同步、手动添加。"
            action={<PlatformActionButton tab={tab} size="sm" onRun={startDiscover}><CloudDownload />从来源同步模型</PlatformActionButton>}
          />
        ) : visible.length === 0 ? (
          <EmptyState title="没有匹配的模型" description="换个关键字或取消筛选。" />
        ) : (
          <div className="scrollbar-thin overflow-x-auto">
            <Table className={showPlatform ? 'min-w-[1060px]' : 'min-w-[960px]'}>
              <TableHeader>
                <TableRow>
                  <TableHead className="w-10 text-right">#</TableHead>
                  {showPlatform && <TableHead>平台</TableHead>}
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
                  const price = priceOf(item)
                  const manual = isManual(item)
                  return (
                    <TableRow key={`${item.platform}:${item.model}`} className={item.listed ? undefined : 'opacity-60'}>
                      <TableCell className="text-right font-mono text-xs tabular-nums text-muted-foreground">{index + 1}</TableCell>
                      {showPlatform && <TableCell><PlatformBadge size="xs" platform={item.platform} /></TableCell>}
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
                        <div className="flex items-center justify-end gap-1">
                          {manual && (
                            <Button variant="ghost" size="icon-xs" title="编辑" aria-label={`编辑 ${item.model}`} onClick={() => setEditTarget(item)}><Pencil /></Button>
                          )}
                          <Button variant="ghost" size="icon-xs" className="text-destructive hover:text-destructive" title="从清单删除" aria-label={`删除 ${item.model}`} disabled={removeModels.isPending} onClick={() => void handleDelete(item)}><Trash2 /></Button>
                        </div>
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
        description={singlePricing?.sourceUrl || '同步后展示用于计费和成本估算的模型价格'}
        noPadding
      >
        {pricing.isLoading ? (
          <LoadingState text="加载价格目录..." className="py-8" />
        ) : pricing.error ? (
          <ErrorState message={extractErrorMessage(pricing.error)} />
        ) : prices.length === 0 ? (
          <EmptyState title="暂无价格数据" description="点击「同步价格」获取模型价格目录" />
        ) : (
          <>
          <div className="px-5 pt-4">
            <Toolbar>
              <ToolbarSearch value={priceSearch} onChange={setPriceSearch} placeholder="搜索价格目录里的模型 ID" />
              <ToolbarActions>
                <span className="text-xs text-muted-foreground">{visiblePrices.length} / {prices.length}</span>
              </ToolbarActions>
            </Toolbar>
          </div>
          {visiblePrices.length === 0 ? (
            <EmptyState title="没有匹配的模型" description="换个关键字。" />
          ) : (
          <div className="scrollbar-thin overflow-x-auto">
            <Table className={showPlatform ? 'min-w-[960px]' : 'min-w-[860px]'}>
              <TableHeader>
                <TableRow>
                  <TableHead className="w-10 text-right">#</TableHead>
                  {showPlatform && <TableHead>平台</TableHead>}
                  <TableHead>模型 ID</TableHead>
                  <TableHead>来源</TableHead>
                  <TableHead className="text-right">输入 $/M</TableHead>
                  <TableHead className="text-right">输出 $/M</TableHead>
                  {showCacheWrite && <TableHead className="text-right">缓存写 5 分钟 $/M</TableHead>}
                  {showCacheWrite && <TableHead className="text-right">缓存写 1 小时 $/M</TableHead>}
                  <TableHead className="text-right">缓存读 $/M</TableHead>
                  <TableHead className="text-right">分档阈值 / 高档输入·输出·读 $/M</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {visiblePrices.map((item, index) => (
                  <TableRow key={`${item.platform}:${item.model}`}>
                    <TableCell className="text-right font-mono text-xs tabular-nums text-muted-foreground">{index + 1}</TableCell>
                    {showPlatform && <TableCell><PlatformBadge size="xs" platform={item.platform} /></TableCell>}
                    <TableCell className="font-mono text-xs max-w-[260px]"><div className="truncate" title={item.model}>{item.model}</div></TableCell>
                    <TableCell><Badge size="xs" tone={sourceTone(item.source)}>{sourceLabel(item.source)}</Badge></TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing.inputCostPerToken)}</TableCell>
                    <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.pricing.outputCostPerToken)}</TableCell>
                    {showCacheWrite && <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.platform === 'claude' ? item.pricing.cacheCreationInputTokenCost : undefined)}</TableCell>}
                    {showCacheWrite && <TableCell className="text-right font-mono text-xs tabular-nums">{formatUsdPerM(item.platform === 'claude' ? item.pricing.cacheCreation1hInputTokenCost : undefined)}</TableCell>}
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

      {addPlatform && <EditModelDialog platform={addPlatform} open onClose={() => setAddPlatform(null)} />}
      {editTarget && (
        <EditModelDialog platform={editTarget.platform} open initial={editTarget} initialPricing={priceOf(editTarget)} onClose={() => setEditTarget(null)} />
      )}
      {discovered && <DiscoverDialog platform={discovered.platform} data={discovered} onClose={() => setDiscovered(null)} />}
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
