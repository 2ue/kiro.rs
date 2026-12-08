// 批量“从上游刷新模型”：先探测每个账号的上游模型列表、列出和现有名单差在哪，勾选确认后才写入。
// 探测只读不改；写入逐个调用单账号的更新接口，只改“支持模型”这一项。
import { useEffect, useRef, useState } from 'react'
import { discoverStoredAccountSupportedModels, updateAccount } from '@/api/accounts'
import { ModalShell } from '@/components/patterns'
import { Badge, Button, Checkbox, Spinner } from '@/components/ui'
import { extractErrorMessage } from '@/lib/utils'
import type { Account } from '@/types/api'
import { runWithConcurrency } from './account-batch'
import { REFRESH_SKIP_LABELS, modelRefreshDiff, modelRefreshSkipReason, type ModelRefreshDiff } from './account-model-refresh.ts'

type RowPhase = 'skipped' | 'pending' | 'probing' | 'failed' | 'unchanged' | 'changed' | 'applying' | 'applied' | 'apply_failed'

interface Row {
  account: Account
  phase: RowPhase
  message?: string
  diff?: ModelRefreshDiff
  checked: boolean
}

const PHASE_BADGE: Record<RowPhase, { label: string; tone: 'neutral' | 'info' | 'success' | 'warning' | 'error' }> = {
  skipped: { label: '跳过', tone: 'neutral' },
  pending: { label: '等待', tone: 'neutral' },
  probing: { label: '探测中', tone: 'info' },
  failed: { label: '探测失败', tone: 'error' },
  unchanged: { label: '无变化', tone: 'neutral' },
  changed: { label: '有变化', tone: 'warning' },
  applying: { label: '写入中', tone: 'info' },
  applied: { label: '已写入', tone: 'success' },
  apply_failed: { label: '写入失败', tone: 'error' },
}

function ModelNames({ label, names, tone }: { label: string; names: string[]; tone: 'added' | 'removed' }) {
  if (names.length === 0) return null
  return (
    <div className={tone === 'removed' ? 'text-destructive' : 'text-success'}>
      {label} {names.length}：<span className="break-all font-mono text-[0.7rem]">{names.join('、')}</span>
    </div>
  )
}

