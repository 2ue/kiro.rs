import { useMemo, useRef, useState } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { ArrowDown, ArrowUp, LayoutGrid, List, Plus, Power, RefreshCw, RotateCcw, Search, Settings2, Trash2, X } from 'lucide-react'
import { toast } from 'sonner'
import {
  clearExternalPoolAutoDisabled, clearExternalPoolCooldown, copyExternalPool, createExternalPool,
  deleteExternalPool, discoverExternalPoolSupportedModels, discoverStoredExternalPoolSupportedModels,
  getExternalPools, getExternalPoolsStatus, setExternalPoolEnabled, updateExternalPool,
} from '@/api/credentials'
import { defaultExternalPoolsConfig } from '@/lib/runtime-config-defaults'
import { useRuntimeConfig } from '@/hooks/use-credentials'
import { extractErrorMessage, cn } from '@/lib/utils'
import type { ExternalPool, UpdateExternalPoolRequest } from '@/types/api'
import { pageMeta } from '@/types/ui'
import { EmptyState, ErrorState, LoadingState, PAGE_SIZE_OPTIONS, PageContainer, PageHeader, Pagination, SectionCard, StatCard, StatGrid, useConfirm } from '@/components/patterns'
import { Badge, Button, Checkbox, Input, Progress } from '@/components/ui'
import { type ExternalPoolFormDraft, defaultPoolForm, parseHeaderOverridesText, parseModelMappingRules, parseSupportedModelsText, poolFormFromPool, whole } from './external-pool-utils'
import { ExternalPoolModelBatchModal } from './external-pool-model-batch-modal'
import { ExternalPoolFormModal } from './external-pool-form-modal'
import { ExternalPoolTestModal } from './external-pool-test-modal'
import { ExternalPoolAccountCard } from './external-pool-account-card'
import { DEFAULT_FILTERS, RUNTIME_OPTIONS, SORT_OPTIONS, filterPools, poolState, runPoolBatch, sortPools, toggleSelection, type BatchResult, type PoolFilters, type PoolSort, type SortOrder } from './external-pool-list'

function FilterSelect({ label, value, onChange, children }: { label: string; value: string; onChange: (value: string) => void; children: React.ReactNode }) {
  return <label className="flex min-w-0 flex-col gap-1 text-xs text-muted-foreground"><span>{label}</span><select aria-label={label} value={value} onChange={event => onChange(event.target.value)} className="h-9 min-w-0 rounded-md border border-input bg-background px-2 text-sm text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">{children}</select></label>
}

