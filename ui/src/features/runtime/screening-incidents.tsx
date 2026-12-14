import { useEffect, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import {
  AlertTriangle, ArrowRight, CheckCircle2, ChevronRight, Clock3, Cloud, FileSearch,
  ListFilter, LockKeyhole, RefreshCw, Search, ShieldCheck, SlidersHorizontal, X,
} from 'lucide-react'
import { api } from '@/api/http'
import { Badge, Button, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui'
import { Pagination } from '@/components/patterns'
import { cn } from '@/lib/utils'
import {
  actionLabel, actions, defaultFilters, factsFor, fields, hints, incidentQuery, incidentTitle,
  kinds, reasonLabel, reviewFilters, sides, signals, timestamp, verdicts, type Filters, type Incident, type IncidentResponse,
} from '@/lib/screening-review'
import { IncidentSheet } from './screening-incident-sheet'

const timeOptions = { '1': '近 1 小时', '24': '近 24 小时', '168': '近 7 天', '720': '近 30 天', '': '全部时间' }
const reviewOptions = { '': '全部状态', pending: '待人工复核', reviewed: '已复核', blocked: '会话封禁中', confirm: '确认风险', false_positive: '误报', uncertain: '待查证' }
const sourceTone = { session: 'warning', local: 'primary', third_party: 'info', upstream: 'warning', error: 'error' } as const

export function FilterSelect({ label, value, options, onChange, className }: {
  label: string; value: string; options: Record<string, string>; onChange: (next: string) => void; className?: string
}) {
  return <Select value={value || '_all'} onValueChange={next => onChange(next === '_all' ? '' : next)}>
    <SelectTrigger aria-label={label} className={cn('w-full min-w-0', className)}><SelectValue /></SelectTrigger>
    <SelectContent>{Object.entries(options).map(([key, name]) =>
      <SelectItem key={key} value={key || '_all'}>{name}</SelectItem>)}</SelectContent>
  </Select>
}

function IncidentRow({ row, open, filter }: { row: Incident; open: (tab: string) => void; filter: (word: string) => void }) {
  const facts = factsFor(row)
  const hit = facts.hits?.[0]
  const words = hit?.matchedKeywords ?? row.data.matchedErrorMarkers ?? []
  const account = row.data.externalPoolName || row.credentialName || row.data.credentialLabel ||
    (row.credentialId ? '账号 #' + row.credentialId : row.side ? sides[row.side] : '准入阶段')
  const explanation = reasonLabel(row.data.reason) || hit?.context || (row.kind === 'upstream' && !words.length && row.data.stopReason)
  return <article className="grid min-w-0 gap-3 border-t border-border/60 px-4 py-4 first:border-t-0 hover:bg-muted/30 md:grid-cols-[minmax(0,1.65fr)_minmax(0,1fr)_8rem] xl:grid-cols-[minmax(0,1.65fr)_minmax(0,1fr)_8rem_8rem] md:items-center">
    <div className="min-w-0 space-y-2">
      <div className="flex flex-wrap items-center gap-2">
        <Badge tone={sourceTone[row.kind]}>{kinds[row.kind]}</Badge>
        <time className="text-xs tabular-nums text-muted-foreground">{timestamp(row.createdAt)}</time>
        {row.sessionBlocked && <Badge tone="error"><LockKeyhole className="size-3" />封禁中</Badge>}
      </div>
      <button type="button" onClick={() => open('evidence')} className="block max-w-full break-all text-left text-sm font-semibold hover:underline">
        {incidentTitle(row)}{(facts.matchedRules ?? 0) > 1 && <span className="ml-1 text-xs font-normal text-muted-foreground">等 {facts.matchedRules} 条</span>}
      </button>
      {words.length > 0 && <div className="flex flex-wrap items-center gap-1.5">
        {words.slice(0, 4).map((word, i) => <button type="button" key={word + i} title={'按此命中词搜索 · ' + word}
          onClick={() => filter(word)}
          className="max-w-44 truncate rounded bg-primary/10 px-1.5 py-0.5 text-xs font-medium text-primary hover:bg-primary/20">{word}</button>)}
        {words.length > 4 && <span className="text-xs text-muted-foreground">+{words.length - 4}</span>}
      </div>}
      {explanation && <p className="line-clamp-2 break-all text-xs leading-5 text-muted-foreground">{explanation}</p>}
    </div>
    <div className="min-w-0 space-y-1 text-xs">
      <p className="truncate font-medium" title={account}>{account}</p>
      <p className="truncate text-muted-foreground" title={row.data.endpoint}>{[row.data.model, row.data.endpoint].filter(Boolean).join(' · ') || '未记录路由'}</p>
      <button type="button" onClick={() => filter(row.requestId)} title={'查看同一请求 · ' + row.requestId}
        className="block max-w-full truncate font-mono text-muted-foreground hover:text-primary">{row.requestId}</button>
    </div>
    <div className="flex flex-wrap items-center gap-2 text-xs md:items-start xl:flex-col">
      <span className="font-medium">{actionLabel(row)}</span>
      <span className={cn('flex items-center gap-1', row.verdict ? 'text-success' : 'text-muted-foreground')}>
        {row.verdict ? <CheckCircle2 className="size-3.5" /> : <Clock3 className="size-3.5" />}
        {row.verdict ? verdicts[row.verdict] || row.verdict : '待人工复核'}
      </span>
    </div>
    <div className="flex items-center gap-1 md:col-span-3 md:justify-end xl:col-auto">
      <Button size="sm" variant="ghost" onClick={() => open('raw')}>原文</Button>
      <Button size="sm" variant="outline" onClick={() => open('evidence')}>审查<ChevronRight /></Button>
    </div>
  </article>
}

export function ScreeningIncidents() {
  const [filters, setFilters] = useState<Filters>(defaultFilters)
  const [draft, setDraft] = useState('')
  const [sessionOf, setSessionOf] = useState<string>()
  const [field, setField] = useState('all')
  const [page, setPage] = useState(1)
  const [limit, setLimit] = useState(20)
  const [until, setUntil] = useState(() => Date.now())
  const [selected, setSelected] = useState<{ row: Incident; tab: string }>()
  const client = useQueryClient()
  const params = { ...incidentQuery(filters, until, page, limit), sessionOf }
  const records = useQuery({
    queryKey: ['screening-incidents', params],
    queryFn: async ({ signal }) => (await api.post<IncidentResponse>('/screening/incidents/search', params, { signal })).data,
    retry: false, refetchOnWindowFocus: false, gcTime: 0,
  })
  const pageCount = Math.ceil((records.data?.total ?? 0) / limit)
  useEffect(() => {
    if (records.data && page > Math.max(1, pageCount)) setPage(Math.max(1, pageCount))
  }, [page, pageCount, records.data])
  const update = (patch: Partial<Filters>) => {
    setFilters(current => reviewFilters(current, patch))
    setPage(1)
    if (patch.hours !== undefined) setUntil(Date.now())
  }
  const clear = () => { setSessionOf(undefined); setDraft(''); setField('all'); update(defaultFilters) }
  const lookup = (keyword: string) => {
    setSessionOf(undefined)
    setDraft(keyword)
    setField('all')
    update({ ...defaultFilters, hours: filters.hours, field: 'all', keyword })
  }
  const stats = records.data?.summary
  const shortcuts = [
    { label: '全部记录', count: stats?.total, icon: FileSearch, active: !filters.kind && !filters.review, patch: { kind: '', review: '' } },
    { label: '待人工复核', count: stats?.pending, icon: Clock3, active: filters.review === 'pending' && !filters.kind, patch: { kind: '', review: 'pending' } },
    { label: '本地命中', count: stats?.local, icon: ShieldCheck, active: filters.kind === 'local', patch: { kind: 'local', review: '' } },
    { label: '第三方命中', count: stats?.thirdParty, icon: Cloud, active: filters.kind === 'third_party', patch: { kind: 'third_party', review: '' } },
    { label: '上游信号', count: stats?.upstream, icon: AlertTriangle, active: filters.kind === 'upstream', patch: { kind: 'upstream', review: '' } },
    { label: '封控复用', count: stats?.session, icon: LockKeyhole, active: filters.kind === 'session', patch: { kind: 'session', review: '' } },
    { label: '审核异常', count: stats?.errors, icon: AlertTriangle, active: filters.kind === 'error', patch: { kind: 'error', review: '' } },
  ]
  return <div className="min-w-0 space-y-4">
    <div className="grid grid-cols-3 gap-2 sm:grid-cols-4 xl:grid-cols-7">
      {shortcuts.map(({ label, count, icon: Icon, active, patch }) =>
        <button type="button" key={label} aria-pressed={active} onClick={() => update(patch)}
          className={cn('min-w-0 rounded-xl border bg-card p-2 text-left shadow-sm transition-colors hover:border-primary/60 sm:p-4', active && 'border-primary/60 bg-primary/5')}>
          <span className="flex items-center justify-between gap-1 text-xs text-muted-foreground">{label}
            <Icon className={cn('hidden size-4 shrink-0 sm:block', active && 'text-primary', patch.kind === 'upstream' && 'text-warning', patch.kind === 'error' && !!count && 'text-destructive')} /></span>
          <span className="mt-1 block truncate text-lg font-semibold tabular-nums sm:mt-2 sm:text-2xl">{count?.toLocaleString() ?? '—'}</span>
        </button>)}
    </div>
    <section className="min-w-0 rounded-xl border bg-card p-4 shadow-sm" aria-label="审查筛选">
      {sessionOf && <Button className="mb-3" size="xs" variant="secondary" onClick={() => { setSessionOf(undefined); setPage(1) }}>仅查看同一 Key 下的此会话<X /></Button>}
      <form onSubmit={e => { e.preventDefault(); update({ keyword: draft.trim(), field }) }} className="flex flex-wrap gap-2">
        <FilterSelect label="搜索范围" value={field} options={fields} onChange={setField} className="w-full sm:w-36" />
        <div className="relative min-w-0 flex-1">
          <Search className="pointer-events-none absolute left-3 top-2.5 size-4 text-muted-foreground" />
          <Input aria-label="搜索筛查记录" className="pl-9 pr-8" placeholder={hints[field]} maxLength={200} value={draft} onChange={e => setDraft(e.target.value)} />
          {(draft || filters.keyword) && <button type="button" aria-label="清除搜索词" className="absolute right-2 top-2.5 text-muted-foreground" onClick={() => { setDraft(''); update({ keyword: '' }) }}><X className="size-4" /></button>}
        </div>
        <Button type="submit">搜索</Button>
      </form>
      <div className="mt-3 grid grid-cols-2 gap-2 sm:grid-cols-3 xl:grid-cols-6">
        <FilterSelect label="时间范围" value={filters.hours} options={timeOptions} onChange={hours => update({ hours })} />
        <FilterSelect label="事件来源" value={filters.kind} options={{ '': '全部来源', ...kinds }} onChange={kind => update({ kind })} />
        <FilterSelect label="账号范围" value={filters.side} options={{ '': '全部账号池', ...sides }} onChange={side => update({ side })} />
        <FilterSelect label="上游信号" value={filters.signal} options={{ '': '全部信号', ...signals }} onChange={signal => update({ signal })} />
        <FilterSelect label="处理动作" value={filters.action} options={{ '': '全部动作', ...actions }} onChange={action => update({ action })} />
        <FilterSelect label="复核状态" value={filters.review} options={reviewOptions} onChange={review => update({ review })} />
      </div>
      <div className="mt-3 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
        <span className="flex min-w-0 items-center gap-1.5"><ListFilter className="size-3.5 shrink-0" />
          {filters.keyword ? <span className="max-w-sm truncate">{fields[filters.field]} · {filters.field === 'raw' ? '已按原文筛选' : filters.keyword}</span> : '综合搜索不查原文和复核意见，可单独选择。'}
        </span>
        <div className="flex items-center gap-1">
          <Button variant="ghost" size="xs" onClick={clear}>重置筛选</Button>
          <Button variant="outline" size="xs" disabled={records.isFetching} onClick={() => { setUntil(Date.now()); setPage(1) }}><RefreshCw className={cn(records.isFetching && 'animate-spin')} />刷新</Button>
        </div>
      </div>
    </section>
    <section className="min-w-0 overflow-hidden rounded-xl border bg-card shadow-sm" aria-label="审查记录列表" aria-busy={records.isFetching}>
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-muted/30 px-4 py-3">
        <div className="flex items-center gap-2 text-sm font-medium">审查记录 <Badge>{records.data?.total.toLocaleString() ?? '—'} 条</Badge>
        </div>
        <Link to="/runtime?section=screening" className="inline-flex items-center gap-1 text-xs text-primary hover:underline"><SlidersHorizontal className="size-3.5" />筛查设置<ArrowRight className="size-3.5" /></Link>
      </div>
      {records.isPending ? <p role="status" className="p-10 text-center text-sm text-muted-foreground">正在读取审查记录…</p>
        : records.isError ? <div role="alert" className="space-y-3 p-8 text-center text-sm"><p>读取失败，请缩短时间范围后重试。</p><Button variant="outline" onClick={() => records.refetch()}>重试</Button></div>
        : !records.data.items.length ? <div className="flex flex-col items-center gap-3 px-4 py-12 text-center">
          <FileSearch className="size-8 text-muted-foreground" /><strong className="text-sm">没有符合条件的记录</strong>
          <p className="text-xs leading-5 text-muted-foreground">可以扩大时间范围，或在「历史用量」中查找仅保留摘要的旧记录。</p>
          <Button size="sm" variant="outline" onClick={clear}>清除筛选</Button>
        </div> : <>
          <div className="divide-y-0">{records.data.items.map(row =>
            <IncidentRow key={row.id} row={row} open={tab => setSelected({ row, tab })} filter={lookup} />)}</div>
          <Pagination className="border-t p-4" page={page} total={records.data.total} pageCount={pageCount}
            pageSize={limit} pageSizeOptions={[10, 20, 50, 100]} pending={records.isFetching} onPageChange={setPage}
            onPageSizeChange={size => { setLimit(size); setPage(1) }} />
        </>}
    </section>
    {selected && <IncidentSheet key={selected.row.id} row={selected.row} initialTab={selected.tab}
      onTrace={(keyword, field, session) => {
        setSessionOf(session)
        setSelected(undefined)
        setDraft(keyword)
        setField(field)
        update({ ...defaultFilters, hours: '', field, keyword })
      }}
      rawSearch={filters.field === 'raw' ? filters.keyword : ''}
      onClose={() => setSelected(undefined)} onChange={() => client.invalidateQueries({ queryKey: ['screening-incidents'] })} />}
  </div>
}
