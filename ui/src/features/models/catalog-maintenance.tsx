import { EmptyState, ModalShell, useConfirm } from '@/components/patterns'
import { Badge, Button, Spinner, Switch, Textarea } from '@/components/ui'
import {
  useAddCatalogModels,
  useBuiltinModels,
  useClearModelCatalog,
  useRestoreBuiltinModels,
  useSyncCatalogWithAccounts,
} from '@/hooks/use-models'
import { cn, extractErrorMessage } from '@/lib/utils'
import type { ModelCapabilityItem, ModelCatalogAccountSyncResponse } from '@/types/api'
import type { Platform } from '@/types/routes'
import { Eraser, ListPlus, RefreshCcw, RotateCcw } from 'lucide-react'
import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { toast } from 'sonner'
import {
  admitsAnyModel,
  customModels,
  isValidModelName,
  normalizeModelId,
  parseModelNames,
  quickAddGroups,
  type QuickAddItem,
} from './model-catalog.ts'

const PLATFORM_NAME: Record<Platform, string> = { claude: 'Claude', gemini: 'Gemini' }
const NAME_PLACEHOLDER: Record<Platform, string> = {
  claude: 'claude-opus-5-thinking provider/custom-model',
  gemini: 'gemini-4-carbon-custom provider/custom-model',
}

/** 列举模型名时最多写出几个，其余用“等 N 个”带过。 */
function previewNames(names: string[], limit = 8): string {
  if (names.length <= limit) return names.join('、')
  return `${names.slice(0, limit).join('、')} 等 ${names.length} 个`
}

/** 清单当前的放行状态：有内容时只放行清单内的模型，空的时候不限制。 */
export function AdmissionBadge({ models }: { models: ReadonlyArray<unknown> }) {
  return admitsAnyModel(models)
    ? <Badge tone="warning" title="清单为空：任何模型名都放行，由账号自己的名单和映射决定能不能接">不限制模型</Badge>
    : <Badge tone="info" title="只放行清单里的名字，按请求里的原名精确比对">只放行清单内的模型</Badge>
}

/**
 * 某个平台清单的维护按钮：快捷添加、同步号池上游、恢复内置、清空，每个操作确认后直接保存。
 * `extra` 是页面自己的清单操作（手动添加、从来源同步），排在“快捷添加”后面。
 */
export function CatalogMaintenance({ platform, models, extra }: { platform: Platform; models: ModelCapabilityItem[]; extra?: ReactNode }) {
  const builtin = useBuiltinModels()
  const restore = useRestoreBuiltinModels()
  const clear = useClearModelCatalog()
  const confirm = useConfirm()
  const [quickAdd, setQuickAdd] = useState(false)
  const [syncing, setSyncing] = useState(false)
  const builtinModels = builtin.data?.byPlatform?.[platform] ?? []
  const name = PLATFORM_NAME[platform]
  const busy = restore.isPending || clear.isPending

  const handleRestore = async () => {
    const custom = customModels(builtinModels, models, platform)
    const ok = await confirm({
      title: `恢复 ${name} 内置模型`,
      message: `清单会换成内置的 ${builtinModels.length} 个模型，“列出”开关回到默认。${
        custom.length ? `不在内置表里的 ${custom.length} 个模型会被移除：${previewNames(custom)}；它们的手动价格一并删除。` : ''
      }`,
      confirmText: '恢复内置',
      tone: 'danger',
    })
    if (!ok) return
    restore.mutate(platform, {
      onSuccess: (res) => toast.success(`${name} 清单已恢复为内置的 ${res.status.models.length} 个模型`),
      onError: (e) => toast.error(`恢复失败: ${extractErrorMessage(e)}`),
    })
  }

  const handleClear = async () => {
    const ok = await confirm({
      title: `清空 ${name} 模型清单`,
      message: `清空后 ${name} 不再限制模型：任何模型名都放行，由账号自己的名单和映射决定能不能接；对外的模型列表改为列出账号声明的模型。清单里的 ${models.length} 个模型会被移除，手动填的价格一并删除。`,
      confirmText: '清空',
      tone: 'danger',
    })
    if (!ok) return
    clear.mutate(platform, {
      onSuccess: () => toast.success(`${name} 清单已清空，不再限制模型`),
      onError: (e) => toast.error(`清空失败: ${extractErrorMessage(e)}`),
    })
  }

  return (
    <>
      <div className="flex flex-wrap items-center gap-1.5">
        <Button size="xs" variant="outline" disabled={builtin.isLoading} onClick={() => setQuickAdd(true)}>
          <ListPlus />
          快捷添加
        </Button>
        {extra}
        <Button size="xs" variant="outline" onClick={() => setSyncing(true)}>
          <RefreshCcw />
          同步号池上游
        </Button>
        <Button size="xs" variant="outline" disabled={busy || builtinModels.length === 0} onClick={() => void handleRestore()}>
          {restore.isPending ? <Spinner size="sm" /> : <RotateCcw />}
          恢复内置
        </Button>
        <Button size="xs" variant="outline" disabled={busy || models.length === 0} onClick={() => void handleClear()}>
          {clear.isPending ? <Spinner size="sm" /> : <Eraser />}
          清空
        </Button>
      </div>
      {quickAdd && <QuickAddDialog platform={platform} builtin={builtinModels} catalog={models} onClose={() => setQuickAdd(false)} />}
      {syncing && <AccountSyncDialog platform={platform} onClose={() => setSyncing(false)} />}
    </>
  )
}

