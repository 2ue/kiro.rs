import { useState, type ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Ban, Eye, Filter, RefreshCw, Share2, ShieldCheck } from 'lucide-react'
import { getUsageRecords, getUsageRecordsPage } from '@/api/usage'
import { formatCompact, formatDateTime, formatNumber } from '@/lib/format'
import {
  Callout,
  EmptyState,
  ErrorState,
  Field,
  FieldGrid,
  LoadingState,
  PageContainer,
  PageHeader,
  Pagination,
  SectionCard,
  StatCard,
  StatGrid,
} from '@/components/patterns'
import {
  Badge,
  Button,
  Input,
  Segmented,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  type BadgeProps,
  type SegmentedOption,
} from '@/components/ui'
import type { UsageRecord } from '@/types/api'

type Action = 'all' | 'observe' | 'block' | 'external_only'
type Hit = { rule: string; name: string; category: string; source: string; count: number; matchedKeywords?: string[]; context?: string }
type Screening = { action: Action; evaluationFailed?: boolean; matchedRules?: number; truncated?: boolean; hits?: Hit[] }
type StatTone = 'default' | 'primary' | 'success' | 'warning' | 'error' | 'info'

const labels: Record<Action, string> = { all: '全部命中', observe: '仅记录', block: '直接拒绝', external_only: '仅转外部池' }

const actionOptions: SegmentedOption<Action>[] = [
  { value: 'all', label: '全部' },
  { value: 'observe', label: '仅记录' },
  { value: 'block', label: '直接拒绝' },
  { value: 'external_only', label: '仅转外部池' },
]

const statMeta: Record<Action, { icon: ReactNode; tone: StatTone }> = {
  all: { icon: <ShieldCheck />, tone: 'primary' },
  observe: { icon: <Eye />, tone: 'info' },
  block: { icon: <Ban />, tone: 'error' },
  external_only: { icon: <Share2 />, tone: 'warning' },
}

function metadata(record: UsageRecord): Screening | undefined {
  const value = record.errorMetadata as { requestScreening?: Screening } | null
  return value?.requestScreening
}

function actionTone(action: Action): BadgeProps['tone'] {
  if (action === 'block') return 'error'
  if (action === 'external_only') return 'warning'
  if (action === 'observe') return 'info'
  return 'neutral'
}

function statusTone(status: string): BadgeProps['tone'] {
  if (status === 'success') return 'success'
  if (/error|fail|reject|deny|block/i.test(status)) return 'error'
  return 'neutral'
}

