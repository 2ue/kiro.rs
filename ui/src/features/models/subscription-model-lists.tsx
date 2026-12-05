import officialCatalog from '@/data/kiro-official-models.json'
import { officialCreditRateLabel } from '@/lib/official-model-rates'
import { parseSubscriptionModelImport } from '@/lib/subscription-model-import'
import { canonicalModelId } from '@/lib/model-identity'
import { useEffect, useMemo, useRef, useState } from 'react'
import { Pencil, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'
import { EmptyState, ErrorState, LoadingState, ModalShell, SectionCard } from '@/components/patterns'
import {
  Button,
  Checkbox,
  Label,
  Spinner,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  Textarea,
} from '@/components/ui'
import { extractErrorMessage } from '@/lib/utils'
import {
  useModelCapabilities,
  useSetSubscriptionModelList,
  useSubscriptionModelLists,
  useSyncSubscriptionModelList,
} from '@/hooks/use-usage'
import type { SubscriptionModelListItem } from '@/types/api'

function sourceText(item: SubscriptionModelListItem): string {
  if (item.models.length === 0) return '未设置'
  const via = item.sourceCredentialId ? `（账号 #${item.sourceCredentialId}）` : ''
  return item.source === 'auto' ? `自动获取${via}` : `手动${via}`
}

function formatTime(value?: string | null): string {
  if (!value) return '—'
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString('zh-CN')
}

/** 按订阅等级统一设置允许模型。账号自己设置了支持模型时以账号为准。 */
export function SubscriptionModelListsSection() {
  const lists = useSubscriptionModelLists()
  const sync = useSyncSubscriptionModelList()
  const [editing, setEditing] = useState<SubscriptionModelListItem | null>(null)
  const [selectedCredentials, setSelectedCredentials] = useState<Record<string, string>>({})
  const [syncingTier, setSyncingTier] = useState<string | null>(null)

  const handleSync = (item: SubscriptionModelListItem) => {
    setSyncingTier(item.tier)
    sync.mutate(
      { tier: item.tier, credentialId: selectedCredentials[item.tier] ? Number(selectedCredentials[item.tier]) : undefined },
      {
        onSuccess: (data) => {
          const updated = data.items.find((row) => row.tier === item.tier)
          toast.success(`已同步 ${item.label}：${updated?.models.length ?? 0} 个模型`)
        },
        onError: (e) => toast.error(`同步失败: ${extractErrorMessage(e)}`),
        onSettled: () => setSyncingTier(null),
      },
    )
  }

  return (
    <SectionCard
      title="订阅等级模型"
      description="按订阅等级统一限制可调度的模型。账号自己设置了支持模型时以账号为准；未设置列表的等级不限制。Free 在第一次调用到 Free 账号时自动获取一次。"
      noPadding
    >
      {lists.isLoading ? (
        <LoadingState text="加载订阅等级模型..." className="py-8" />
      ) : lists.error ? (
        <ErrorState message={extractErrorMessage(lists.error)} />
      ) : !lists.data?.items.length ? (
        <EmptyState title="暂无订阅等级" description="账号的订阅信息查询后会出现在这里" />
      ) : (
        <div className="scrollbar-thin overflow-x-auto">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>订阅等级</TableHead>
                <TableHead>允许模型</TableHead>
                <TableHead>来源</TableHead>
                <TableHead>更新时间</TableHead>
                <TableHead className="text-right">账号</TableHead>
                <TableHead className="text-right">操作</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {lists.data.items.map((item) => (
                <TableRow key={item.tier}>
                  <TableCell className="whitespace-nowrap font-medium">{item.label}</TableCell>
                  <TableCell className="max-w-[28rem]">
                    {item.models.length === 0 ? (
                      <span className="text-muted-foreground">不限制</span>
                    ) : (
                      <div className="space-y-1">
                        {item.models.map((model) => {
                          const id = canonicalModelId(model)
                          const metadata = item.metadata?.[id] || item.metadata?.[model]
                          const official = officialCatalog.models.find((entry) => entry.model === id)
                          const configuredRate = metadata?.rateMultiplier
                          const useOfficialRate = official && (configuredRate == null || Number(configuredRate) === Number.parseFloat(official.creditRate))
                          const rate = useOfficialRate
                            ? officialCreditRateLabel(official.creditRate, 'creditRateBands' in official ? official.creditRateBands : undefined)
                            : configuredRate != null ? `${configuredRate}x` : '—'
                          return <div key={id} className="grid grid-cols-[minmax(12rem,1fr)_minmax(5rem,12rem)_5rem] gap-3 font-mono text-[11px]">
                            <span>{id}</span>
                            <span className="text-right tabular-nums" title="官方积分消耗倍率">{rate}</span>
                            <span className="text-right tabular-nums" title="上下文窗口">{metadata?.maxInputTokens ? `${Math.round(metadata.maxInputTokens / 1000)}K` : '—'}</span>
                          </div>
                        })}
                      </div>
                    )}
                  </TableCell>
                  <TableCell className="whitespace-nowrap text-xs text-muted-foreground">{sourceText(item)}</TableCell>
                  <TableCell className="whitespace-nowrap text-xs text-muted-foreground">{formatTime(item.updatedAt)}</TableCell>
                  <TableCell
                    className="whitespace-nowrap text-right text-xs tabular-nums"
                    title="按等级列表限制的账号 / 该等级账号总数（设置了自身支持模型的账号不受等级列表限制）"
                  >
                    {item.tierLimitedCount} / {item.credentialCount}
                  </TableCell>
                  <TableCell className="whitespace-nowrap text-right">
                    <div className="flex items-center justify-end gap-1">
                      <select aria-label={`查询 ${item.label} 使用的账号`} value={selectedCredentials[item.tier] || ''} onChange={(event) => setSelectedCredentials((current) => ({ ...current, [item.tier]: event.target.value }))} disabled={syncingTier !== null} className="h-7 max-w-36 rounded border bg-background text-xs">
                        <option value="">自动选择账号</option>
                        {(item.credentials || []).map((credential) => <option key={credential.id} value={credential.id}>账号 #{credential.id}{credential.disabled ? '（已禁用）' : ''}</option>)}
                      </select>
                      <Button
                        variant="ghost"
                        size="icon-xs"
                        title="从该等级的一个账号重新获取"
                        aria-label={`同步 ${item.label} 的模型列表`}
                        disabled={item.credentialCount === 0 || syncingTier !== null}
                        onClick={() => handleSync(item)}
                      >
                        {syncingTier === item.tier ? <Spinner size="sm" /> : <RefreshCw />}
                      </Button>
                      <Button
                        variant="ghost"
                        size="icon-xs"
                        title="编辑"
                        aria-label={`编辑 ${item.label} 的模型列表`}
                        onClick={() => setEditing(item)}
                      >
                        <Pencil />
                      </Button>
                    </div>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        </div>
      )}
      <EditSubscriptionModelListDialog item={editing} onClose={() => setEditing(null)} />
    </SectionCard>
  )
}

function EditSubscriptionModelListDialog({ item, onClose }: { item: SubscriptionModelListItem | null; onClose: () => void }) {
  const capabilities = useModelCapabilities()
  const save = useSetSubscriptionModelList()
  const [selected, setSelected] = useState<Set<string>>(new Set())
  const [extra, setExtra] = useState('')
  const editingId = useRef<string | null>(null)
  const [cleared, setCleared] = useState<{ selected: string[]; extra: string } | null>(null)

  const catalog = useMemo(
    () => (capabilities.data?.models ?? []).map((model) => model.model).sort((a, b) => a.localeCompare(b)),
    [capabilities.data?.models],
  )

  useEffect(() => {
    if (!item) { editingId.current = null; return }
    if (editingId.current === item.tier) return
    editingId.current = item.tier
    setCleared(null)
    const known = new Set(catalog)
    setSelected(new Set(item.models.filter((model) => known.has(model))))
    setExtra(item.models.filter((model) => !known.has(model)).join('\n'))
  }, [item, catalog])

  if (!item) return null

  const toggle = (model: string, checked: boolean) => {
    setCleared(null)
    setSelected((current) => {
      const next = new Set(current)
      if (checked) next.add(model)
      else next.delete(model)
      return next
    })
  }

  const imported = parseSubscriptionModelImport(extra)
  const models = [...new Set([...selected, ...imported.models].map(canonicalModelId))]

  const handleSave = () => {
    save.mutate(
      { tier: item.tier, models, metadata: imported.metadata },
      {
        onSuccess: () => {
          toast.success(models.length === 0 ? `已清除 ${item.label} 的列表（不限制）` : `已保存 ${item.label}：${new Set(models).size} 个模型`)
          onClose()
        },
        onError: (e) => toast.error(`保存失败: ${extractErrorMessage(e)}`),
      },
    )
  }

  return (
    <ModalShell open title={`编辑 ${item.label} 允许模型`} width="max-w-lg" onClose={() => { if (!save.isPending) onClose() }}>
      <div className="space-y-4">
        <p className="text-xs text-muted-foreground">
          只影响没有设置自身支持模型的 {item.label} 账号。全部不选并清空下方输入即为不限制。
        </p>
        <div className="space-y-2">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <Label>模型目录</Label>
            <div className="flex items-center gap-1">
              {cleared && models.length === 0 && <Button type="button" variant="ghost" size="xs" disabled={save.isPending} onClick={() => {
                setSelected(new Set(cleared.selected)); setExtra(cleared.extra); setCleared(null)
              }}>撤销清空</Button>}
              <Button type="button" variant="ghost" size="xs" disabled={save.isPending || models.length === 0} onClick={() => {
                setCleared({ selected: [...selected], extra }); setSelected(new Set()); setExtra('')
              }}>清空列表</Button>
            </div>
          </div>
          {catalog.length === 0 ? (
            <p className="text-xs text-muted-foreground">模型目录为空，可在下方直接填写模型 ID。</p>
          ) : (
            <div className="scrollbar-thin grid max-h-64 grid-cols-1 gap-1.5 overflow-y-auto rounded-md border p-2 sm:grid-cols-2">
              {catalog.map((model) => {
                const id = `tier-model-${item.tier}-${model}`
                return (
                  <div key={model} className="flex items-center gap-2">
                    <Checkbox id={id} checked={selected.has(model)} disabled={save.isPending} onCheckedChange={(checked) => toggle(model, checked === true)} />
                    <Label htmlFor={id} className="cursor-pointer font-mono text-xs font-normal">{model}</Label>
                  </div>
                )
              })}
            </div>
          )}
        </div>
        <div className="space-y-2">
          <Label htmlFor={`tier-extra-${item.tier}`}>其他模型 ID</Label>
          <Textarea
            id={`tier-extra-${item.tier}`}
            value={extra}
            disabled={save.isPending}
            onChange={(e) => { setCleared(null); setExtra(e.target.value) }}
            placeholder="逐行/逗号型号，或 TSV：型号\t倍率\t窗口（如 200K），也支持 JSON 数组"
            rows={3}
            className="font-mono text-xs"
          />
        </div>
        {imported.errors.length > 0 && <p className="text-xs text-destructive">{imported.errors.join('；')}</p>}
        {extra.trim() && <div className="rounded border bg-muted/30 p-2 text-xs"><p className="mb-1 text-muted-foreground">保存预览：{models.length} 个模型，自动去重</p><pre className="max-h-32 overflow-auto whitespace-pre-wrap">{models.join('\n')}</pre></div>}
        <div className="flex justify-end gap-2">
          <Button variant="ghost" size="sm" onClick={onClose} disabled={save.isPending}>取消</Button>
          <Button size="sm" onClick={handleSave} disabled={save.isPending || imported.errors.length > 0}>
            {save.isPending && <Spinner size="sm" />}保存
          </Button>
        </div>
      </div>
    </ModalShell>
  )
}