function ModelChip({
  selected,
  tone = 'neutral',
  onClick,
  children,
}: {
  selected?: boolean
  tone?: 'neutral' | 'added' | 'removed'
  onClick?: () => void
  children: ReactNode
}) {
  const className = cn(
    'inline-flex max-w-full items-center rounded-md border px-2 py-1 font-mono text-[0.7rem] leading-none',
    tone === 'added' && 'border-success/40 bg-success/10 text-success',
    tone === 'removed' && 'border-destructive/40 bg-destructive/5 text-destructive line-through',
    tone === 'neutral' && (selected ? 'border-primary bg-primary/10 text-foreground' : 'border-input bg-card text-muted-foreground'),
    onClick && 'cursor-pointer transition-colors hover:border-primary/60 hover:text-foreground',
  )
  if (!onClick) return <span className={className}><span className="truncate">{children}</span></span>
  return (
    <button type="button" aria-pressed={selected} className={className} onClick={onClick}>
      <span className="truncate">{children}</span>
    </button>
  )
}

// ─── 快捷添加 ─────────────────────────────────────────────────────────────────

function QuickAddDialog({
  platform,
  builtin,
  catalog,
  onClose,
}: {
  platform: Platform
  builtin: ModelCapabilityItem[]
  catalog: ModelCapabilityItem[]
  onClose: () => void
}) {
  const add = useAddCatalogModels()
  const groups = useMemo(() => quickAddGroups(platform, builtin, catalog), [platform, builtin, catalog])
  const [selected, setSelected] = useState<Map<string, QuickAddItem>>(() => new Map())
  const [text, setText] = useState('')
  const [listed, setListed] = useState(true)

  const present = useMemo(() => new Set(catalog.map((item) => normalizeModelId(item.model, platform))), [catalog, platform])
  const typed = parseModelNames(text, platform)
  const invalid = typed.filter((model) => !isValidModelName(model))
  const already = typed.filter((model) => present.has(model))
  const typedItems = typed
    .filter((model) => isValidModelName(model) && !present.has(model) && !selected.has(model))
    .map((model): QuickAddItem => ({ model }))
  const items = [...selected.values(), ...typedItems]

  const toggle = (item: QuickAddItem) =>
    setSelected((prev) => {
      const next = new Map(prev)
      if (next.has(item.model)) next.delete(item.model)
      else next.set(item.model, item)
      return next
    })
  const setGroup = (groupItems: QuickAddItem[], on: boolean) =>
    setSelected((prev) => {
      const next = new Map(prev)
      for (const item of groupItems) {
        if (on) next.set(item.model, item)
        else next.delete(item.model)
      }
      return next
    })

  const submit = () =>
    add.mutate(
      {
        platform,
        listed,
        models: items.map((item) => (item.inheritFrom ? { model: item.model, inheritFrom: item.inheritFrom } : item.model)),
      },
      {
        onSuccess: (res) => {
          toast.success(`已加入 ${res.added.length} 个模型${res.skipped.length ? `，${res.skipped.length} 个已在清单里` : ''}`)
          onClose()
        },
        onError: (e) => toast.error(`添加失败: ${extractErrorMessage(e)}`),
      },
    )

  return (
    <ModalShell
      open
      onClose={onClose}
      title={`快捷添加 ${PLATFORM_NAME[platform]} 模型`}
      description="清单里的名字才会被放行（清单为空时不限制）。点一下选中，再点一下取消；确认后直接保存。"
      width="max-w-3xl"
      footer={
        <>
          <label className="mr-auto flex items-center gap-2 text-sm">
            <Switch checked={listed} onCheckedChange={setListed} aria-label="加入后对外列出" />
            加入后对外列出
          </label>
          <Button variant="outline" onClick={onClose} disabled={add.isPending}>取消</Button>
          <Button disabled={add.isPending || items.length === 0 || invalid.length > 0} onClick={submit}>
            {add.isPending ? <Spinner size="sm" /> : <ListPlus />}
            加入所选（{items.length}）
          </Button>
        </>
      }
    >
      <div className="space-y-5">
        {groups.length === 0 && (
          <p className="text-sm text-muted-foreground">内置模型都已在清单里，也没有可补的写法。其它名字可以在下面手动填。</p>
        )}
        {groups.map((group) => {
          const allOn = group.items.every((item) => selected.has(item.model))
          return (
            <section key={group.key} className="space-y-2">
              <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
                <div className="text-sm font-semibold">
                  {group.title}
                  <span className="ml-1.5 text-xs font-normal text-muted-foreground">{group.items.length} 个</span>
                </div>
                <Button size="xs" variant="ghost" onClick={() => setGroup(group.items, !allOn)}>{allOn ? '取消全选' : '全选'}</Button>
              </div>
              <p className="text-xs leading-5 text-muted-foreground">{group.hint}</p>
              <div className="flex flex-wrap gap-1.5">
                {group.items.map((item) => (
                  <ModelChip key={item.model} selected={selected.has(item.model)} onClick={() => toggle(item)}>
                    {item.model}
                  </ModelChip>
                ))}
              </div>
            </section>
          )
        })}
        <section className="space-y-2">
          <div className="text-sm font-semibold">其它名字</div>
          <p className="text-xs leading-5 text-muted-foreground">
            上游自己起的模型名、带后缀的写法等。空格、逗号或换行分隔；只能用小写字母、数字和 - _ . : [ ] / @（大写会自动转小写）。
          </p>
          <Textarea
            rows={3}
            className="font-mono text-xs"
            value={text}
            placeholder={NAME_PLACEHOLDER[platform]}
            disabled={add.isPending}
            onChange={(e) => setText(e.target.value)}
          />
          {invalid.length > 0 && <p className="text-xs text-destructive">这些名字含有不能用的字符：{previewNames(invalid)}</p>}
          {already.length > 0 && <p className="text-xs text-muted-foreground">已在清单里，会跳过：{previewNames(already)}</p>}
        </section>
      </div>
    </ModalShell>
  )
}