export function ScreeningRecordsPage() {
  const [action, setAction] = useState<Action>('all')
  const [endpoint, setEndpoint] = useState('')
  const [hours, setHours] = useState('24')
  const [page, setPage] = useState(1)
  const [refresh, setRefresh] = useState(() => Date.now())
  const since = new Date(refresh - Number(hours) * 3600000).toISOString()
  const filters = { endpoint: endpoint || undefined, since }
  const records = useQuery({ queryKey: ['screening-records', filters, action, page, refresh], queryFn: () => getUsageRecordsPage({ ...filters, screeningAction: action, page, limit: 25 }) })
  const summary = useQuery({ queryKey: ['screening-summary', filters, refresh], queryFn: async () => {
    const actions: Action[] = ['all', 'observe', 'block', 'external_only']
    const counts = await Promise.all(actions.map(screeningAction => getUsageRecords({ ...filters, screeningAction, limit: 1 })))
    return actions.map((key, index) => ({ key, count: counts[index].total }))
  } })

  return (
    <PageContainer>
      <PageHeader
        actions={
          <Button size="sm" variant="outline" onClick={() => setRefresh(Date.now())} disabled={records.isFetching}>
            <RefreshCw className={records.isFetching ? 'animate-spin' : undefined} />
            刷新
          </Button>
        }
      />

      <SectionCard title="筛选" description="按路由、时间范围和处理动作筛选命中记录。" icon={<Filter />}>
        <FieldGrid min="13rem">
          <Field label="路由">
            <Input aria-label="筛查记录路由" placeholder="筛选路由，如 /cc" value={endpoint} onChange={e => { setEndpoint(e.target.value); setPage(1) }} />
          </Field>
          <Field label="时间范围">
            <Select value={hours} onValueChange={v => { setHours(v); setPage(1); setRefresh(Date.now()) }}>
              <SelectTrigger aria-label="筛查时间范围"><SelectValue /></SelectTrigger>
              <SelectContent>
                <SelectItem value="1">最近1小时</SelectItem>
                <SelectItem value="24">最近24小时</SelectItem>
                <SelectItem value="168">最近7天</SelectItem>
                <SelectItem value="720">最近30天</SelectItem>
              </SelectContent>
            </Select>
          </Field>
          <Field label="处理动作">
            <Segmented aria-label="筛查处理动作" value={action} onChange={v => { setAction(v); setPage(1) }} options={actionOptions} className="w-full" />
          </Field>
        </FieldGrid>
      </SectionCard>

      {summary.isError && <Callout tone="error">汇总加载失败，请刷新重试。</Callout>}
      <StatGrid min="12rem">
        {summary.data?.map(({ key, count }) => (
          <StatCard
            key={key}
            title={labels[key]}
            value={formatCompact(count)}
            valueTitle={formatNumber(count)}
            icon={statMeta[key].icon}
            tone={statMeta[key].tone}
          />
        ))}
      </StatGrid>

      <SectionCard
        plain
        title="命中记录"
        description="汇总覆盖选定时间和路由内全部已保留记录；记录沿用用量保留与清理周期，仅保存有限匹配片段。"
        bodyClassName="space-y-3"
      >
        {records.isPending && <LoadingState text="正在加载记录…" />}
        {records.isError && (
          <ErrorState
            title="记录加载失败"
            message="请刷新后重试。"
            action={<Button size="sm" variant="outline" onClick={() => setRefresh(Date.now())}>重试</Button>}
          />
        )}
        {records.data?.records.length === 0 && (
          <EmptyState title="没有命中记录" description="当前筛选范围内没有筛查命中。" />
        )}

        {records.data?.records.map(record => {
          const screening = metadata(record)
          return (
            <article key={record.id} className="min-w-0 space-y-3 rounded-xl bg-card p-4 shadow-sm">
              <div className="flex flex-wrap items-center gap-2">
                <Badge tone={screening ? actionTone(screening.action) : 'neutral'}>{screening ? labels[screening.action] : '筛查命中'}</Badge>
                <Badge tone={statusTone(record.status)} size="xs">{record.status}</Badge>
                {record.externalPoolName && <Badge tone="info" size="xs">外部池 {record.externalPoolName}</Badge>}
                <span className="text-xs text-muted-foreground">{formatDateTime(record.createdAt)}</span>
                <span className="text-xs font-medium text-foreground">{record.endpoint}</span>
                <span className="text-xs text-muted-foreground">{record.model}</span>
              </div>
              <div className="break-all font-mono text-[0.7rem] text-muted-foreground">{record.id} · Key {record.requestApiKeyId ?? '未归属'} · {record.stream ? '流式' : '非流式'}</div>
              {screening?.evaluationFailed && <Callout tone="error">规则检测失败，请检查规则配置；该请求已拒绝。</Callout>}
              {(record.errorMessage || record.errorType) && <Callout tone="error">{record.errorType ?? '处理失败'}：{record.errorMessage ?? '请在用量详情查看诊断'}</Callout>}
              {screening?.hits?.map(hit => (
                <div key={hit.rule} className="min-w-0 rounded-lg bg-muted/50 p-3 text-sm">
                  <div className="break-words font-medium">{hit.name} · {hit.category} · {hit.source} · 命中{hit.count}次</div>
                  <div className="mt-1 break-words text-xs text-muted-foreground">关键词：{hit.matchedKeywords?.join('、') || '重复或结构特征'}</div>
                  {hit.context && <pre className="mt-2 whitespace-pre-wrap break-words rounded-md bg-background/60 p-2 text-xs leading-5">{hit.context}</pre>}
                </div>
              ))}
              {screening?.truncated && <p className="text-xs text-muted-foreground">共命中 {screening.matchedRules} 条规则，明细已按保存上限截取。</p>}
            </article>
          )
        })}

        {(page > 1 || records.data?.hasNext) && (
          <Pagination page={page} hasNext={records.data?.hasNext ?? false} pending={records.isFetching} onPageChange={setPage} className="pt-1" />
        )}
      </SectionCard>
    </PageContainer>
  )
}
