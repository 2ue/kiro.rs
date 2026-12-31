import { useState } from 'react'
import { Download, Play } from 'lucide-react'
import { toast } from 'sonner'
import { api } from '@/api/http'
import { Badge, Button, Input, Textarea } from '@/components/ui'
import { importedRules, keywordGroups, lines, localPreviewConfig, mergeRules, ruleActionLabel, scopeNames } from '@/lib/screening-settings'
import { extractErrorMessage } from '@/lib/utils'
import type { RequestScreeningConfig, ScreeningRule, ScreeningScope } from '@/types/api'
import { Choice, Disclosure, Field, Group, Notice } from './controls'

const previewEndpoint = '/config/request-screening/preview'

function messageFor(error: unknown) {
  const message = (error as { response?: { data?: { error?: unknown } } })?.response?.data?.error
  return typeof message === 'string' ? message : extractErrorMessage(error)
}

export function exportRules(config: RequestScreeningConfig) {
  const blob = new Blob([JSON.stringify(localPreviewConfig(config), null, 2)], { type: 'application/json' })
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = 'request-screening-rules.json'
  link.click()
  URL.revokeObjectURL(url)
}

type Hit = { rule: string; name: string; action: ScreeningRule['action']; source: ScreeningScope; context: string; matchedKeywords: string[] }
type PreviewResult = { hits: Hit[]; blocked: boolean; externalOnly: boolean; note: string }

export const initialSample = {
  sample: JSON.stringify({ model: 'claude-sonnet-4-6', max_tokens: 32, messages: [{ role: 'user', content: '你好' }] }, null, 2),
  endpoint: '/cc/v1/messages',
  keyId: '',
  downstreamGroupId: '',
}

export function RulePreview({ config, edit, sample: value, setSample }: {
  config: RequestScreeningConfig; edit: (rule: string) => void
  sample: typeof initialSample; setSample: (value: typeof initialSample) => void
}) {
  const { sample, endpoint, keyId, downstreamGroupId } = value
  const [result, setResult] = useState<PreviewResult>()
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const legacy = !config.globalPolicy
  const blocked = !config.observeOnly && (result?.blocked || (result?.externalOnly && !legacy))
  const preview = async () => {
    setBusy(true)
    setError('')
    setResult(undefined)
    try {
      const body = JSON.parse(sample)
      if (!Array.isArray(body?.messages)) return setError('试测请求需要包含 messages 数组。')
      const group = downstreamGroupId.trim()
      if (group && (!keyId.trim() || !/^[1-9][0-9]*$/.test(group) || !Number.isSafeInteger(Number(group))))
        return setError('试测分组需要同时填写 Key ID 和有效的正整数分组 ID。')
      const { data } = await api.post<PreviewResult>(previewEndpoint, {
        config: localPreviewConfig(config), body, endpoint, keyId: keyId.trim() || null,
        downstreamGroupId: group ? Number(group) : null,
      })
      setResult(data)
    } catch (e) { setError(e instanceof SyntaxError ? '请求 JSON 格式有误，请检查引号、括号和逗号。' : messageFor(e)) }
    finally { setBusy(false) }
  }
  return <>
    <Notice>只试测草稿中已开启的本地规则。忽略账号池和会话状态，不调用第三方或上游，不保存正文，也不累加重复次数。</Notice>
    {!config.rules.some(r => r.action !== 'off') && <Notice warn>所有规则均已关闭。请先将要试测的规则设为「仅记录」或「拦截」。</Notice>}
    <Group title="试测样本">
      <fieldset disabled={busy} className="min-w-0 space-y-3" onChange={() => { setError(''); setResult(undefined) }}>
        <div className="grid min-w-0 gap-3 @lg:grid-cols-2">
          <Field label="试测路由"><Input aria-label="试测路由" value={endpoint} onChange={e => setSample({ ...value, endpoint: e.target.value })} /></Field>
          <Field label="Key 标识"><Input aria-label="试测 Key 标识" placeholder="选填，使用 Key ID" value={keyId} onChange={e => setSample({ ...value, keyId: e.target.value })} /></Field>
          <Field label="下游分组 ID" hint="选填，仅对绑定试测 Key 的规则生效。留空保留完整审核。">
            <Input aria-label="试测下游分组 ID" inputMode="numeric" value={downstreamGroupId} onChange={e => setSample({ ...value, downstreamGroupId: e.target.value })} />
          </Field>
        </div>
        <Field label="试测请求 JSON" hint="使用 Anthropic Messages 格式。OpenAI 入口的请求会先转换成该格式。">
          <Textarea aria-label="试测请求 JSON" className="min-h-48 font-mono text-[13px]" value={sample} onChange={e => setSample({ ...value, sample: e.target.value })} />
        </Field>
      </fieldset>
      <Button onClick={preview} disabled={busy}><Play />{busy ? '正在试测' : '试测规则草稿'}</Button>
    </Group>
    {error && <Notice warn>{error}</Notice>}
    {result && <div role="status" className="space-y-3">
      <Group title={'命中 ' + result.hits.length + ' 条规则'} action={
        <Badge tone={blocked ? 'error' : result.hits.length ? 'primary' : 'neutral'}>
          {blocked ? '拦截' : result.externalOnly && legacy ? '仅外部池' : result.hits.length ? '仅记录' : '未命中'}
        </Badge>}>
        {result.hits.map((hit, i) => <div key={hit.rule + i} className="space-y-2 border-t pt-3">
          <div className="flex flex-wrap items-center gap-2">
            <button type="button" className="break-all font-medium text-primary hover:underline" onClick={() => edit(hit.rule)}>{hit.name}</button>
            <Badge>{scopeNames[hit.source] ?? hit.source}</Badge><Badge>{ruleActionLabel(hit.action, legacy)}</Badge>
          </div>
          {hit.matchedKeywords?.length > 0 && <div className="break-all text-xs text-primary">{hit.matchedKeywords.join('、')}</div>}
          <div className="break-all text-[13px] leading-5 text-muted-foreground">{hit.context}</div>
        </div>)}
        <p className="text-xs text-muted-foreground">{config.observeOnly && '全局仅记录，命中拦截规则后仍会继续审核。'}最终请求还受账号池范围、会话保护和转池设置影响。</p>
      </Group>
      <Disclosure title="查看完整结果"><pre aria-label="试测结果" className="max-h-96 overflow-auto whitespace-pre-wrap break-all font-mono text-xs">{JSON.stringify(result, null, 2)}</pre></Disclosure>
    </div>}
  </>
}