// ─── 同步号池上游模型 ─────────────────────────────────────────────────────────

function ChipList({ title, hint, names, tone }: { title: string; hint?: string; names: string[]; tone?: 'neutral' | 'added' | 'removed' }) {
  if (names.length === 0) return null
  return (
    <section className="space-y-1.5">
      <div className="text-sm font-semibold">
        {title}
        <span className="ml-1.5 text-xs font-normal text-muted-foreground">{names.length} 个</span>
      </div>
      {hint && <p className="text-xs leading-5 text-muted-foreground">{hint}</p>}
      <div className="flex flex-wrap gap-1.5">
        {names.map((name) => <ModelChip key={name} tone={tone}>{name}</ModelChip>)}
      </div>
    </section>
  )
}

function AccountSyncDialog({ platform, onClose }: { platform: Platform; onClose: () => void }) {
  const sync = useSyncCatalogWithAccounts()
  const [preview, setPreview] = useState<ModelCatalogAccountSyncResponse | null>(null)
  const [error, setError] = useState<string | null>(null)
  const started = useRef(false)
  const name = PLATFORM_NAME[platform]

  const probe = () => {
    setError(null)
    setPreview(null)
    sync.mutate({ platform }, {
      onSuccess: setPreview,
      onError: (e) => setError(extractErrorMessage(e)),
    })
  }
  // 弹层一打开就探测一次；开发模式下 effect 会跑两遍，用 ref 挡住第二遍。
  useEffect(() => {
    if (started.current) return
    started.current = true
    probe()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const apply = () => {
    if (!preview) return
    sync.mutate({ platform, apply: true, models: preview.models }, {
      onSuccess: (res) => {
        toast.success(`${name} 清单已同步：内置模型 ${res.models.length} 个${res.keptCustom.length ? `，保留非内置模型 ${res.keptCustom.length} 个` : ''}`)
        onClose()
      },
      onError: (e) => toast.error(`写入失败: ${extractErrorMessage(e)}`),
    })
  }

  const unchanged = preview !== null && preview.added.length === 0 && preview.removed.length === 0
  return (
    <ModalShell
      open
      onClose={onClose}
      title={`同步 ${name} 号池上游模型`}
      description="探测每个启用账号的上游模型列表，把各账号能接的模型合起来（写了映射规则的，把映射前的名字也算上），和内置模型表取交集，作为清单里的内置模型。清单里不在内置表里的模型不动。"
      width="max-w-3xl"
      footer={
        <>
          <Button variant="outline" onClick={onClose} disabled={sync.isPending}>取消</Button>
          <Button variant="outline" onClick={probe} disabled={sync.isPending}>
            {sync.isPending && !preview ? <Spinner size="sm" /> : <RefreshCcw />}
            重新探测
          </Button>
          <Button disabled={sync.isPending || !preview || preview.models.length === 0 || unchanged} onClick={apply}>
            {sync.isPending && preview ? <Spinner size="sm" /> : null}
            写入清单
          </Button>
        </>
      }
    >
      {error ? (
        <div className="whitespace-pre-wrap break-words border-l-2 border-destructive/60 pl-3 text-sm text-destructive">{error}</div>
      ) : !preview ? (
        <div className="flex items-center justify-center gap-2 py-10 text-sm text-muted-foreground">
          <Spinner size="sm" />
          正在探测账号上游的模型列表…
        </div>
      ) : (
        <div className="space-y-5">
          <section className="space-y-1.5">
            <div className="text-sm font-semibold">账号探测结果</div>
            <div className="divide-y rounded-md border">
              {preview.accounts.map((account) => (
                <div key={account.accountId} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2 text-sm">
                  <span className="min-w-0 flex-1 truncate font-medium" title={account.name}>{account.name}</span>
                  {account.ok ? (
                    <>
                      <Badge size="xs" tone="success">已取到</Badge>
                      <span className="text-xs tabular-nums text-muted-foreground">上游 {account.upstreamCount} 个 · 内置表内能接 {account.models.length} 个</span>
                    </>
                  ) : (
                    <>
                      <Badge size="xs" tone="error">失败</Badge>
                      <span className="w-full break-words text-xs text-destructive">{account.error}</span>
                    </>
                  )}
                </div>
              ))}
            </div>
          </section>
          {preview.models.length === 0 ? (
            <EmptyState title="和内置模型表没有交集" description="号池上游报出的模型都不在内置表里，不能写入：否则清单会失去全部内置模型。要放行上游自己的模型名，用“快捷添加”手动加。" />
          ) : (
            <ChipList title="同步后清单里的内置模型" names={preview.models} />
          )}
          <ChipList title="新增" names={preview.added} tone="added" />
          <ChipList title="移除" hint="这些内置模型没有任何启用账号能接。" names={preview.removed} tone="removed" />
          <ChipList title="保留的非内置模型" hint="手动添加或从来源同步的模型，同步不动它们。" names={preview.keptCustom} />
          {preview.upstreamOnlyTotal > 0 && (
            <section className="space-y-1.5">
              <div className="text-sm font-semibold">
                上游有、内置表没有
                <span className="ml-1.5 text-xs font-normal text-muted-foreground">{preview.upstreamOnlyTotal} 个</span>
              </div>
              <p className="text-xs leading-5 text-muted-foreground">上游自己的模型名不会进清单；要放行就用“快捷添加”手动加。</p>
              <p className="max-h-28 overflow-y-auto break-words rounded-md border bg-muted/20 p-2 font-mono text-[0.7rem] leading-5 text-muted-foreground">
                {preview.upstreamOnly.join('  ')}
                {preview.upstreamOnlyTotal > preview.upstreamOnly.length ? `  … 另有 ${preview.upstreamOnlyTotal - preview.upstreamOnly.length} 个` : ''}
              </p>
            </section>
          )}
          {unchanged && preview.models.length > 0 && <p className="text-xs text-muted-foreground">清单已经和号池上游一致，没有需要写入的改动。</p>}
        </div>
      )}
    </ModalShell>
  )
}
