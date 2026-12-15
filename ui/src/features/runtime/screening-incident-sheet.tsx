import { useEffect, useMemo, useRef, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import { Check, ChevronDown, ChevronUp, Copy, FileText, LockKeyholeOpen, Pause, Plus, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { api } from '@/api/http'
import { useConfirm } from '@/components/patterns'
import {
  Badge, Button, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue,
  Sheet, SheetBody, SheetContent, SheetDescription, SheetHeader, SheetTitle,
  Tabs, TabsContent, TabsList, TabsTrigger, Textarea,
} from '@/components/ui'
import { useRuntimeConfig } from '@/hooks/use-credentials'
import {
  actions, bodyMatches, displayBody, factsFor, incidentTitle, kinds, reasonLabel, signalLabels, sources, timestamp, verdicts,
  failureActions, historyReviewLabel, identityLabels, type Incident, type IncidentDetail, type Hit, type ModerationTrace, type Screening,
} from '@/lib/screening-review'
import { extractErrorMessage } from '@/lib/utils'
import type { ScreeningRule } from '@/types/api'

function messageFor(error: unknown) {
  const message = (error as { response?: { data?: { error?: unknown } } })?.response?.data?.error
  return typeof message === 'string' ? message : extractErrorMessage(error)
}

function RawRequest({ raw, words, search, onObserve }: {
  raw: string; words: string[]; search: string; onObserve?: (text: string) => void
}) {
  const [selection, setSelection] = useState('')
  const [formatted, setFormatted] = useState(!search && raw.length < 1024 * 1024)
  const [find, setFind] = useState(search)
  const [index, setIndex] = useState(0)
  const active = useRef<HTMLElement>(null)
  const content = useMemo(() => formatted ? displayBody(raw) : raw, [raw, formatted])
  const { parts, matches } = useMemo(() => bodyMatches(content, find), [content, find])
  const visible = (parts.length - 1) / 2
  const locate = (term: string) => { setFind(term); setIndex(0) }
  const jump = (delta: number) => {
    if (visible) setIndex(i => (i + delta + visible) % visible)
  }
  useEffect(() => {
    const mark = active.current
    const box = mark?.parentElement
    if (!mark || !box) return
    box.scrollTop += mark.getBoundingClientRect().top - box.getBoundingClientRect().top - (box.clientHeight - mark.offsetHeight) / 2
  }, [index, parts])
  return <div className="min-w-0 space-y-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <span className="flex items-center gap-2 text-sm font-medium"><FileText className="size-4" />请求原文</span>
      <div className="flex gap-1">
        <Button variant="ghost" size="xs" onClick={() => { setFormatted(v => !v); setIndex(0) }}>{formatted ? '查看原始文本' : '格式化 JSON'}</Button>
        <Button variant="outline" size="xs" onClick={async () => {
          try { await navigator.clipboard.writeText(raw); toast.success('已复制原始请求') }
          catch { toast.error('剪贴板不可用，请手动选择文本') }
        }}><Copy />复制原文</Button>
      </div>
    </div>
    <div className="flex items-center gap-2">
      <Input type="search" aria-label="在原文中查找" className="min-w-0" value={find} onChange={e => locate(e.target.value)}
        onKeyDown={e => { if (e.key === 'Enter' && !e.nativeEvent.isComposing) { e.preventDefault(); jump(e.shiftKey ? -1 : 1) } }}
        maxLength={200} placeholder="在原文中查找" />
      {find && <span aria-live="polite" className="shrink-0 text-xs tabular-nums text-muted-foreground">{matches > 1 && (index + 1) + ' / '}{matches} 处</span>}
      {visible > 1 && <div className="flex shrink-0 gap-1">
        <Button size="icon-xs" variant="outline" aria-label="上一处匹配" title="上一处 (Shift + Enter)" onClick={() => jump(-1)}><ChevronUp /></Button>
        <Button size="icon-xs" variant="outline" aria-label="下一处匹配" title="下一处 (Enter)" onClick={() => jump(1)}><ChevronDown /></Button>
      </div>}
    </div>
    {!!words.length && <div className="flex flex-wrap gap-2">{words.map(word =>
      <Button key={word} size="xs" className="max-w-full" variant="secondary" onClick={() => locate(word)}><span className="truncate">{word}</span></Button>)}</div>}
    {matches > visible && <p className="text-xs text-muted-foreground">仅高亮和定位前 {visible} 处，可缩小搜索范围。</p>}
    {onObserve && <div className="flex flex-wrap items-center justify-between gap-2">
      <span className="text-xs text-muted-foreground">选中原文中的关键词可添加观察规则，最多 120 字。</span>
      <Button size="xs" variant="outline" disabled={!selection || selection.length > 120} onClick={() => onObserve(selection)}>用选中内容添加观察</Button>
    </div>}
    <pre onMouseUp={() => setSelection(window.getSelection()?.toString().trim() ?? '')}
      onTouchEnd={() => setSelection(window.getSelection()?.toString().trim() ?? '')}
      className="max-h-[60vh] overflow-auto whitespace-pre-wrap break-all rounded-lg border bg-muted/40 p-3 font-mono text-xs leading-6">
      {parts.map((part, i) => i % 2 ? <mark key={i} ref={i === index * 2 + 1 ? active : undefined}
        aria-current={i === index * 2 + 1 || undefined} className="rounded bg-amber-200 text-slate-950 aria-current:bg-amber-400 aria-current:ring-1 aria-current:ring-amber-600">{part}</mark> : part)}
    </pre>
  </div>
}

function RuleHit({ hit, rule, busy, change }: {
  hit: Hit; rule?: ScreeningRule; busy: boolean; change: (operation: 'remove' | 'disable', expected: ScreeningRule) => void
}) {
  const local = hit.source !== 'third_party' && hit.rule !== 'builtin-reasoning-guard'
  return <div className="min-w-0 space-y-2 rounded-lg border bg-card p-3">
    <div className="flex flex-wrap items-center gap-2">
      <strong className="break-all text-sm">{hit.name || hit.rule}</strong>
      {hit.action && <Badge tone={hit.action === 'observe' ? 'info' : 'warning'}>{actions[hit.action] || hit.action}</Badge>}
      {!!hit.count && <span className="text-xs text-muted-foreground">命中 {hit.count} 次</span>}
    </div>
    <div className="break-all text-xs leading-5 text-muted-foreground">
      {[hit.rule, hit.category, sources[hit.source ?? ''] ?? hit.source, hit.matchKind === 'regex' ? '正则' : hit.matchKind === 'repeated_request' ? '重复检测' : ''].filter(Boolean).join(' · ')}
    </div>
    {!!hit.matchedKeywords?.length && <div className="flex flex-wrap gap-1.5">{hit.matchedKeywords.map((word, index) =>
      <span key={index} className="break-all rounded bg-primary/10 px-2 py-1 text-xs font-medium text-primary">{word}</span>)}</div>}
    {hit.context && <blockquote className="whitespace-pre-wrap break-all rounded-md bg-muted/60 p-3 text-xs leading-5">{hit.context}</blockquote>}
    {!!hit.userCondition && <p className="break-all text-xs leading-5 text-muted-foreground">用户前置条件 · {hit.userCondition.context || hit.userCondition.matchedKeywords?.join('、')}</p>}
    {hit.requiredSequence != null && <details><summary className="cursor-pointer text-xs font-medium">有序证据</summary>
      <pre className="mt-2 whitespace-pre-wrap break-all text-xs">{JSON.stringify(hit.requiredSequence, null, 2)}</pre></details>}
    {local && (rule && rule.name === hit.name ? <div className="flex flex-wrap items-center gap-2 pt-1">
      <Link className="mr-auto text-xs font-medium text-primary hover:underline" to={'/request-screening?panel=rules&rule=' + encodeURIComponent(rule.id)}>编辑规则</Link>
      <Button size="xs" variant="outline" disabled={busy || rule.action === 'off'} onClick={() => change('disable', rule)}><Pause />{rule.action === 'off' ? '已停用' : '停用'}</Button>
      <Button size="xs" variant="outline" className="text-destructive" disabled={busy} onClick={() => change('remove', rule)}><Trash2 />移除规则</Button>
    </div> : <p className="text-xs text-muted-foreground">当前配置未找到同名同 ID 规则，保留历史证据。</p>)}
    {!local && <Link to="/request-screening" className="inline-block text-xs text-primary hover:underline">查看筛查设置</Link>}
  </div>
}

const outcomes: Record<string, string> = {
  passed: '通过', blocked: '拦截', observed: '仅记录', skipped: '跳过', failed: '审核异常', allowed: '故障放行',
}

const modes: Record<string, string> = { failover: '顺序主备', weighted: '权重分流', parallel: '并行全检' }
const qwenVerdicts = { safe: 'Safe · 安全', controversial: 'Controversial · 有争议', unsafe: 'Unsafe · 不安全' }

function legacyModerationLabel(facts: Screening) {
  const trace = facts.thirdPartyModeration
  if (facts.evaluationFailed) return '审核异常'
  if (trace?.status) return outcomes[trace.status] || trace.status
  if (trace?.flagged) return '审核命中'
  return trace?.reviewSuggested ? '供应商建议复核' : '审核通过'
}

function ChannelTrace({ channels, status: finalStatus }: { channels: ModerationTrace[]; status?: string }) {
  return <section className="divide-y rounded-lg border">
    <div className="flex items-center justify-between gap-2 px-3 py-2 text-sm">
      <strong>模型审核过程{finalStatus && ' · ' + (outcomes[finalStatus] || finalStatus)}</strong>
      <Link className="text-xs text-primary hover:underline" to="/request-screening?panel=moderation">审核阶段</Link>
    </div>
    {channels.map(channel => {
      const { status, channelName, provider, model, reason, scope, scores, categories } = channel
      const history = historyReviewLabel(channel.historyReview)
      const tone = status === 'failed' ? 'error' : status === 'blocked' ? 'warning' : status === 'passed' ? 'success' : 'neutral'
      return <div key={channel.channelId} className="space-y-1 break-all p-3 text-xs leading-5">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-muted-foreground">阶段 {channel.stage}{channel.mode && ' · ' + (modes[channel.mode] || channel.mode)}</span>
          <strong className="mr-auto">{channelName || provider}</strong>
          {channel.forcedByFailure && status !== 'skipped' && <Badge tone="info">前序故障接手</Badge>}
          {channel.forcedByVerdict && status !== 'skipped' && <Badge tone="info">前序判定要求复核</Badge>}
          <Badge tone={tone}>{outcomes[status] || status}</Badge>
        </div>
        <p className="text-muted-foreground">{[provider, model, scope?.map(key => sources[key] || key).join('、')].filter(Boolean).join(' · ')}</p>
        {channel.qwenVerdict && <p>模型判定 · {qwenVerdicts[channel.qwenVerdict]}{channel.qwenAction === 'force_review' && ' · 要求强制复核'}</p>}
        {history && <p>{history}</p>}
        {reason && <p>{reason}</p>}
        {channel.failureAction && <p className="font-medium">故障处理 · {failureActions[channel.failureAction] ?? channel.failureAction}</p>}
        {!!categories?.length && <p>分类 · {categories.join('、')}</p>}
        {scores && Object.keys(scores).length > 0 && <details>
          <summary className="cursor-pointer text-primary">{provider === 'qwen3guard' ? '查看旧版等级映射' : '查看分类分数'}</summary>
          {Object.entries(scores).sort((a,b) => b[1] - a[1]).map(([name, score]) =>
            <p className="flex justify-between gap-3" key={name}><span>{name}</span><span>{(score * 100).toFixed(1)}%</span></p>)}
        </details>}
      </div>
    })}
  </section>
}

export function IncidentSheet({ row, initialTab, rawSearch, onTrace, onClose, onChange }: {
  onTrace: (keyword: string, field: string, session?: string) => void
  row: Incident; initialTab: string; rawSearch: string; onClose: () => void; onChange: () => void
}) {
  const [tab, setTab] = useState(initialTab)
  const [note, setNote] = useState('')
  const [keyword, setKeyword] = useState('')
  const [verdict, setVerdict] = useState('uncertain')
  const [busy, setBusy] = useState(false)
  const confirm = useConfirm()
  const client = useQueryClient()
  const runtime = useRuntimeConfig()
  const path = '/screening/incidents/' + encodeURIComponent(row.id)
  const detail = useQuery({
    queryKey: ['screening-detail', row.id],
    queryFn: async ({ signal }) => (await api.get<IncidentDetail>(path, { signal })).data,
    retry: false, gcTime: 0, refetchOnWindowFocus: false,
  })
  const current = detail.data
  const data = current?.data ?? row.data
  const facts = factsFor(current ?? row)
  const third = facts.thirdPartyModeration
  const refusal = data.upstreamRefusal?.stopDetails?.refusal
  const words = [...new Set(facts.hits?.filter(hit => hit.source !== 'third_party').flatMap(hit => hit.matchedKeywords ?? []) ?? [])]
  const update = async (url: string, body: unknown, message: string, rule = false) => {
    if (busy) return
    setBusy(true)
    try {
      const { data } = await api.post<{ released?: boolean }>(url, body)
      if (data.released === false) toast.info('当前封禁已变更，已重新读取会话状态')
      else toast.success(message)
      if (rule) {
        setKeyword('')
        await client.invalidateQueries({ queryKey: ['runtime-config'] })
      } else {
        await detail.refetch()
        setNote('')
        setVerdict('uncertain')
      }
      onChange()
    } catch (e) {
      toast.error(messageFor(e))
      if (rule) await runtime.refetch()
    } finally { setBusy(false) }
  }
  const changeRule = async (operation: 'remove' | 'disable', expected: ScreeningRule) => {
    const label = operation === 'remove' ? '移除' : '停用'
    if (await confirm({ title: label + '规则「' + expected.name + '」', message: '此改动会立即对新请求生效。历史命中和会话封禁会保留。', confirmText: '确认' + label, tone: 'danger' })) {
      await update(path + '/rule', { operation, expected }, '已' + label + '规则', true)
    }
  }
  const release = async () => {
    if (!note.trim() || !current?.blockIncidentId || !current.sessionBlocked) return
    if (await confirm({ title: '解除当前会话封禁', message: '将按填写的理由解除该请求 Key 下的会话封禁。此操作会留下解封记录。', tone: 'danger', confirmText: '确认解封' })) {
      await update('/screening/incidents/' + encodeURIComponent(current.blockIncidentId) + '/release', { note: note.trim() }, '已解除会话封禁')
    }
  }
  const addRule = async () => {
    if (!keyword.trim()) return
    if (await confirm({ title: '添加观察规则', message: '在当前用户文本中匹配「' + keyword.trim() + '」，沿用全局账号池范围，仅记录命中。', confirmText: '添加并保存' })) {
      await update(path + '/rule', { operation: 'observe', keyword: keyword.trim() }, '已保存观察规则，可在筛查设置中编辑', true)
    }
  }
  return <Sheet open onOpenChange={open => { if (!open && !busy) onClose() }}>
    <SheetContent width="sm:max-w-2xl">
      <SheetHeader>
        <SheetTitle className="break-all">{incidentTitle(row)}</SheetTitle>
        <SheetDescription>{kinds[row.kind]} · {timestamp(row.createdAt)} · {current?.sessionBlocked ? '会话封禁中' : '审查详情'}</SheetDescription>
      </SheetHeader>
      <SheetBody className="min-w-0">
        {detail.isPending ? <p role="status" className="text-sm">加载证据中…</p>
          : !current ? <div role="alert" className="space-y-3"><p>无法读取记录详情。</p><Button onClick={() => detail.refetch()}>重试</Button></div>
          : <Tabs value={tab} onValueChange={setTab}>
            <TabsList className="grid w-full grid-cols-3">
              <TabsTrigger value="evidence">{row.kind === 'error' ? '审核过程' : '命中证据'}</TabsTrigger>
              <TabsTrigger value="raw">请求原文</TabsTrigger>
              <TabsTrigger value="review">复核 ({current.reviews.length})</TabsTrigger>
            </TabsList>
            <TabsContent value="evidence" className="mt-4 space-y-4">
              {row.kind === 'upstream' && <div className="space-y-2 rounded-lg border border-warning/30 bg-warning/5 p-4">
                <div className="flex flex-wrap gap-2">{signalLabels(row).map(label => <Badge key={label} tone="warning">{label}</Badge>)}</div>
                <p className="break-all text-sm leading-6">{refusal?.explanation || reasonLabel(data.reason) || data.riskError?.message || data.upstreamRefusal?.stopReason}</p>
                {!!data.matchedErrorMarkers?.length && <p className="break-all text-xs">上游标记 · {data.matchedErrorMarkers.join('、')}</p>}
                <p className="text-xs leading-5 text-muted-foreground">{row.signals.includes('model_access_restricted') ? '模型权限信号需核对账号状态。' : '此信号用于排查疑似漏检。空回也可能由上游异常引起，请结合原文复核。'}</p>
              </div>}
              {facts.evaluationFailed && <div role="alert" className="rounded-lg border border-destructive/30 bg-destructive/5 p-3 text-sm text-destructive">审核未完成 · {facts.moderationProvider} {facts.evaluationError}</div>}
              {data.sessionIdentityStatus && <div className="space-y-2 rounded-lg border p-3 text-xs">
                <p className="font-medium">会话识别 · {identityLabels[data.sessionIdentityStatus] || data.sessionIdentityStatus}</p>
                {row.kind === 'session' && <p className="text-muted-foreground">已沿用首次封控标记，本次跳过本地规则和模型审核。</p>}
                <div className="flex flex-wrap gap-2">
                  {facts.incidentId && facts.incidentId !== row.id && <Button size="xs" variant="outline" onClick={() => onTrace(facts.incidentId!, 'identity')}>定位首次封控</Button>}
                  {row.conversationId && <Button size="xs" variant="outline" onClick={() => onTrace('', 'all', row.id)}>查看同一会话</Button>}
                  {data.downstreamUserHash && <Button size="xs" variant="outline" onClick={() => onTrace(data.downstreamUserHash!, 'identity')}>查看同一下游用户</Button>}
                </div>
              </div>}
              {!!third?.channels?.length && <ChannelTrace channels={third.channels} status={third.status} />}
              {third && !third.channels?.length && <div className="space-y-2 rounded-lg border bg-muted/25 p-3">
                <strong className="break-all text-sm">{third.provider} · {third.model}</strong>
                <p className="text-xs text-muted-foreground">{legacyModerationLabel(facts)}</p>
                {!!third.categories?.length && <p className="break-all text-xs">审核分类 · {third.categories.join('、')}</p>}
                {Object.entries(third.scores ?? {}).sort((a, b) => b[1] - a[1]).slice(0, 6).map(([name, score]) =>
                  <div key={name} className="grid grid-cols-[minmax(0,1fr)_30%_3.5rem] items-center gap-2 text-xs">
                    <span className="truncate" title={name}>{name}</span>
                    <div className="h-1.5 overflow-hidden rounded-full bg-muted"><div className="h-full bg-primary" style={{ width: score * 100 + '%' }} /></div>
                    <span className="text-right tabular-nums">{(score * 100).toFixed(1)}%</span>
                  </div>)}
              </div>}
              {facts.hits?.filter(hit => hit.source !== 'third_party' || !third?.channels?.length).map((hit, i) => <RuleHit key={hit.rule + i} hit={hit} busy={busy || runtime.isFetching} change={changeRule}
                rule={runtime.data?.requestScreening?.rules.find(rule => rule.id === hit.rule)} />)}
              {facts.truncated && <p className="text-xs text-muted-foreground">共命中 {facts.matchedRules} 条规则，已按存储上限截取明细。</p>}
              {row.kind !== 'error' && <div className="space-y-2 rounded-lg border border-dashed p-3">
                <p className="text-sm font-medium">从这次请求添加观察规则</p>
                <div className="flex gap-2">
                  <Input disabled={busy} aria-label="观察关键词" placeholder="手动填写有区分度的关键词" value={keyword} onChange={e => setKeyword(e.target.value)} maxLength={120} />
                  <Button variant="outline" onClick={addRule} disabled={busy || !keyword.trim()}><Plus />添加观察</Button>
                </div>
                <p className="text-xs leading-5 text-muted-foreground">只匹配当前用户文本。观察规则不拦截请求，也不解除已有封禁。</p>
              </div>}
              <dl className="grid grid-cols-[5rem_minmax(0,1fr)] gap-x-3 gap-y-2 text-xs leading-5">
                {Object.entries({
                  '请求 ID': row.requestId, '会话 ID': row.conversationId, '请求 Key': [data.requestKeyName, row.requestKeyId].filter(Boolean).join(' · '),
                  '路由': data.endpoint, '模型': data.model, '响应方式': data.stream == null ? '' : data.stream ? '流式' : '非流式',
                  '来源账号': [row.credentialId && '#' + row.credentialId, row.credentialName || data.credentialLabel].filter(Boolean).join(' · '),
                  '外部池': data.externalPoolName || data.externalPoolId, '账号标签': current.accountTags?.join('、'),
                  '账号状态': current.accountDisabled == null ? '' : current.accountDisabled ? '已停用' : '启用中',
                }).filter(([, v]) => !!v).map(([label, v]) => <div key={label} className="contents"><dt className="text-muted-foreground">{label}</dt><dd className="break-all">{v}</dd></div>)}
              </dl>
              <details><summary className="cursor-pointer text-xs text-muted-foreground">完整事件元数据</summary>
                <pre className="mt-2 whitespace-pre-wrap break-all rounded-lg bg-muted/40 p-3 text-xs leading-5">{JSON.stringify(data, null, 2)}</pre></details>
              <Button className="w-full" onClick={() => setTab('review')}>填写复核意见</Button>
            </TabsContent>
            <TabsContent value="raw" className="mt-4"><RawRequest raw={current.rawBody} words={words} search={rawSearch}
              onObserve={row.kind === 'error' ? undefined : text => {
                setKeyword(text)
                setTab('evidence')
                requestAnimationFrame(() => document.querySelector<HTMLInputElement>('[aria-label="观察关键词"]')?.focus())
              }} /></TabsContent>
            <TabsContent value="review" className="mt-4 space-y-4">
              <div className="space-y-3 rounded-lg border bg-card p-4">
                <div className="flex flex-wrap items-center justify-between gap-2"><h3 className="text-sm font-medium">人工复核</h3>
                  <Select disabled={busy} value={verdict} onValueChange={setVerdict}><SelectTrigger aria-label="复核结论" className="w-36"><SelectValue /></SelectTrigger>
                    <SelectContent>{['confirm', 'false_positive', 'uncertain'].map(key => <SelectItem key={key} value={key}>{verdicts[key]}</SelectItem>)}</SelectContent></Select>
                </div>
                <Textarea disabled={busy} aria-label="复核意见" value={note} maxLength={1000} onChange={e => setNote(e.target.value)} placeholder="记录判断依据、误报原因或解封理由" />
                <p className="text-xs text-muted-foreground">复核意见独立保存，标为误报不会自动放行会话。</p>
                <div className="flex flex-wrap gap-2">
                  <Button disabled={busy || !note.trim()} onClick={() => update(path + '/review', { actor: 'human', verdict, note: note.trim() }, '复核已保存')}><Check />保存复核</Button>
                  {current.sessionBlocked && <Button disabled={busy || !note.trim() || !current.blockIncidentId} variant="outline" onClick={release}><LockKeyholeOpen />解除会话封禁</Button>}
                </div>
              </div>
              <h3 className="text-sm font-medium">复核历史</h3>
              {!current.reviews.length && <p className="text-sm text-muted-foreground">尚无复核意见。</p>}
              {current.reviews.slice().reverse().map((review, index) => <article key={index} className="space-y-2 border-l-2 pl-3">
                <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground"><Badge>{verdicts[review.verdict] ?? review.verdict}</Badge>
                  {review.actor === 'human' ? '人工' : 'AI'} · {timestamp(review.at)}</div>
                <p className="whitespace-pre-wrap break-all text-sm leading-6">{review.note}</p>
              </article>)}
            </TabsContent>
          </Tabs>}
      </SheetBody>
    </SheetContent>
  </Sheet>
}