export function AccountBatchDiscoverModal({
  accounts,
  onClose,
  onApplied,
}: {
  /** 要处理的账号；`null` 表示弹窗没开。打开时就按这份名单开始探测。 */
  accounts: Account[] | null
  onClose: () => void
  /** 写入结束后调用（刷新账号列表）。 */
  onApplied: () => void
}) {
  const [rows, setRows] = useState<Row[]>([])
  const [busy, setBusy] = useState<'probing' | 'applying' | null>(null)
  // 每开一次弹窗换一个编号：关掉或重开之后，上一轮还在路上的结果不再写进界面。
  const round = useRef(0)
  const patch = (current: number, id: number, next: Partial<Row>) => {
    if (round.current !== current) return
    setRows((prev) => prev.map((row) => (row.account.id === id ? { ...row, ...next } : row)))
  }

  useEffect(() => {
    if (!accounts) return
    const current = ++round.current
    const initial: Row[] = accounts.map((account) => {
      const skip = modelRefreshSkipReason(account)
      return skip ? { account, phase: 'skipped', message: REFRESH_SKIP_LABELS[skip], checked: false } : { account, phase: 'pending', checked: false }
    })
    setRows(initial)
    const targets = initial.filter((row) => row.phase === 'pending').map((row) => row.account)
    setBusy(targets.length > 0 ? 'probing' : null)
    void runWithConcurrency(
      targets,
      async (account) => {
        patch(current, account.id, { phase: 'probing' })
        try {
          const found = (await discoverStoredAccountSupportedModels(account.id)).supportedModels ?? []
          // 上游一个模型都没报：写进去等于把名单清空（变成不限制），不当成可以写入的结果。
          if (found.length === 0) return patch(current, account.id, { phase: 'failed', message: '上游没有返回任何模型' })
          const diff = modelRefreshDiff(account.supportedModels ?? [], found)
          if (diff.added.length === 0 && diff.removed.length === 0) patch(current, account.id, { phase: 'unchanged', diff })
          else patch(current, account.id, { phase: 'changed', diff, checked: true })
        } catch (error) {
          patch(current, account.id, { phase: 'failed', message: extractErrorMessage(error) })
        }
      },
      { shouldStop: () => round.current !== current },
    ).then(() => {
      if (round.current === current) setBusy(null)
    })
    return () => {
      round.current += 1
    }
  }, [accounts])

  const selected = rows.filter((row) => row.phase === 'changed' && row.checked)
  const removing = selected.filter((row) => (row.diff?.removed.length ?? 0) > 0).length
  const count = (...phases: RowPhase[]) => rows.filter((row) => phases.includes(row.phase)).length
  const probed = count('failed', 'unchanged', 'changed', 'applying', 'applied', 'apply_failed')
  const probeTotal = rows.length - count('skipped')

  const apply = async () => {
    const current = round.current
    setBusy('applying')
    await runWithConcurrency(
      selected,
      async (row) => {
        patch(current, row.account.id, { phase: 'applying' })
        try {
          await updateAccount(row.account.id, { supportedModels: row.diff!.next })
          patch(current, row.account.id, { phase: 'applied', checked: false })
        } catch (error) {
          patch(current, row.account.id, { phase: 'apply_failed', message: extractErrorMessage(error), checked: false })
        }
      },
      { shouldStop: () => round.current !== current },
    )
    if (round.current === current) setBusy(null)
    onApplied()
  }

  return (
    <ModalShell
      open={accounts !== null}
      // 写入进行中不让关：关掉也拦不住已经发出去的请求，结果反而看不到了。
      onClose={() => {
        if (busy !== 'applying') onClose()
      }}
      title={`从上游刷新模型（${rows.length} 个账号）`}
      description="先探测每个账号上游的模型列表，列出和现有“支持模型”差在哪；勾选确认后才写入，写入只改这一项。"
      width="max-w-3xl"
      pinned={
        <div className="space-y-1.5 text-sm">
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
            <span>
              {busy === 'probing' ? (
                <span className="inline-flex items-center gap-1.5"><Spinner size="sm" />探测中 {probed}/{probeTotal}</span>
              ) : (
                <>已探测 {probed} 个</>
              )}
            </span>
            <span className="text-muted-foreground tabular-nums">
              有变化 {count('changed', 'applying')} · 无变化 {count('unchanged')} · 失败 {count('failed', 'apply_failed')} · 跳过 {count('skipped')} · 已写入 {count('applied')}
            </span>
          </div>
          {removing > 0 && (
            <div className="border-l-2 border-destructive/60 pl-3 text-xs text-destructive">
              勾选的账号里有 {removing} 个会移除模型：移除后这些账号不再承接这些模型。
            </div>
          )}
        </div>
      }
      footer={
        <>
          <Button variant="outline" size="sm" disabled={busy === 'applying'} onClick={onClose}>{count('applied') > 0 ? '关闭' : '取消'}</Button>
          <Button size="sm" disabled={busy !== null || selected.length === 0} onClick={() => void apply()}>
            {busy === 'applying' && <Spinner size="sm" />}
            写入所选（{selected.length}）
          </Button>
        </>
      }
    >
      <div className="overflow-hidden rounded-lg border border-border/70">
        <table className="w-full text-sm">
          <thead className="bg-muted/40 text-xs text-muted-foreground">
            <tr>
              <th className="w-9 px-3 py-2" />
              <th className="px-3 py-2 text-left font-medium">账号</th>
              <th className="w-24 px-3 py-2 text-left font-medium">结果</th>
              <th className="px-3 py-2 text-left font-medium">和现有名单的差别</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((row) => {
              const badge = PHASE_BADGE[row.phase]
              return (
                <tr key={row.account.id} className="border-t border-border/60 align-top">
                  <td className="px-3 py-2">
                    {row.phase === 'changed' && (
                      <Checkbox
                        checked={row.checked}
                        disabled={busy !== null}
                        aria-label={`写入 ${row.account.name}`}
                        onCheckedChange={(value) => setRows((prev) => prev.map((item) => (item.account.id === row.account.id ? { ...item, checked: value === true } : item)))}
                      />
                    )}
                  </td>
                  <td className="max-w-[14rem] px-3 py-2">
                    <div className="truncate font-medium" title={row.account.name}>{row.account.name}</div>
                    <div className="font-mono text-[0.68rem] text-muted-foreground">#{row.account.id} · 现有 {row.account.supportedModels?.length ?? 0} 个</div>
                  </td>
                  <td className="px-3 py-2"><Badge size="xs" tone={badge.tone}>{badge.label}</Badge></td>
                  <td className="space-y-1 px-3 py-2 text-xs">
                    {row.diff && (row.phase === 'changed' || row.phase === 'applying' || row.phase === 'applied' || row.phase === 'apply_failed') && (
                      <>
                        <ModelNames label="新增" names={row.diff.added} tone="added" />
                        <ModelNames label="移除" names={row.diff.removed} tone="removed" />
                      </>
                    )}
                    {row.phase === 'unchanged' && <span className="text-muted-foreground">上游返回 {row.diff?.next.length ?? 0} 个，和现有名单一致</span>}
                    {row.message && <div className={row.phase === 'skipped' ? 'text-muted-foreground' : 'break-words text-destructive'}>{row.message}</div>}
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
    </ModalShell>
  )
}
