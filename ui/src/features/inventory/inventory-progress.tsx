import { Badge, Spinner } from '@/components/ui'
import type { InventoryProgress } from '@/lib/inventory-progress'

export function InventoryProgressPanel({ progress, running }: { progress: InventoryProgress | null; running: boolean }) {
  if (!progress) return null
  const percent = progress.total ? Math.round(progress.completed / progress.total * 100) : 0
  const action = progress.phase === 'checking' ? '查询' : progress.phase === 'moving' ? '移入' : progress.phase === 'pushing' ? '推送' : '导入'
  return (
    <div className="space-y-2 rounded-lg border bg-muted/20 p-3" aria-live="polite">
      <div className="flex items-center justify-between text-sm">
        <span className="flex items-center gap-2">{running && <Spinner size="sm" />}{running ? `${action}中` : '处理进度'}：已完成 {progress.completed} / {progress.total}</span>
        <span className="tabular-nums">{percent}%</span>
      </div>
      <progress className="h-2 w-full accent-primary" max={Math.max(1, progress.total)} value={progress.completed} aria-label={`${action}完成进度`} />
      {running && (progress.activeCount ?? 0) > 1 && <p className="text-xs text-muted-foreground">正在并发推送 {progress.activeCount} 个账号（不同代理）</p>}
      {running && (progress.activeCount ?? 0) <= 1 && progress.currentIndex && <p className="text-xs text-muted-foreground">正在{action}第 {progress.currentIndex} / {progress.total} 个账号</p>}
      <div className="flex gap-2"><Badge tone="success">成功 {progress.success}</Badge><Badge tone="warning">跳过 {progress.skipped}</Badge><Badge tone="error">失败 {progress.failed}</Badge></div>
    </div>
  )
}
