import { useState } from 'react'
import { toast } from 'sonner'
import { Button, Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui'
import { api } from '@/api/http'

interface Incident {
  id: string; requestId: string; requestKeyId?: string; conversationId?: string; credentialId?: number; credentialName?: string
  accountDisabled?: boolean; accountTags?: string[]
  createdAt: string; source: string; sessionBlocked?: boolean; blockIncidentId?: string; reviewCount?: number
  data: Record<string, unknown>; rawBody?: string; reviews?: unknown[]
}

export function ScreeningIncidents() {
  const [rows, setRows] = useState<Incident[]>([])
  const [detail, setDetail] = useState<Incident | null>(null)
  const [note, setNote] = useState('')
  const [verdict, setVerdict] = useState('uncertain')
  const [busy, setBusy] = useState(false)
  const [loaded, setLoaded] = useState(false)
  const [more, setMore] = useState(false)
  const load = async (append = false) => {
    setBusy(true)
    try {
      const before = append && rows.length ? '&before=' + encodeURIComponent(rows[rows.length - 1].id) : ''
      const { data } = await api.get<{ items: Incident[] }>('/screening/incidents?limit=50' + before)
      setRows(previous => append ? [...previous, ...data.items.filter(item => !previous.some(row => row.id === item.id))] : data.items)
      setMore(data.items.length === 50); setLoaded(true)
    }
    catch (e) { toast.error('读取封控记录失败：' + String(e)) }
    finally { setBusy(false) }
  }
  const open = async (id: string) => {
    setBusy(true)
    try { const { data } = await api.get<Incident>('/screening/incidents/' + encodeURIComponent(id)); setDetail(data); setNote('') }
    catch (e) { toast.error('读取原始证据失败：' + String(e)) }
    finally { setBusy(false) }
  }
  const review = async () => {
    if (!detail || !note.trim()) return
    setBusy(true)
    try { await api.post('/screening/incidents/' + encodeURIComponent(detail.id) + '/review', { actor: 'human', verdict, note }); toast.success('人工复核已保存，原记录和 AI 复核保留'); await open(detail.id); await load() }
    catch (e) { toast.error('保存审核失败：' + String(e)) }
    finally { setBusy(false) }
  }
  const release = async () => {
    if (!detail || !note.trim()) return
    if (!window.confirm('按填写的理由解除该会话封禁？号池账号的禁用状态需在账号页单独处理。')) return
    setBusy(true)
    try { await api.post('/screening/incidents/' + encodeURIComponent(detail.blockIncidentId || detail.id) + '/release', { note }); toast.success('已解除会话封禁并保存人工理由'); await open(detail.id); await load() }
    catch (e) { toast.error('解除会话封禁失败：' + String(e)) }
    finally { setBusy(false) }
  }
  return <section className="space-y-3 rounded-lg border p-3">
    <div className="flex flex-wrap items-center justify-between gap-3"><h3 className="font-semibold">封控记录与人工 / AI 复核</h3><Button variant="outline" disabled={busy} onClick={() => load()}>{busy ? '处理中' : '刷新最近50条'}</Button></div>
    <p className="text-xs leading-5 text-muted-foreground">保存上游原始拒答、完整请求、规则版本、实际账号及会话处置结果。AI 审核通过监控程序回写；审核意见不会自动解封会话或启用账号。账号处置同时可在账号异动的“风控/封禁”中查看。</p>
    {loaded && !rows.length && <p className="text-sm text-muted-foreground">尚无封控记录。</p>}
    <div className="max-h-80 space-y-2 overflow-auto">{rows.map(row => <button type="button" key={row.id} onClick={() => open(row.id)} className="block w-full space-y-1 rounded border p-2 text-left text-xs hover:bg-muted"><span className="block">{row.createdAt} · {row.source === 'upstream_refusal' ? '上游封控 / 拒答' : '本地规则拦截'} · {row.sessionBlocked ? '会话已封禁' : '会话未封禁'} · 已审核 {row.reviewCount ?? 0} 次</span><span className="block break-all">{row.requestId} · 账号 {row.credentialId ? `#${row.credentialId} ${row.credentialName || String(row.data.credentialLabel || '名称未记录')}` : '本地拒绝，未调用账号'}</span><span className="block break-all">请求 Key：{row.requestKeyId || '未记录'} · {String(row.data.requestKeyName || '名称未记录')}</span><span className="block break-all">会话：{row.conversationId || '未提供稳定会话标识，无法封禁后续会话请求'}</span></button>)}</div>
    {more && <Button variant="outline" disabled={busy} onClick={() => load(true)}>加载更早的封控记录</Button>}
    {detail && <div className="space-y-3 rounded bg-muted p-3">
      <p className="break-all text-sm">当前：{detail.id} · {detail.sessionBlocked ? '会话已封禁' : '会话未封禁'}</p>
      {detail.data.riskKind === 'model_access_restricted' && <p className="text-sm">上游模型访问受限：这是账号权限风险记录，不能单独据此判定用户内容违规或账号被永久封禁。</p>}
      <p className="break-all text-xs">号池账号：{detail.credentialId ? `#${detail.credentialId} ${detail.credentialName || String(detail.data.credentialLabel || '名称未记录')} · ${detail.accountDisabled ? '当前已禁用' : '当前未禁用'}` : '本地拒绝，未调用账号'} · 标签：{detail.accountTags?.join('、') || '无'}</p>
      {!detail.conversationId && <p className="text-sm text-amber-600">缺少稳定会话标识。已记录本次处置；后续会话封禁需要客户端传递会话 UUID。</p>}
      <details><summary className="cursor-pointer text-sm">处置依据与历次审核</summary><pre className="max-h-96 overflow-auto whitespace-pre-wrap break-all text-xs">{JSON.stringify({ data: detail.data, reviews: detail.reviews }, null, 2)}</pre></details>
      <details><summary className="cursor-pointer text-sm">完整原始请求证据</summary><pre className="max-h-96 overflow-auto whitespace-pre-wrap break-all text-xs">{detail.rawBody}</pre></details>
      <Select value={verdict} onValueChange={setVerdict}><SelectTrigger aria-label="人工复核结论"><SelectValue /></SelectTrigger><SelectContent><SelectItem value="confirm">确认需要拦截</SelectItem><SelectItem value="false_positive">内容误判</SelectItem><SelectItem value="uncertain">证据不足，待复核</SelectItem></SelectContent></Select>
      <textarea aria-label="人工复核或解封理由" value={note} onChange={e => setNote(e.target.value)} placeholder="记录原文依据、判定理由；解封需单独操作" className="min-h-24 w-full rounded border bg-background p-2 text-sm" />
      <div className="flex flex-wrap gap-2"><Button disabled={busy || !note.trim()} onClick={review}>保存人工复核</Button><Button variant="outline" disabled={busy || !note.trim() || !detail.sessionBlocked} onClick={release}>按理由解除会话封禁</Button></div>
    </div>}
  </section>
}
