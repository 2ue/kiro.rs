import { useCallback, useEffect, useRef, useState } from 'react'
import { AlertTriangle, CheckCircle2, RefreshCw, RotateCcw, Sparkles } from 'lucide-react'
import { toast } from 'sonner'
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Spinner,
} from '@/components/ui'
import { extractErrorMessage } from '@/lib/utils'
import {
  applyScoreProfile,
  getScoreProfile,
  restoreScoreProfile,
} from '@/api/credentials'
import type { ScoreProfileApplyResponse, ScoreProfileBackup, ScoreProfileRow } from '@/types/api'

function formatValue(value: unknown): string {
  if (value === null || value === undefined) return '—'
  if (typeof value === 'boolean') return value ? '开' : '关'
  if (typeof value === 'string') return value
  if (Array.isArray(value)) {
    if (value.length === 0) return '（空）'
    if (value.every((item) => typeof item === 'string')) return (value as string[]).join(', ')
    return JSON.stringify(value)
  }
  return JSON.stringify(value)
}

function RowLine({ row }: { row: ScoreProfileRow }) {
  return (
    <div className="grid gap-1 border-b py-2.5 last:border-b-0 sm:grid-cols-[minmax(0,1fr)_auto] sm:items-start sm:gap-4">
      <div className="min-w-0 space-y-1">
        <div className="flex items-center gap-2">
          {row.changed ? (
            <AlertTriangle className="size-3.5 shrink-0 text-amber-500" />
          ) : (
            <CheckCircle2 className="size-3.5 shrink-0 text-emerald-500" />
          )}
          <code className="break-all font-mono text-xs font-semibold">{row.path}</code>
        </div>
        <div className="pl-5 text-xs leading-5 text-muted-foreground">{row.why}</div>
      </div>
      {row.changed ? (
        <div className="flex flex-wrap items-center gap-1.5 pl-5 text-xs sm:justify-end sm:pl-0">
          <span className="rounded bg-muted px-1.5 py-0.5 font-mono text-muted-foreground line-through">
            {formatValue(row.current)}
          </span>
          <span className="text-muted-foreground">→</span>
          <span className="rounded bg-emerald-500/10 px-1.5 py-0.5 font-mono font-semibold text-emerald-600 dark:text-emerald-400">
            {formatValue(row.target)}
          </span>
        </div>
      ) : (
        <div className="px-1.5 pl-5 font-mono text-xs text-muted-foreground sm:pl-0">
          {formatValue(row.current)}
        </div>
      )}
    </div>
  )
}

/**
 * 一键加载满分配置：先把当前配置存成备份，再把评分相关的那些项写成满分形态。
 * 打开时先取差异，逐条列出来给确认；应用后把备份 id 留在弹窗里，方便立刻回退。
 */
