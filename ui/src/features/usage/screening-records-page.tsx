import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { getUsageRecords, getUsageRecordsPage } from '@/api/usage'
import { Button, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue, Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui'
import { ScreeningIncidents } from '@/features/runtime/screening-incidents'
import type { UsageRecord } from '@/types/api'

type Action = 'all' | 'observe' | 'block' | 'external_only'
type Hit = { rule: string; name: string; category: string; source: string; count: number; matchedKeywords?: string[]; context?: string }
type Screening = { action: Action; evaluationFailed?: boolean; matchedRules?: number; truncated?: boolean; hits?: Hit[] }
const labels: Record<Action, string> = { all: '全部命中', observe: '仅记录', block: '直接拒绝', external_only: '仅转外部池' }
function metadata(record: UsageRecord): Screening | undefined {
  const value = record.errorMetadata as { requestScreening?: Screening } | null
  return value?.requestScreening
}
export function ScreeningRecordsPage() {
  return <div className="min-w-0 space-y-5">
    <header className="space-y-1.5">
      <h1 className="text-xl font-semibold">请求筛查记录</h1>
      <p className="text-sm leading-6 text-muted-foreground">审查规则命中和上游返回的疑似漏检信号。打开详情可查看请求原文、复核记录和处置结果。</p>
    </header>
    <Tabs defaultValue="incidents">
      <TabsList aria-label="记录类型">
        <TabsTrigger value="incidents">审查记录</TabsTrigger>
        <TabsTrigger value="usage">历史用量</TabsTrigger>
      </TabsList>
      <TabsContent value="incidents" className="mt-4"><ScreeningIncidents /></TabsContent>
      <TabsContent value="usage" className="mt-4"><ScreeningUsageRecords /></TabsContent>
    </Tabs>
  </div>
}

function ScreeningUsageRecords() {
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
  return <div className="space-y-5">
    <p className="text-sm text-muted-foreground">历史用量沿用用量记录的保留周期，仅包含有限的匹配片段。汇总覆盖选定时间和路由。</p>
    <div className="flex flex-wrap gap-3">
      <Input aria-label="筛查记录路由" placeholder="筛选路由，如 /cc" className="w-56" value={endpoint} onChange={e => { setEndpoint(e.target.value); setPage(1) }} />
      <Select value={hours} onValueChange={v => { setHours(v); setPage(1); setRefresh(Date.now()) }}><SelectTrigger className="w-36" aria-label="筛查时间范围"><SelectValue /></SelectTrigger><SelectContent><SelectItem value="1">最近1小时</SelectItem><SelectItem value="24">最近24小时</SelectItem><SelectItem value="168">最近7天</SelectItem><SelectItem value="720">最近30天</SelectItem></SelectContent></Select>
      <Select value={action} onValueChange={v => { setAction(v as Action); setPage(1) }}><SelectTrigger className="w-44" aria-label="筛查处理动作"><SelectValue /></SelectTrigger><SelectContent>{Object.entries(labels).map(([v, label]) => <SelectItem key={v} value={v}>{label}</SelectItem>)}</SelectContent></Select>
      <Button variant="outline" onClick={() => setRefresh(Date.now())}>刷新</Button>
    </div>
    {summary.isError && <p role="alert">汇总加载失败，请刷新重试。</p>}
    <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">{summary.data?.map(({ key, count }) => <div key={key} className="rounded-lg border p-4"><div className="text-sm text-muted-foreground">{labels[key]}</div><div className="mt-2 text-2xl font-semibold">{count.toLocaleString()}</div></div>)}</div>
    {records.isPending && <p>正在加载记录…</p>}
    {records.isError && <p role="alert">记录加载失败，请刷新重试。</p>}
    {records.data?.records.length === 0 && <p className="rounded-lg border p-6 text-sm text-muted-foreground">当前筛选范围没有筛查命中记录。</p>}
    <div className="space-y-3">{records.data?.records.map(record => {
      const screening = metadata(record)
      return <article key={record.id} className="min-w-0 space-y-3 rounded-lg border p-4">
        <div className="flex flex-wrap gap-x-4 gap-y-1 text-sm"><strong>{screening ? labels[screening.action] : '筛查命中'}</strong><span>{new Date(record.createdAt).toLocaleString()}</span><span>{record.endpoint}</span><span>{record.model}</span><span>结果：{record.status}</span>{record.externalPoolName && <span>外部池：{record.externalPoolName}</span>}</div>
        <div className="break-all font-mono text-xs text-muted-foreground">{record.id} · Key {record.requestApiKeyId ?? '未归属'} · {record.stream ? '流式' : '非流式'}</div>
        {screening?.evaluationFailed && <p className="text-sm text-destructive">规则检测失败，请检查规则配置；该请求已拒绝。</p>}
        {(record.errorMessage || record.errorType) && <p className="break-words text-sm text-destructive">{record.errorType ?? '处理失败'}：{record.errorMessage ?? '请在用量详情查看诊断'}</p>}
        {screening?.hits?.map(hit => <div key={hit.rule} className="min-w-0 rounded-md bg-muted/50 p-3 text-sm"><div className="break-words font-medium">{hit.name} · {hit.category} · {hit.source} · 命中{hit.count}次</div><div className="mt-1 break-words text-xs">关键词：{hit.matchedKeywords?.join('、') || '重复或结构特征'}</div>{hit.context && <pre className="mt-2 whitespace-pre-wrap break-words text-xs leading-5">{hit.context}</pre>}</div>)}
        {screening?.truncated && <p className="text-xs text-muted-foreground">共命中{screening.matchedRules}条规则，明细已按保存上限截取。</p>}
      </article>
    })}</div>
    <div className="flex items-center gap-3"><Button variant="outline" disabled={page <= 1 || records.isFetching} onClick={() => setPage(v => v - 1)}>上一页</Button><span className="text-sm">第{page}页</span><Button variant="outline" disabled={!records.data?.hasNext || records.isFetching} onClick={() => setPage(v => v + 1)}>下一页</Button></div>
  </div>
}
