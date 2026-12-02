import { CopyPlus, FlaskConical, Pencil, Power, RotateCcw, Trash2 } from 'lucide-react'
import { Badge, Button, Checkbox, Progress } from '@/components/ui'
import { cn } from '@/lib/utils'
import type { ExternalPool, ExternalPoolStatus, ExternalPoolsConfig } from '@/types/api'
import { poolState, runtimeFlags, STATE_LABELS } from './external-pool-list'
import { authLabel, poolBodyModeSummary, poolHeaderProfileSummary, poolModelMappingSummary, poolRouteSummary, poolSupportedModelsSummary, poolUsageSummary, streamRetrySummary } from './external-pool-utils'

interface Props {
  pool: ExternalPool
  status?: ExternalPoolStatus
  config: ExternalPoolsConfig
  selected: boolean
  compact: boolean
  busy: boolean
  copying: boolean
  onSelect: () => void
  onEdit: () => void
  onCopy: () => void
  onTest: () => void
  onToggle: () => void
  onClearDisabled: () => void
  onClearCooldown: () => void
  onDelete: () => void
}

const dateLabel = (value: string) => Number.isFinite(Date.parse(value)) ? new Date(value).toLocaleString('zh-CN', { hour12: false }) : '未知'

export function ExternalPoolAccountCard(props: Props) {
  const { pool, status, config, selected, compact, busy } = props
  const state = poolState(pool, status)
  const flags = runtimeFlags(pool, status)
  const quality = status?.quality
  const load = status ? Math.min(100, status.inFlight / Math.max(1, pool.maxConcurrentRequests) * 100) : 0
  const tone = state === 'ready' ? 'success' : state === 'auto_disabled' ? 'error' : state === 'cooldown' || state === 'full' ? 'warning' : 'neutral'
  return (
    <article aria-label={`外部账号 ${pool.name}`} className={cn('min-w-0 rounded-xl border bg-card p-4 shadow-sm transition-colors', selected ? 'border-primary bg-primary/[0.03]' : 'border-border/60', compact && 'xl:grid xl:grid-cols-[minmax(14rem,1.3fr)_minmax(14rem,1fr)_minmax(10rem,.8fr)_auto] xl:items-center xl:gap-5')}>
      <div className="flex min-w-0 items-start gap-3">
        <Checkbox className="mt-1" aria-label={`选择外部账号 ${pool.name}`} checked={selected} disabled={busy} onCheckedChange={props.onSelect} />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-xs tabular-nums text-muted-foreground">#{pool.id}</span>
            <button className="min-w-0 break-all text-left font-semibold hover:text-primary" onClick={props.onEdit} disabled={busy}>{pool.name}</button>
            <Badge tone={tone}>{STATE_LABELS[state]}</Badge>
          </div>
          <div className="mt-2 break-all text-xs text-muted-foreground" title={pool.baseUrl}>{pool.baseUrl}</div>
          <div className="mt-1 flex flex-wrap gap-x-3 text-xs text-muted-foreground"><span>{authLabel(pool.authType)}</span><span>{pool.maskedApiKey || 'Key 已保存'}</span><span>优先级 {pool.priority}</span></div>
        </div>
      </div>
      <div className={cn('min-w-0 space-y-2', !compact ? 'mt-4' : 'mt-3 xl:mt-0')}>
        <div className="flex items-center justify-between text-xs"><span className="text-muted-foreground">并发占用</span><span className="font-medium tabular-nums">{status ? status.inFlight : '—'} / {pool.maxConcurrentRequests}</span></div>
        <Progress value={load} className="h-1.5" />
        <div className="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground">
          <span>错误率 {quality?.scoringActive ? `${Math.round(quality.recentErrorRate * 100)}%` : '—'}</span>
          <span>首字 {quality?.ttftEwmaMs != null ? `${Math.round(quality.ttftEwmaMs)}ms` : '—'}</span>
          <span>样本 {quality?.sampleCount ?? 0}</span>
        </div>
        <div className="flex flex-wrap gap-1">
          {flags.has('probation') && <Badge tone="warning">观察期 {quality?.probationRemainingSecs}s</Badge>}
          {flags.has('cooldown') && <Badge tone="warning">冷却 {status?.cooldownRemainingSecs}s</Badge>}
          {flags.has('failing') && <Badge tone="error">近期失败 {status?.transientFailureStreak} 次</Badge>}
        </div>
      </div>
      <div className={cn('min-w-0 text-xs text-muted-foreground', compact ? 'mt-3 xl:mt-0' : 'mt-4')}>
        <p className="break-words">{poolSupportedModelsSummary(pool)}</p>
        <p className="mt-1">添加于 {dateLabel(pool.createdAt)}</p>
        {pool.notes && <p className="mt-1 line-clamp-2 break-words" title={pool.notes}>{pool.notes}</p>}
        {pool.enabled && state !== 'ready' && state !== 'unknown' && <p className="mt-1 break-words text-warning">{status?.skippedReason || pool.autoDisabledReason || status?.cooldownReason}</p>}
      </div>
      <div className={cn('min-w-0', compact ? 'mt-3 xl:mt-0 xl:max-w-64' : 'mt-4')}>
        <div className="flex flex-wrap gap-1">
          <Button variant="ghost" size="xs" disabled={busy} onClick={props.onEdit}><Pencil className="size-3.5" />编辑</Button>
          <Button variant="ghost" size="xs" disabled={busy || props.copying} onClick={props.onCopy}><CopyPlus className="size-3.5" />{props.copying ? '复制中' : '复制'}</Button>
          <Button variant="ghost" size="xs" disabled={busy} onClick={props.onTest}><FlaskConical className="size-3.5" />测试</Button>
          <Button variant="ghost" size="xs" disabled={busy} onClick={props.onToggle}><Power className="size-3.5" />{pool.enabled ? '停用' : '启用'}</Button>
          {flags.has('auto_disabled') && <Button variant="ghost" size="xs" disabled={busy} onClick={props.onClearDisabled}><RotateCcw className="size-3.5" />清除禁用</Button>}
          {flags.has('cooldown') && <Button variant="ghost" size="xs" disabled={busy} onClick={props.onClearCooldown}><RotateCcw className="size-3.5" />清除冷却</Button>}
          <Button variant="ghost" size="xs" className="text-destructive hover:text-destructive" disabled={busy} onClick={props.onDelete}><Trash2 className="size-3.5" />删除</Button>
        </div>
      </div>
      <details className={cn('mt-3 border-t border-border/50 pt-2 text-xs text-muted-foreground', compact && 'xl:col-span-4')}>
        <summary className="cursor-pointer select-none hover:text-foreground">配置与诊断详情</summary>
        <div className="mt-2 space-y-1.5 break-words leading-5">
          <p>{poolUsageSummary(pool, config)} · {streamRetrySummary(pool, config)}</p>
          <p>{poolRouteSummary(pool)} · {poolBodyModeSummary(pool)} · {poolHeaderProfileSummary(pool)} · {poolModelMappingSummary(pool)}</p>
          <p>更新时间 {dateLabel(pool.updatedAt)}</p>
          {quality?.latencyEwmaMs != null && <p>总延迟 {Math.round(quality.latencyEwmaMs)}ms · 恢复进度 {Math.round(quality.recoveryProgress * 100)}%</p>}
          {pool.autoDisabledLastError && <p className="text-destructive">{pool.autoDisabledLastError}</p>}
        </div>
      </details>
    </article>
  )
}