const pasteLabels = {
  words: '逐行关键词 · 合并为一组',
  groups: '每行一组 · 组内用 | 分隔',
  exclusions: '逐行排除项',
  json: '完整规则 JSON',
}
type PasteMode = keyof typeof pasteLabels

export function RuleTransfer({ config, rule, apply, startWithJson }: {
  config: RequestScreeningConfig; rule?: ScreeningRule
  apply: (rules: ScreeningRule[], id: string) => void; startWithJson: boolean
}) {
  const [mode, setMode] = useState<PasteMode>(startWithJson || !rule || rule.matchType === 'lanjie' ? 'json' : rule.matchType === 'regex' ? 'exclusions' : 'words')
  const [text, setText] = useState('')
  const [pending, setPending] = useState<ScreeningRule[]>()
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const reset = () => { setPending(undefined); setError('') }
  const { rules } = config
  const replacements = pending?.filter(entry => rules.some(r => r.id === entry.id)).length ?? 0
  const prepare = async () => {
    reset()
    setBusy(true)
    try {
      let incoming: ScreeningRule[]
      if (mode === 'json') {
        incoming = importedRules(text)
      } else {
        if (!rule) return setError('请先选择要编辑的规则。')
        const entries = [...new Set(lines(text))]
        if (!entries.length) return setError('请先粘贴内容。')
        const patch = mode === 'exclusions'
          ? { exclusions: [...new Set([...rule.exclusions, ...entries])] }
          : { keywordGroups: [...rule.keywordGroups, ...(mode === 'words' ? [entries] : keywordGroups(entries.join('\n')))] }
        incoming = [{ ...rule, ...patch }]
      }
      const merged = mergeRules(rules, incoming)
      await api.post(previewEndpoint, { config: localPreviewConfig(config, merged), body: { messages: [] } })
      if (mode === 'json') setPending(incoming)
      else {
        apply(merged, incoming[0].id)
        toast.success('已加入草稿，保存配置后生效')
      }
    } catch (e) { setError(e instanceof SyntaxError ? 'JSON 格式错误，请检查后重试。' : messageFor(e)) }
    finally { setBusy(false) }
  }
  return <>
    <Group title="导入规则" action={<Button size="sm" variant="outline" onClick={() => exportRules(config)}><Download />导出全部规则 JSON</Button>}>
      {rule && rule.matchType !== 'lanjie' && <Choice label="粘贴模式" disabled={busy} value={mode}
        options={rule.matchType === 'regex' ? { exclusions: pasteLabels.exclusions, json: pasteLabels.json } as Record<PasteMode, string> : pasteLabels}
        onChange={v => { setMode(v); reset() }} />}
      <p className="break-words text-[13px] leading-5 text-muted-foreground">{mode === 'json'
        ? '支持规则对象、数组或导出的 JSON 文件内容。只导入规则，同 ID 替换，其他规则保持原样。导出内容不含审核凭据。'
        : '将内容追加到「' + rule?.name + '」。' + (mode === 'words' ? '同一组任意关键词匹配即可，新组与原有各组都要满足。'
          : mode === 'groups' ? '组内任一词匹配即可，所有组需同时满足。' : '命中任一排除项就跳过这条规则。')}</p>
      <Textarea aria-label="粘贴规则文本" className="min-h-48 font-mono text-xs" placeholder={mode === 'json' ? '粘贴规则 JSON' : '每行一项'}
        disabled={busy} value={text} onChange={e => { reset(); setText(e.target.value) }} />
      {error && <Notice warn>{error}</Notice>}
      {pending ? <div className="space-y-3">
        <Notice warn={!!replacements}>将新增 {pending.length - replacements} 条，替换 {replacements} 条同 ID 规则。</Notice>
        <p className="break-all text-sm">{pending.map(r => r.name).join('、')}</p>
        <div className="flex flex-wrap gap-2">
          <Button onClick={() => apply(mergeRules(rules, pending), pending[0].id)}>确认导入到草稿</Button>
          <Button variant="ghost" onClick={reset}>取消导入</Button>
        </div>
      </div> : <Button onClick={prepare} disabled={busy || !text.trim()}>{busy ? '校验中' : mode === 'json' ? '校验并预览' : '校验并加入草稿'}</Button>}
    </Group>
  </>
}