export function ExternalPoolsPage() {
  const queryClient = useQueryClient()
  const confirmDialog = useConfirm()
  const runtimeConfig = useRuntimeConfig()
  const [searchParams] = useSearchParams()
  const pools = useQuery({ queryKey: ['external-pools'], queryFn: getExternalPools })
  const status = useQuery({ queryKey: ['external-pools-status'], queryFn: getExternalPoolsStatus, refetchInterval: 5000 })
  const configDraft = { ...defaultExternalPoolsConfig(), ...runtimeConfig.data?.externalPools }
  const [createOpen, setCreateOpen] = useState(false)
  const [editingPool, setEditingPool] = useState<ExternalPool | null>(null)
  const [copiedFrom, setCopiedFrom] = useState<{ id: number; name: string } | null>(null)
  const [copyingPoolId, setCopyingPoolId] = useState<number | null>(null)
  const [testingPool, setTestingPool] = useState<ExternalPool | null>(null)
  const [selectedPoolIds, setSelectedPoolIds] = useState<number[]>([])
  const [modelBatchOpen, setModelBatchOpen] = useState(false)
  const [savingPool, setSavingPool] = useState(false)
  const [createForm, setCreateForm] = useState<ExternalPoolFormDraft>(() => defaultPoolForm())
  const [editForm, setEditForm] = useState<ExternalPoolFormDraft>(() => defaultPoolForm())
  const [filters, setFilters] = useState<PoolFilters>({ ...DEFAULT_FILTERS, keyword: searchParams.get('q') ?? '' })
  const [sortBy, setSortBy] = useState<PoolSort>('createdAt')
  const [sortOrder, setSortOrder] = useState<SortOrder>('desc')
  const [view, setView] = useState<'cards' | 'list'>('cards')
  const [page, setPage] = useState(1)
  const [pageSize, setPageSize] = useState(20)
  const [batchProgress, setBatchProgress] = useState<{ label: string; total: number; completed: number } | null>(null)
  const [batchResult, setBatchResult] = useState<BatchResult | null>(null)
  const batchLock = useRef(false)
  const [pendingPoolIds, setPendingPoolIds] = useState<ReadonlySet<number>>(new Set())
  const poolLocks = useRef(new Set<number>())
  const accounts = useMemo(() => pools.data?.pools ?? [], [pools.data])
  const statusMap = useMemo(() => new Map(status.data?.pools.map(item => [item.pool.id, item])), [status.data])
  const accountIds = useMemo(() => new Set(accounts.map(pool => pool.id)), [accounts])
  const selectedIds = selectedPoolIds.filter(id => accountIds.has(id))
  const visible = useMemo(() => sortPools(filterPools(accounts, statusMap, filters), statusMap, sortBy, sortOrder), [accounts, statusMap, filters, sortBy, sortOrder])
  const pageCount = Math.max(1, Math.ceil(visible.length / pageSize))
  const currentPage = Math.min(page, pageCount)
  const paged = visible.slice((currentPage - 1) * pageSize, currentPage * pageSize)
  const pageIds = paged.map(pool => pool.id)
  const selectedSet = new Set(selectedIds)
  const pageSelected = pageIds.filter(id => selectedSet.has(id)).length
  const visibleIds = useMemo(() => new Set(visible.map(pool => pool.id)), [visible])
  const hiddenSelected = selectedIds.filter(id => !visibleIds.has(id)).length
  const modelOptions = useMemo(() => [...new Set(accounts.flatMap(pool => pool.supportedModels ?? []))].sort(), [accounts])
  const counts = accounts.reduce((result, pool) => {
    const state = poolState(pool, statusMap.get(pool.id))
    result.enabled += Number(pool.enabled)
    result.ready += Number(state === 'ready')
    result.unknown += Number(state === 'unknown')
    result.inFlight += statusMap.get(pool.id)?.inFlight ?? 0
    return result
  }, { enabled: 0, ready: 0, unknown: 0, inFlight: 0 })
  const filter = <K extends keyof PoolFilters>(key: K, value: PoolFilters[K]) => { setFilters(current => ({ ...current, [key]: value })); setPage(1) }
  const invalidate = () => {
    for (const key of ['external-pools', 'external-pools-status', 'runtime-config', 'usage-records']) void queryClient.invalidateQueries({ queryKey: [key] })
  }
  const submitPool = async () => {
    if (savingPool) return
    if (!createForm.name?.trim() || !createForm.baseUrl?.trim() || !createForm.apiKey?.trim()) return toast.error('名称、Base URL 和 Key 必填')
    setSavingPool(true)
    try {
      const { modelMappingRulesText, supportedModelsText, headerOverridesText, ...form } = createForm
      await createExternalPool({
        ...form,
        name: createForm.name.trim(),
        baseUrl: createForm.baseUrl.trim(),
        apiKey: createForm.apiKey.trim(),
        headerOverrides: parseHeaderOverridesText(headerOverridesText),
        rawUsageSource: createForm.rawUsageSource,
        streamResponseMode: createForm.streamResponseMode === 'inherit' ? null : createForm.streamResponseMode,
        priority: whole(createForm.priority ?? 100),
        maxConcurrentRequests: whole(createForm.maxConcurrentRequests ?? 10, 1),
        routeRules: form.routeMode === 'allow_all' ? [] : form.routeRules,
        modelMappingRules: parseModelMappingRules(modelMappingRulesText),
        supportedModels: parseSupportedModelsText(supportedModelsText),
      })
      toast.success('外部账号已添加')
      setCreateOpen(false)
      setCreateForm(defaultPoolForm())
      invalidate()
    } catch (error) {
      toast.error(extractErrorMessage(error))
    } finally {
      setSavingPool(false)
    }
  }

  const startEdit = (pool: ExternalPool) => {
    setCopiedFrom(null)
    setEditingPool(pool)
    setEditForm(poolFormFromPool(pool))
  }

  // 复制：后端先建一个停用的副本（带原 Key 和全部配置），再打开它的编辑弹窗。
  const copyPool = async (pool: ExternalPool) => {
    if (copyingPoolId !== null) return
    setCopyingPoolId(pool.id)
    try {
      const copy = await copyExternalPool(pool.id)
      toast.success(`已复制为 #${copy.id}「${copy.name}」（已停用）`)
      invalidate()
      setCopiedFrom({ id: pool.id, name: pool.name })
      setEditingPool(copy)
      setEditForm(poolFormFromPool(copy))
    } catch (error) {
      toast.error(`复制失败：${extractErrorMessage(error)}`)
    } finally {
      setCopyingPoolId(null)
    }
  }

  const closeEdit = () => {
    if (savingPool) return
    setEditingPool(null)
    setEditForm(defaultPoolForm())
    setCopiedFrom(null)
  }

  const deleteCopy = async () => {
    if (!editingPool) return
    const confirmed = await confirmDialog({ title: '删除副本', message: `删除刚复制的「${editingPool.name}」？原账号不受影响。`, confirmText: '删除', tone: 'danger' })
    if (!confirmed) return
    try {
      await deleteExternalPool(editingPool.id)
      toast.success('副本已删除')
      setEditingPool(null)
      setEditForm(defaultPoolForm())
      setCopiedFrom(null)
      invalidate()
    } catch (error) {
      toast.error(extractErrorMessage(error))
    }
  }

  const savePoolEdit = async () => {
    if (!editingPool || savingPool) return
    if (!editForm.name?.trim() || !editForm.baseUrl?.trim()) return toast.error('名称和 Base URL 必填')
    setSavingPool(true)
    try {
      const { modelMappingRulesText, supportedModelsText, headerOverridesText, ...form } = editForm
      const payload: UpdateExternalPoolRequest = {
        ...form,
        name: editForm.name.trim(),
        baseUrl: editForm.baseUrl.trim(),
        apiKey: editForm.apiKey?.trim() ? editForm.apiKey.trim() : undefined,
        headerOverrides: parseHeaderOverridesText(headerOverridesText),
        rawUsageSource: editForm.rawUsageSource,
        streamResponseMode: editForm.streamResponseMode === 'inherit' ? null : editForm.streamResponseMode,
        priority: whole(editForm.priority ?? 100),
        maxConcurrentRequests: whole(editForm.maxConcurrentRequests ?? 10, 1),
        routeRules: form.routeMode === 'allow_all' ? [] : form.routeRules,
        modelMappingRules: parseModelMappingRules(modelMappingRulesText),
        supportedModels: parseSupportedModelsText(supportedModelsText),
      }
      await updateExternalPool(editingPool.id, payload)
      toast.success('外部账号已更新')
      setEditingPool(null)
      setEditForm(defaultPoolForm())
      setCopiedFrom(null)
      invalidate()
    } catch (error) {
      toast.error(extractErrorMessage(error))
    } finally {
      setSavingPool(false)
    }
  }

  const mutatePool = async (id: number, action: () => Promise<unknown>, success: string) => {
    if (poolLocks.current.has(id) || batchLock.current) return
    poolLocks.current.add(id)
    setPendingPoolIds(new Set(poolLocks.current))
    try { await action(); toast.success(success); invalidate() }
    catch (error) { toast.error(extractErrorMessage(error)) }
    finally { poolLocks.current.delete(id); setPendingPoolIds(new Set(poolLocks.current)) }
  }

  const batchAction = async (label: string, action: (id: number) => Promise<unknown>, destructive = false) => {
    if (batchLock.current || poolLocks.current.size || copyingPoolId !== null || savingPool || !selectedIds.length) return
    batchLock.current = true
    try {
      const targets = [...selectedIds]
      const confirmed = await confirmDialog({
        title: `${label} ${targets.length} 个外部账号`,
        message: `将对已选的 ${targets.length} 个账号执行${label}。${hiddenSelected ? `其中 ${hiddenSelected} 个不在当前筛选结果中。` : ''}${destructive ? '删除后无法撤销。' : ''}`,
        confirmText: label, tone: destructive ? 'danger' : 'default',
      })
      if (!confirmed) return
      setBatchResult(null)
      setBatchProgress({ label, total: targets.length, completed: 0 })
      const result = await runPoolBatch(targets, async id => {
        try { return await action(id) } catch (error) { throw new Error(extractErrorMessage(error)) }
      }, completed => setBatchProgress({ label, total: targets.length, completed }))
      const succeeded = new Set(result.succeeded)
      setSelectedPoolIds(current => current.filter(id => !succeeded.has(id)))
      setBatchResult(result)
      invalidate()
      if (result.failed.length) toast.error(`${label}完成：成功 ${result.succeeded.length}，失败 ${result.failed.length}`)
      else toast.success(`已${label} ${result.succeeded.length} 个外部账号`)
    } finally { batchLock.current = false; setBatchProgress(null) }
  }

  return (
    <PageContainer>
      <PageHeader title={pageMeta.external.title} actions={<>
        <Button variant="outline" asChild><Link to="/external-pools-config"><Settings2 className="size-4" />外部池配置</Link></Button>
        <Button variant="outline" disabled={pools.isFetching || status.isFetching} onClick={() => { void pools.refetch(); void status.refetch() }}><RefreshCw className={cn('size-4', (pools.isFetching || status.isFetching) && 'animate-spin')} />刷新</Button>
        <Button disabled={Boolean(batchProgress)} onClick={() => { setCreateForm(defaultPoolForm()); setCreateOpen(true) }}><Plus className="size-4" />添加外部账号</Button>
      </>} />
      <StatGrid min="8rem">
        <StatCard title="外部账号" value={accounts.length} desc={`已启用 ${counts.enabled} · 已停用 ${accounts.length - counts.enabled}`} tone="info" />
        <StatCard title="可调度" value={counts.ready} desc={counts.unknown ? `${counts.unknown} 个账号等待状态` : '按当前运行状态统计'} tone="success" />
        <StatCard title="需关注" value={accounts.length - counts.ready - (accounts.length - counts.enabled) - counts.unknown} desc="自动禁用、冷却、满载或不可调度" tone="warning" />
        <StatCard title="在飞请求" value={counts.inFlight} desc={`总并发上限 ${accounts.reduce((sum, pool) => sum + pool.maxConcurrentRequests, 0)}`} />
      </StatGrid>
      {runtimeConfig.data && !configDraft.externalPoolsEnabled && <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-warning/20 bg-warning/10 px-4 py-3 text-sm"><span>外部池总开关已关闭，账号当前不会接收请求。</span><Link className="font-medium text-primary hover:underline" to="/external-pools-config">前往配置</Link></div>}
      {status.isError && <div role="status" className="rounded-lg bg-warning/10 px-4 py-3 text-sm">运行状态刷新失败，{status.data ? '正在显示上次成功获取的数据。' : '暂时无法确认账号调度状态。'}<Button size="xs" variant="ghost" onClick={() => void status.refetch()}>重试</Button></div>}
      <SectionCard title="筛选外部账号" actions={<Button variant="ghost" size="xs" onClick={() => { setFilters({ ...DEFAULT_FILTERS }); setPage(1) }}><X className="size-3.5" />重置筛选</Button>}>
        <div className="space-y-3">
          <div className="grid gap-3 sm:grid-cols-2 xl:grid-cols-[minmax(16rem,2fr)_repeat(4,minmax(8rem,1fr))]">
            <label className="min-w-0 text-xs text-muted-foreground"><span>搜索</span><div className="relative mt-1"><Search className="absolute left-3 top-2.5 size-4" /><Input aria-label="搜索外部账号" placeholder="名称、#ID、地址、备注、模型；空格组合搜索" value={filters.keyword} onChange={event => filter('keyword', event.target.value)} className="h-9 pl-9" /></div></label>
            <FilterSelect label="启用状态" value={filters.enabled} onChange={value => filter('enabled', value as PoolFilters['enabled'])}><option value="all">全部账号</option><option value="enabled">已启用</option><option value="disabled">已停用</option></FilterSelect>
            <FilterSelect label="调度状态" value={filters.dispatch} onChange={value => filter('dispatch', value as PoolFilters['dispatch'])}><option value="all">全部状态</option><option value="ready">可调度</option><option value="blocked">不可调度</option><option value="unknown">状态未知</option></FilterSelect>
            <FilterSelect label="支持模型" value={filters.model} onChange={value => filter('model', value)}><option value="">全部模型</option><option value="__unrestricted__">不限模型</option>{modelOptions.map(model => <option key={model} value={model}>{model}</option>)}</FilterSelect>
            <FilterSelect label="认证方式" value={filters.auth} onChange={value => filter('auth', value as PoolFilters['auth'])}><option value="all">全部认证</option><option value="bearer">Bearer</option><option value="x_api_key">X-API-Key</option></FilterSelect>
          </div>
          <div className="flex flex-wrap items-center gap-2"><span className="mr-1 text-xs text-muted-foreground">运行状态</span>{RUNTIME_OPTIONS.map(item => <Button key={item.value} size="xs" variant={filters.runtime.includes(item.value) ? 'default' : 'outline'} aria-pressed={filters.runtime.includes(item.value)} onClick={() => filter('runtime', filters.runtime.includes(item.value) ? filters.runtime.filter(value => value !== item.value) : [...filters.runtime, item.value])}>{item.label}</Button>)}<span className="text-xs text-muted-foreground">多选同时满足</span></div>
        </div>
      </SectionCard>
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div className="flex items-center gap-2 text-sm"><span className="font-medium">外部账号</span><Badge tone="neutral">{visible.length} / {accounts.length}</Badge><span className="text-xs text-muted-foreground">{selectedIds.length ? `已选 ${selectedIds.length} 个` : '选择账号后可批量操作'}</span></div>
        <div className="flex flex-wrap items-end gap-2">
          <FilterSelect label="排序方式" value={sortBy} onChange={value => { setSortBy(value as PoolSort); setPage(1) }}>{SORT_OPTIONS.map(item => <option key={item.value} value={item.value}>{item.label}</option>)}</FilterSelect>
          <Button variant="outline" size="sm" aria-label={sortOrder === 'desc' ? '降序，点击切换升序' : '升序，点击切换降序'} onClick={() => { setSortOrder(sortOrder === 'asc' ? 'desc' : 'asc'); setPage(1) }}>{sortOrder === 'desc' ? <ArrowDown className="size-4" /> : <ArrowUp className="size-4" />}{sortOrder === 'desc' ? '降序' : '升序'}</Button>
          <div className="flex rounded-lg border border-border p-0.5" role="group" aria-label="展示方式"><Button size="sm" variant={view === 'cards' ? 'secondary' : 'ghost'} aria-pressed={view === 'cards'} onClick={() => setView('cards')}><LayoutGrid className="size-4" />卡片</Button><Button size="sm" variant={view === 'list' ? 'secondary' : 'ghost'} aria-pressed={view === 'list'} onClick={() => setView('list')}><List className="size-4" />列表</Button></div>
        </div>
      </div>
      <div className="rounded-xl border border-border/70 bg-card px-4 py-3">
        <div className="flex flex-wrap items-center gap-2">
          <label className="mr-2 flex items-center gap-2 text-xs"><Checkbox aria-label="选择本页外部账号" checked={pageSelected === pageIds.length && pageIds.length > 0 ? true : pageSelected ? 'indeterminate' : false} disabled={!pageIds.length || Boolean(batchProgress)} onCheckedChange={() => setSelectedPoolIds(toggleSelection(selectedIds, pageIds))} />选择本页</label>
          <Button variant="ghost" size="xs" disabled={!visible.length || Boolean(batchProgress)} onClick={() => setSelectedPoolIds([...new Set([...selectedIds, ...visible.map(pool => pool.id)])])}>选择全部筛选结果（{visible.length}）</Button>
          {selectedIds.length > 0 && <Button size="xs" variant="ghost" disabled={Boolean(batchProgress)} onClick={() => setSelectedPoolIds([])}>清空选择</Button>}
          {hiddenSelected > 0 && <span className="text-xs text-warning">含 {hiddenSelected} 个筛选外账号</span>}
        </div>
        {selectedIds.length > 0 && <div className="mt-3 flex flex-wrap items-center gap-2 border-t border-border/60 pt-3">
          <span className="mr-1 text-xs font-medium">对已选 {selectedIds.length} 个账号：</span>
          <Button size="xs" variant="outline" disabled={Boolean(batchProgress) || pendingPoolIds.size > 0 || copyingPoolId !== null || savingPool} onClick={() => void batchAction('启用', id => setExternalPoolEnabled(id, true))}><Power className="size-3.5" />批量启用</Button>
          <Button size="xs" variant="outline" disabled={Boolean(batchProgress) || pendingPoolIds.size > 0 || copyingPoolId !== null || savingPool} onClick={() => void batchAction('停用', id => setExternalPoolEnabled(id, false))}><Power className="size-3.5" />批量停用</Button>
          <Button size="xs" variant="outline" disabled={Boolean(batchProgress) || pendingPoolIds.size > 0 || copyingPoolId !== null || savingPool} onClick={() => void batchAction('清除禁用', clearExternalPoolAutoDisabled)}><RotateCcw className="size-3.5" />清除禁用</Button>
          <Button size="xs" variant="outline" disabled={Boolean(batchProgress) || pendingPoolIds.size > 0 || copyingPoolId !== null || savingPool} onClick={() => void batchAction('清除冷却', clearExternalPoolCooldown)}><RotateCcw className="size-3.5" />清除冷却</Button>
          <Button size="xs" variant="outline" disabled={Boolean(batchProgress) || pendingPoolIds.size > 0 || copyingPoolId !== null || savingPool} onClick={() => setModelBatchOpen(true)}>批量模型筛选</Button>
          <Button size="xs" variant="outline" className="text-destructive hover:text-destructive" disabled={Boolean(batchProgress) || pendingPoolIds.size > 0 || copyingPoolId !== null || savingPool} onClick={() => void batchAction('删除', deleteExternalPool, true)}><Trash2 className="size-3.5" />批量删除</Button>
        </div>}
        {batchProgress && <div role="status" className="mt-3 space-y-2"><div className="text-xs">正在{batchProgress.label}：{batchProgress.completed} / {batchProgress.total}</div><Progress value={batchProgress.completed / batchProgress.total * 100} /></div>}
        {batchResult && <div role="status" className="mt-3 text-xs"><span>操作完成：成功 {batchResult.succeeded.length}，失败 {batchResult.failed.length}。{batchResult.failed.length ? '失败账号保留选中，可重试。' : ''}</span>{batchResult.failed.length > 0 && <details className="mt-2 text-destructive"><summary className="cursor-pointer">查看失败详情</summary><ul className="mt-2 space-y-1">{batchResult.failed.map(item => <li key={item.id} className="break-words">#{item.id}：{item.message}</li>)}</ul></details>}</div>}
      </div>
      {pools.isLoading ? <LoadingState /> : pools.isError ? <ErrorState title="外部账号加载失败" message={extractErrorMessage(pools.error)} action={<Button onClick={() => void pools.refetch()}>重试</Button>} /> : !accounts.length ? <EmptyState title="暂无外部账号" description="添加第一个外部账号，配置地址和 Key 后即可管理。" /> : !visible.length ? <EmptyState title="没有匹配的外部账号" description="调整搜索内容或重置筛选条件。" /> : <>
        <div className={cn('grid gap-3', view === 'cards' ? 'md:grid-cols-2 2xl:grid-cols-3' : 'grid-cols-1')}>
          {paged.map(pool => <ExternalPoolAccountCard key={pool.id} pool={pool} status={statusMap.get(pool.id)} config={configDraft} selected={selectedSet.has(pool.id)} compact={view === 'list'} busy={Boolean(batchProgress) || pendingPoolIds.has(pool.id) || copyingPoolId !== null} copying={copyingPoolId === pool.id}
            onSelect={() => setSelectedPoolIds(toggleSelection(selectedIds, [pool.id]))} onEdit={() => startEdit(pool)} onCopy={() => void copyPool(pool)} onTest={() => setTestingPool(pool)}
            onToggle={() => void mutatePool(pool.id, () => setExternalPoolEnabled(pool.id, !pool.enabled), pool.enabled ? '已停用' : '已启用')}
            onClearDisabled={() => void mutatePool(pool.id, () => clearExternalPoolAutoDisabled(pool.id), '自动禁用状态已清除')}
            onClearCooldown={() => void mutatePool(pool.id, () => clearExternalPoolCooldown(pool.id), '冷却状态已清除')}
            onDelete={() => void (async () => { const confirmed = await confirmDialog({ title: '删除外部账号', message: `删除外部账号「${pool.name}」？此操作无法撤销。`, confirmText: '删除', tone: 'danger' }); if (confirmed) await mutatePool(pool.id, () => deleteExternalPool(pool.id), '外部账号已删除') })()}
          />)}
        </div>
        <Pagination page={currentPage} pageCount={pageCount} total={visible.length} pageSize={pageSize} pageSizeOptions={PAGE_SIZE_OPTIONS} onPageChange={setPage} onPageSizeChange={size => { setPageSize(size); setPage(1) }} />
      </>}
      {modelBatchOpen && <ExternalPoolModelBatchModal ids={selectedIds} onClose={() => setModelBatchOpen(false)} onSaved={(succeeded) => { invalidate(); setSelectedPoolIds((current) => current.filter((id) => !succeeded.includes(id))); toast.success(`已更新 ${succeeded.length} 个账号`) }} />}
      <ExternalPoolFormModal
        mode="create"
        open={createOpen}
        draft={createForm}
        saving={savingPool}
        onDraftChange={setCreateForm}
        onDiscoverSupportedModels={async () => {
          if (!createForm.baseUrl.trim() || !createForm.apiKey.trim()) {
            throw new Error('请先填写外部账号 Base URL 和 Key')
          }
          const response = await discoverExternalPoolSupportedModels({
            baseUrl: createForm.baseUrl.trim(),
            apiKey: createForm.apiKey.trim(),
            authType: createForm.authType,
          })
          return response.supportedModels
        }}
        onClose={() => { if (savingPool) return; setCreateOpen(false); setCreateForm(defaultPoolForm()) }}
        onSubmit={submitPool}
      />
      <ExternalPoolFormModal
        mode="edit"
        pool={editingPool}
        open={Boolean(editingPool)}
        draft={editForm}
        saving={savingPool}
        onDraftChange={setEditForm}
        onDiscoverSupportedModels={async () => {
          if (!editingPool) return []
          const response = await discoverStoredExternalPoolSupportedModels(editingPool.id, {
            baseUrl: editForm.baseUrl.trim() || null,
            apiKey: editForm.apiKey.trim() || null,
            authType: editForm.authType,
          })
          return response.supportedModels
        }}
        onClose={closeEdit}
        copiedFrom={copiedFrom}
        onDeleteCopy={() => void deleteCopy()}
        onSubmit={savePoolEdit}
      />
      <ExternalPoolTestModal
        pool={testingPool}
        open={Boolean(testingPool)}
        onClose={() => setTestingPool(null)}
        onDone={invalidate}
      />
    </PageContainer>
  )
}