export function ScoreProfileDialog({
  open,
  onOpenChange,
  onApplied,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onApplied?: () => void
}) {
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState<string | null>(null)
  const loadRevision = useRef(0)
  const [applying, setApplying] = useState(false)
  const [rows, setRows] = useState<ScoreProfileRow[]>([])
  const [pending, setPending] = useState(0)
  const [backups, setBackups] = useState<ScoreProfileBackup[]>([])
  const [applied, setApplied] = useState<ScoreProfileApplyResponse | null>(null)
  const [restoring, setRestoring] = useState<string | null>(null)

  const load = useCallback(async () => {
    const revision = ++loadRevision.current
    setLoading(true)
    setLoadError(null)
    try {
      const data = await getScoreProfile()
      if (revision !== loadRevision.current) return
      setRows(data.rows)
      setPending(data.pending)
      setBackups(data.backups)
    } catch (error) {
      if (revision === loadRevision.current) setLoadError(extractErrorMessage(error))
    } finally {
      if (revision === loadRevision.current) setLoading(false)
    }
  }, [])

  // The parent opens this controlled dialog directly, without a DialogTrigger.
  useEffect(() => {
    if (!open) return
    setApplied(null)
    void load()
    return () => { loadRevision.current += 1 }
  }, [open, load])

  const handleApply = async () => {
    setApplying(true)
    try {
      const result = await applyScoreProfile()
      setApplied(result)
      setRows(result.rows)
      setPending(result.rows.filter((row) => row.changed).length)
      toast.success(`已加载满分配置，${result.applied} 项被改写；原配置已备份`)
      onApplied?.()
      const data = await getScoreProfile()
      setBackups(data.backups)
    } catch (error) {
      toast.error(extractErrorMessage(error))
    } finally {
      setApplying(false)
    }
  }

  const handleRestore = async (id: string) => {
    setRestoring(id)
    try {
      await restoreScoreProfile(id)
      toast.success('已从备份恢复配置')
      setApplied(null)
      onApplied?.()
      await load()
    } catch (error) {
      toast.error(extractErrorMessage(error))
    } finally {
      setRestoring(null)
    }
  }

  const changedRows = rows.filter((row) => row.changed)
  const doneRows = rows.filter((row) => !row.changed)

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-3xl">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Sparkles className="size-4" />
            加载满分配置
          </DialogTitle>
          <DialogDescription>
            只覆盖影响协议检测的那些项，逐条列在下面。确认前会先把当前整份运行配置存成一份可恢复的备份。
          </DialogDescription>
        </DialogHeader>
        <DialogBody className="max-h-[65vh] space-y-4 overflow-y-auto">
          {loading ? (
            <div className="flex items-center gap-2 py-8 text-sm text-muted-foreground">
              <Spinner /> 正在读取当前配置与满分配置的差异…
            </div>
          ) : loadError !== null ? (
            <div role="alert" className="space-y-2 py-4 text-sm">
              <p>无法读取配置差异，{loadError}</p>
              <Button type="button" variant="outline" size="sm" onClick={() => void load()}>
                重新读取
              </Button>
            </div>
          ) : (
            <>
              {applied ? (
                <div className="rounded-lg border border-emerald-500/40 bg-emerald-500/5 p-3 text-xs leading-6">
                  <div className="font-semibold text-emerald-600 dark:text-emerald-400">
                    已加载满分配置，{applied.applied} 项被改写
                  </div>
                  <div className="mt-1 break-all text-muted-foreground">
                    备份：<code className="font-mono">{applied.backupId}</code>（{applied.backupLabel}）
                  </div>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    className="mt-2"
                    disabled={restoring === applied.backupId}
                    onClick={() => void handleRestore(applied.backupId)}
                  >
                    <RotateCcw className="size-3.5" />
                    恢复到这份备份
                  </Button>
                </div>
              ) : pending === 0 ? (
                <div className="rounded-lg border p-3 text-xs leading-6 text-muted-foreground">
                  当前配置已经和满分配置一致，没有需要改写的项。仍然可以点下面的按钮跑一次：它会先备份，再原样写回。
                </div>
              ) : (
                <div className="rounded-lg border border-amber-500/40 bg-amber-500/5 p-3 text-xs leading-6">
                  有 <strong className="font-semibold">{pending}</strong> 项将被改写。确认后立即生效，写入前自动备份当前配置。
                </div>
              )}

              {changedRows.length > 0 && (
                <section>
                  <div className="mb-1 text-xs font-semibold text-amber-600 dark:text-amber-400">
                    待修改（{changedRows.length}）
                  </div>
                  <div className="rounded-lg border px-3">
                    {changedRows.map((row) => (
                      <RowLine key={row.path} row={row} />
                    ))}
                  </div>
                </section>
              )}

              {doneRows.length > 0 && (
                <section>
                  <div className="mb-1 text-xs font-semibold text-muted-foreground">
                    已达标（{doneRows.length}）
                  </div>
                  <div className="rounded-lg border px-3">
                    {doneRows.map((row) => (
                      <RowLine key={row.path} row={row} />
                    ))}
                  </div>
                </section>
              )}

              {backups.length > 0 && (
                <section>
                  <div className="mb-1 flex items-center justify-between text-xs font-semibold text-muted-foreground">
                    <span>已有备份（{backups.length}）</span>
                    <Button type="button" variant="ghost" size="sm" onClick={() => void load()}>
                      <RefreshCw className="size-3.5" />
                      刷新
                    </Button>
                  </div>
                  <div className="space-y-1 rounded-lg border p-2">
                    {backups.slice(0, 5).map((backup) => (
                      <div key={backup.id} className="flex flex-wrap items-center justify-between gap-2 px-1 py-1">
                        <div className="min-w-0">
                          <div className="break-all font-mono text-[11px]">{backup.id}</div>
                          <div className="text-[11px] text-muted-foreground">
                            {backup.label || '无备注'} · {new Date(backup.createdAt).toLocaleString()}
                          </div>
                        </div>
                        <Button
                          type="button"
                          variant="outline"
                          size="sm"
                          disabled={restoring === backup.id}
                          onClick={() => void handleRestore(backup.id)}
                        >
                          {restoring === backup.id ? <Spinner /> : <RotateCcw className="size-3.5" />}
                          恢复
                        </Button>
                      </div>
                    ))}
                  </div>
                </section>
              )}
            </>
          )}
        </DialogBody>
        <DialogFooter>
          <Button type="button" variant="ghost" onClick={() => onOpenChange(false)}>
            关闭
          </Button>
          <Button type="button" disabled={loading || loadError !== null || applying} onClick={() => void handleApply()}>
            {applying ? <Spinner /> : <Sparkles className="size-4" />}
            {applying ? '正在应用…' : '确认覆盖并备份'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
