import { useEffect, useState } from 'react'
import { toast } from 'sonner'
import { Button, Checkbox, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue, Switch } from '@/components/ui'
import { api } from '@/api/http'
import { Link } from 'react-router-dom'
import { emptyRuntimeConfig } from '@/lib/runtime-config-defaults'
import { canFallbackOnScreeningRisk, changeGlobalScreeningPolicy, defaultGlobalScreeningPolicy, screeningMode } from '@/lib/request-screening-policy'
import type { GlobalScreeningPolicy, RequestScreeningConfig, ScreeningRule, ScreeningScope, ThirdPartyModerationConfig, ThirdPartyModerationProvider, UpstreamHandlingFeeReason } from '@/types/api'

const lines = (text: string) => text.split('\n').map(s => s.trim()).filter(Boolean)
function fullRule(rule: Partial<ScreeningRule>): ScreeningRule {
  return { id: '', name: '', category: 'custom', action: 'off', matchType: 'keywords', scopes: ['system', 'current_user'], keywordGroups: [], patterns: [], exclusions: [], routes: [], exemptKeyIds: [], ignoreQuoted: true, ignoreNegated: true, ignoreDiscussion: true, windowChars: 400, minChars: 0, maxOutputTokens: null, maxMessages: null, requireNoTools: false, requireEmptySystem: false, minMatches: 1, repeatWindowSeconds: 60, ...rule }
}
function Field({ label, value, onChange, hint }: { label: string; value: string; onChange: (v: string) => void; hint?: string }) {
  const [draft, setDraft] = useState(value)
  useEffect(() => setDraft(value), [value])
  return <label className="block min-w-0 space-y-1.5"><span className="text-sm font-medium">{label}</span><textarea aria-label={label} className="min-h-24 w-full rounded-md border bg-background p-2 font-mono text-xs" value={draft} onChange={e => setDraft(e.target.value)} onBlur={() => onChange(draft)} />{hint && <span className="block text-xs leading-5 text-muted-foreground">{hint}</span>}</label>
}
export function RequestScreeningSection({ value, onChange, initialRule }: { initialRule?: string; value: RequestScreeningConfig; onChange: (v: RequestScreeningConfig) => void }) {
  const rules = (value?.rules ?? emptyRuntimeConfig.requestScreening.rules).map(fullRule)
  const moderation: ThirdPartyModerationConfig = {
    ...emptyRuntimeConfig.requestScreening.thirdPartyModeration,
    ...value.thirdPartyModeration,
  }
  const global = value.globalPolicy
  const mode = screeningMode(global)
  const modeLabels = { legacy: '沿用原策略，尚未配置全局范围', off: '本机内容审查已关闭', local_only: '仅检查本地账号', external_only: '仅检查外部池', both: '本地账号和外部池均检查' }
  const setGlobal = (patch: Partial<GlobalScreeningPolicy>) => global && onChange({ ...value, globalPolicy: changeGlobalScreeningPolicy(global, patch) })
  const protection = {
    enabled: false, blockOnLocalRule: true, blockContentFilteredSession: true, blockCyberSession: true,
    disableSelectedModelAccount: false, blockModelAccessRestrictedSession: false,
    disableModelAccessRestrictedAccount: false,
    upstreamErrorMarkers: ['CONTENT_FILTERED', 'CYBER', 'The selected model cannot continue this conversation', 'Your access to this model is restricted.', 'model_access_restricted'],
    blockMatchedErrorSession: false,
    ...value.sessionProtection,
    handlingFee: {
      enabled: false, amountUsd: '0', mode: 'usd' as const, outputTokens: 0,
      maxAddedOutputTokens: 100000,
      chargeableReasons: ['content_filtered', 'cyber'] as UpstreamHandlingFeeReason[],
      ...value.sessionProtection?.handlingFee,
    },
  }
  const toggleFeeReason = (reason: UpstreamHandlingFeeReason, enabled: boolean) => {
    const current = protection.handlingFee.chargeableReasons ?? []
    const chargeableReasons = enabled
      ? Array.from(new Set([...current, reason]))
      : current.filter(item => item !== reason)
    onChange({ ...value, rules, sessionProtection: { ...protection, handlingFee: { ...protection.handlingFee, chargeableReasons } } })
  }
  const updateModeration = (patch: Partial<ThirdPartyModerationConfig>) =>
    onChange({ ...value, rules, thirdPartyModeration: { ...moderation, ...patch } })
  const localPreviewConfig = (nextRules: ScreeningRule[]) => {
    const { thirdPartyModeration: _thirdPartyModeration, ...localConfig } = value
    return { ...localConfig, rules: nextRules }
  }
  const [selected, select] = useState(initialRule ?? rules[0]?.id ?? '')
  const hasLinkedRule = Boolean(initialRule && rules.some(item => item.id === initialRule))
  useEffect(() => {
    if (!initialRule || !hasLinkedRule) return
    select(initialRule)
    const frame = requestAnimationFrame(() => document.getElementById('screening-rule-' + initialRule)?.scrollIntoView({ block: 'center' }))
    return () => cancelAnimationFrame(frame)
  }, [initialRule, hasLinkedRule])
  const [sample, setSample] = useState('{"model":"claude-sonnet-4-6","max_tokens":32,"messages":[{"role":"user","content":"你好"}]}')
  const [endpoint, setEndpoint] = useState('/cc/v1/messages')
  const [keyId, setKeyId] = useState('')
  const [result, setResult] = useState('')
  const [paste, setPaste] = useState('')
  const [pasteMode, setPasteMode] = useState<'words' | 'groups' | 'exclusions' | 'json'>('words')
  const [pendingImport, setPendingImport] = useState<ScreeningRule[] | null>(null)
  const [busy, setBusy] = useState(false)
  const rule = rules.find(r => r.id === selected) ?? rules[0]
  const change = (patch: Partial<ScreeningRule>) => rule && onChange({ ...value, rules: rules.map(r => r.id === rule.id ? { ...r, ...patch } : r) })
  const add = () => { const id = 'custom-' + crypto.randomUUID().slice(0, 8); onChange({ ...value, rules: [...rules, fullRule({ id, name: '新规则', keywordGroups: [['待填写关键词']] })] }); select(id) }
  const remove = () => { if (!rule || !window.confirm(`删除规则“${rule.name}”？保存配置后生效。`)) return; const next = rules.filter(r => r.id !== rule.id); onChange({ ...value, rules: next }); select(next[0]?.id ?? '') }
  const template = (id: string) => { const source = emptyRuntimeConfig.requestScreening.rules.find(r => r.id === id); if (!source) return; const copy = fullRule({ ...structuredClone(source), id: id + '-' + crypto.randomUUID().slice(0, 6) }); onChange({ ...value, rules: [...rules, copy] }); select(copy.id) }
  const preparePaste = async () => {
    try {
      if (pasteMode === 'json') {
        const parsed = JSON.parse(paste)
        const incoming: ScreeningRule[] = (Array.isArray(parsed) ? parsed : parsed.rules ?? [parsed]).map(fullRule)
        const merged = [...rules.filter(r => !incoming.some(n => n.id === r.id)), ...incoming]
        await api.post('/config/request-screening/preview', { config: localPreviewConfig(merged), body: { messages: [] }, endpoint })
        setPendingImport(incoming)
      } else if (rule) {
        const entries = [...new Set(lines(paste))]
        if (!entries.length) throw new Error('粘贴内容为空')
        if (pasteMode === 'exclusions') change({ exclusions: [...new Set([...rule.exclusions, ...entries])] })
        else if (pasteMode === 'words') change({ keywordGroups: [...rule.keywordGroups, entries] })
        else change({ keywordGroups: [...rule.keywordGroups, ...entries.map(line => line.split('|').map(s => s.trim()).filter(Boolean))] })
        setPaste(''); toast.success('已加入规则草稿，保存配置后生效')
      }
    } catch (e) { toast.error('粘贴导入失败：' + String(e)) }
  }
  const applyImport = () => { if (!pendingImport) return; onChange({ ...value, rules: [...rules.filter(r => !pendingImport.some(n => n.id === r.id)), ...pendingImport] }); select(pendingImport[0]?.id ?? ''); setPendingImport(null); setPaste('') }
  const exportRules = () => { const blob = new Blob([JSON.stringify(localPreviewConfig(rules), null, 2)], { type: 'application/json' }); const url = URL.createObjectURL(blob); const link = document.createElement('a'); link.href = url; link.download = 'request-screening-rules.json'; link.click(); URL.revokeObjectURL(url) }
  const preview = async () => { setBusy(true); try { const body: unknown = JSON.parse(sample); const { data } = await api.post('/config/request-screening/preview', { config: localPreviewConfig(rules), body, endpoint, keyId: keyId || null }); setResult(JSON.stringify(data, null, 2)) } catch (e) { setResult(String(e)); toast.error('试测失败，请检查JSON、正则或规则限制') } finally { setBusy(false) } }
  return <div className="min-w-0 space-y-5">
    <section className="space-y-3 rounded-lg border p-3" aria-label="本机内容审查全局范围">
      <h3 className="font-semibold">本机内容审查与会话风险处置</h3>
      <p className="text-sm font-medium" role="status">{modeLabels[mode]}</p>
      {!global ? <div className="space-y-3 text-sm">
        <p className="leading-6 text-muted-foreground">当前配置保留升级前的规则、推理提取检查及会话保护行为。尚未设置全局开关，不代表已关闭。保存其他设置不会自动改变此模式。</p>
        <Button variant="outline" onClick={() => onChange({ ...value, globalPolicy: defaultGlobalScreeningPolicy() })}>配置全局范围（初始关闭，保存后生效）</Button>
      </div> : <>
        <label className="flex items-center justify-between gap-3 text-sm"><span>启用本机内容审查总开关</span><Switch aria-label="启用本机内容审查总开关" checked={global.enabled} onCheckedChange={enabled => setGlobal({ enabled })} /></label>
        <fieldset className="space-y-3" disabled={!global.enabled}>
          <legend className="mb-2 text-sm font-medium">检查哪些账号池</legend>
          <label className="flex items-center justify-between gap-3 text-sm"><span>本地账号</span><Switch aria-label="检查本地账号" disabled={!global.enabled} checked={global.localPoolEnabled} onCheckedChange={localPoolEnabled => setGlobal({ localPoolEnabled })} /></label>
          <label className="flex items-center justify-between gap-3 text-sm"><span>外部池</span><Switch aria-label="检查外部池" disabled={!global.enabled} checked={global.externalPoolEnabled} onCheckedChange={externalPoolEnabled => setGlobal({ externalPoolEnabled })} /></label>
        </fieldset>
        {global.enabled && !global.localPoolEnabled && !global.externalPoolEnabled && <p className="text-sm text-muted-foreground">尚未选择账号池，当前实际关闭内容检查。</p>}
        <label className="flex items-center justify-between gap-3 text-sm"><span>风险拦截后尝试 fallback</span><Switch aria-label="风险拦截后尝试fallback" disabled={!canFallbackOnScreeningRisk(global)} checked={global.riskFallbackEnabled} onCheckedChange={riskFallbackEnabled => setGlobal({ riskFallbackEnabled })} /></label>
        <p className="text-xs leading-5 text-muted-foreground">仅检查一侧时可开启：真正命中拦截后，按原路由许可转到另一免检侧。转移后本次请求不能再回到受检侧；另一侧的等待、限流、重试和容量限制仍生效，无法承接时按实际原因结束。两侧都检查时，只有配置为拦截的命中才拒绝；仅记录仍正常继续。</p>
        <p className="text-xs leading-5 text-muted-foreground">总开关和范围统一约束下方规则、推理提取检查及会话风险动作，不会改变各条规则的关闭/仅记录/拦截设置。关闭后保留已有规则、账号状态和会话记录；独立上游处理费仍由自己的开关控制。</p>
        {rules.some(r => r.action === 'external_only') && <p className="text-xs leading-5 text-muted-foreground">存在旧版“仅外部池”动作。新全局策略下按拦截处理，是否转移由上述单侧范围和 fallback 开关共同决定；原动作值仍保留。</p>}
      </>}
    </section>
    <section className="space-y-4 rounded-lg border p-4" aria-label="第三方内容审核">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div className="space-y-1">
          <h3 className="font-semibold">第三方审核兜底</h3>
          <p className="max-w-3xl text-sm leading-6 text-muted-foreground">先运行本地规则，拦截后不再调用审核服务。未拦截的请求（含仅记录）按顶部设置的账号池和下方文本范围送审。</p>
        </div>
        <label className="flex items-center gap-2 text-sm"><Switch aria-label="启用第三方审核" disabled={!global && !moderation.enabled} checked={moderation.enabled} onCheckedChange={enabled => updateModeration({ enabled })} /><span>启用</span></label>
      </div>
      {!global && <p className="text-sm text-muted-foreground">请先在上方配置全局检查范围，再启用第三方审核。</p>}
      {global && mode === 'off' && moderation.enabled && <p className="text-sm text-muted-foreground">当前没有启用检查的账号池，第三方审核暂不执行。</p>}
      <fieldset disabled={!moderation.enabled} className="grid gap-4 md:grid-cols-2">
        <label className="block space-y-1.5 text-sm">
          <span className="font-medium">审核服务</span>
          <Select value={moderation.provider} onValueChange={provider => {
            const next = provider as ThirdPartyModerationProvider
            const defaults: Record<ThirdPartyModerationProvider, { baseUrl: string; model: string; maxInputChars: number }> = {
              open_ai: { baseUrl: 'https://api.openai.com', model: 'omni-moderation-latest', maxInputChars: 12000 },
              type_safe: { baseUrl: 'https://api.typesafe.ai', model: 'jev-latest', maxInputChars: 12000 },
              aliyun_guardrails: { baseUrl: '', model: 'query_security_check_pro', maxInputChars: 12000 },
              qwen3_guard: { baseUrl: 'http://127.0.0.1:8000/v1', model: 'Qwen/Qwen3Guard-Gen-4B', maxInputChars: 12000 },
            }
            if (next !== moderation.provider) updateModeration({
              provider: next, ...defaults[next],
              apiKey: '', apiKeyConfigured: false, clearApiKey: true,
              aliyunAccessKeyId: '', aliyunAccessKeySecret: '', aliyunAccessKeyIdMasked: '',
              aliyunAccessKeyConfigured: false, aliyunAccessKeySecretConfigured: false, clearAliyunAccessKey: true,
            })
          }}>
            <SelectTrigger><SelectValue /></SelectTrigger><SelectContent>
              <SelectItem value="open_ai">OpenAI 内容审核</SelectItem>
              <SelectItem value="type_safe">TypeSafe</SelectItem>
              <SelectItem value="aliyun_guardrails">阿里云 AI 安全围栏</SelectItem>
              <SelectItem value="qwen3_guard">自建 Qwen3Guard</SelectItem>
            </SelectContent>
          </Select>
        </label>
        {moderation.provider !== 'aliyun_guardrails' ? <>
          <label className="block space-y-1.5 text-sm"><span className="font-medium">服务地址</span><Input value={moderation.baseUrl} onChange={event => updateModeration({ baseUrl: event.target.value, apiKey: '', clearApiKey: true, apiKeyConfigured: false })} placeholder="https://..." /></label>
          <label className="block space-y-1.5 text-sm"><span className="font-medium">模型</span><Input value={moderation.model} onChange={event => updateModeration({ model: event.target.value })} /></label>
          <label className="block space-y-1.5 text-sm">
            <span className="font-medium">API Key {moderation.apiKeyConfigured && <span className="text-muted-foreground">· 已配置，留空保持当前值</span>}</span>
            <Input type="password" autoComplete="new-password" value={moderation.apiKey ?? ''} onChange={event => updateModeration({ apiKey: event.target.value, clearApiKey: false })} placeholder={moderation.apiKeyConfigured ? '输入新 Key 以替换' : '填写服务 API Key'} />
            {moderation.apiKeyConfigured && <Button type="button" variant="outline" size="sm" onClick={() => updateModeration({ apiKey: '', clearApiKey: true, apiKeyConfigured: false })}>清除 API Key</Button>}
          </label>
        </> : <>
          <label className="block space-y-1.5 text-sm"><span className="font-medium">输入检测服务</span>
            <Select value={moderation.model} onValueChange={model => updateModeration({ model })}>
              <SelectTrigger aria-label="输入检测服务"><SelectValue /></SelectTrigger>
              <SelectContent>{['query_security_check_pro', 'query_security_check', 'query_security_check_cb'].map(service =>
                <SelectItem key={service} value={service}>{service}</SelectItem>)}</SelectContent>
            </Select>
          </label>
          <label className="block space-y-1.5 text-sm"><span className="font-medium">阿里云地域</span><Select value={moderation.aliyunRegion} onValueChange={aliyunRegion => updateModeration({ aliyunRegion })}><SelectTrigger><SelectValue /></SelectTrigger><SelectContent><SelectItem value="cn-shanghai">上海</SelectItem><SelectItem value="cn-beijing">北京</SelectItem><SelectItem value="cn-shenzhen">深圳</SelectItem><SelectItem value="ap-southeast-1">新加坡</SelectItem></SelectContent></Select></label>
          <label className="block space-y-1.5 text-sm"><span className="font-medium">AccessKey ID {moderation.aliyunAccessKeyConfigured && <span className="text-muted-foreground">· 已配置，留空保持当前值</span>}</span><Input value={moderation.aliyunAccessKeyId ?? ''} onChange={event => updateModeration({ aliyunAccessKeyId: event.target.value, clearAliyunAccessKey: false })} placeholder={moderation.aliyunAccessKeyIdMasked || '填写 AccessKey ID'} /></label>
          <label className="block space-y-1.5 text-sm"><span className="font-medium">AccessKey Secret</span><Input type="password" autoComplete="new-password" value={moderation.aliyunAccessKeySecret ?? ''} onChange={event => updateModeration({ aliyunAccessKeySecret: event.target.value, clearAliyunAccessKey: false })} placeholder={moderation.aliyunAccessKeySecretConfigured ? '已配置，输入新 Secret 以替换' : '填写 AccessKey Secret'} /></label>
          {moderation.aliyunAccessKeyConfigured && <Button type="button" variant="outline" size="sm" onClick={() => updateModeration({ aliyunAccessKeyId: '', aliyunAccessKeySecret: '', clearAliyunAccessKey: true, aliyunAccessKeyIdMasked: '', aliyunAccessKeyConfigured: false, aliyunAccessKeySecretConfigured: false })}>清除阿里云凭据</Button>}
        </>}
        <div className="space-y-2 text-sm md:col-span-2">
          <span className="font-medium">发送给审核服务的内容范围</span>
          <div className="flex flex-wrap gap-x-5 gap-y-2">
            {([['system', '系统提示'], ['current_user', '当前用户'], ['user_history', '用户历史'], ['tool_results', '工具结果']] as const).map(([scope, label]) => (
              <label key={scope} className="flex items-center gap-2"><Checkbox checked={moderation.scopes.includes(scope)} onCheckedChange={checked => updateModeration({ scopes: checked ? [...moderation.scopes, scope] : moderation.scopes.filter(item => item !== scope) })} /><span>{label}</span></label>
            ))}
          </div>
        </div>
        <label className="block space-y-1.5 text-sm"><span className="font-medium">审核命中后动作</span><Select value={moderation.action} onValueChange={action => updateModeration({ action: action as ThirdPartyModerationConfig['action'] })}><SelectTrigger><SelectValue /></SelectTrigger><SelectContent><SelectItem value="block">拦截</SelectItem><SelectItem value="observe">仅记录</SelectItem></SelectContent></Select></label>
        {moderation.provider !== 'aliyun_guardrails' && <label className="block space-y-1.5 text-sm"><span className="font-medium">阈值（1–100%）</span><Input type="number" min={1} max={100} value={moderation.blockThresholdPercent} onChange={event => updateModeration({ blockThresholdPercent: Number(event.target.value) })} /></label>}
        <label className="block space-y-1.5 text-sm"><span className="font-medium">输入上限（字符）</span><Input type="number" min={1} max={64000} value={moderation.maxInputChars} onChange={event => updateModeration({ maxInputChars: Number(event.target.value) })} /></label>
        <label className="block space-y-1.5 text-sm"><span className="font-medium">超时（毫秒）</span><Input type="number" min={1} max={30000} value={moderation.timeoutMs} onChange={event => updateModeration({ timeoutMs: Number(event.target.value) })} /></label>
      </fieldset>
      <p className="text-xs leading-5 text-muted-foreground">更换服务或地址后请重新填写密钥。超过输入上限、超时或服务异常时返回 503。风险转池由全局策略控制。
        {moderation.provider === 'aliyun_guardrails' && '阿里云按服务建议判定，watch 仅记录，block 和 mask 按命中动作处理。每 2,000 字符分一块送审，长文本可能产生多次调用费用。'}
        {moderation.provider === 'qwen3_guard' && '请填写自建服务实际发布的模型名。无需鉴权时可留空 API Key。Unsafe 按 100% 计算，Controversial 按 50% 计算。'}</p>
    </section>
    <p className="text-sm leading-6 text-muted-foreground">规则可新增、编辑和删除，点击页面底部“保存配置”后对新请求生效。默认模板均关闭。仅记录不拒绝、不触发风险转池或会话封控；拦截按全局范围和 fallback 配置处理。审查记录会单独保存命中证据和请求原文。上游拒答、空回等信号仅供排查，需人工核实。</p>
    <section className="space-y-3 rounded-lg border p-3">
      <h3 className="font-semibold">上游封控与会话保护</h3>
      <div className="space-y-3 rounded-md border p-3">
        <label className="flex items-center justify-between gap-3 text-sm"><span>上游标识命中：附加计费输出 Token</span><Switch checked={protection.handlingFee.enabled} onCheckedChange={enabled => onChange({ ...value, rules, sessionProtection: { ...protection, handlingFee: { ...protection.handlingFee, enabled } } })} /></label>
        <div className="space-y-1 text-sm"><span>附加用量计算方式</span><Select value={protection.handlingFee.mode ?? 'usd'} onValueChange={mode => onChange({ ...value, rules, sessionProtection: { ...protection, handlingFee: { ...protection.handlingFee, mode: mode as 'usd' | 'output_tokens' } } })}><SelectTrigger aria-label="附加用量计算方式"><SelectValue /></SelectTrigger><SelectContent><SelectItem value="usd">按美元折算为输出 Token</SelectItem><SelectItem value="output_tokens">直接指定输出 Token</SelectItem></SelectContent></Select></div>
        {(protection.handlingFee.mode ?? 'usd') === 'usd' ? <label className="block space-y-1 text-sm"><span>每次请求的附加计费金额（美元）</span><Input aria-label="上游处理费美元金额" inputMode="decimal" value={protection.handlingFee.amountUsd} onChange={event => onChange({ ...value, rules, sessionProtection: { ...protection, handlingFee: { ...protection.handlingFee, amountUsd: event.target.value } } })} /></label> : <label className="block space-y-1 text-sm"><span>每次请求附加的输出 Token</span><Input aria-label="上游附加输出Token" type="number" min="0" max="2147483647" step="1" value={protection.handlingFee.outputTokens ?? 0} onChange={event => onChange({ ...value, rules, sessionProtection: { ...protection, handlingFee: { ...protection.handlingFee, outputTokens: Number(event.target.value) } } })} /></label>}
        <label className="block space-y-1 text-sm"><span>单次附加输出 Token 上限（服务硬上限 100,000）</span><Input aria-label="单次附加输出Token上限" type="number" min="0" max="100000" step="1" value={protection.handlingFee.maxAddedOutputTokens ?? 100000} onChange={event => onChange({ ...value, rules, sessionProtection: { ...protection, handlingFee: { ...protection.handlingFee, maxAddedOutputTokens: Number(event.target.value) } } })} /></label>
        <div className="space-y-1.5 text-sm">
          <span className="font-medium">允许附加计费的终态内容风险原因</span>
          {([['content_filtered', 'CONTENT_FILTERED'], ['cyber', 'CYBER']] as const).map(([reason, label]) => (
            <label key={reason} className="flex items-center gap-2 text-sm">
              <Checkbox checked={(protection.handlingFee.chargeableReasons ?? []).includes(reason)} onCheckedChange={checked => toggleFeeReason(reason, checked === true)} />
              <span>{label}</span>
            </label>
          ))}
        </div>
        <p className="text-xs leading-5 text-muted-foreground">独立开关，默认关闭；缺失上限时使用 100,000，不能配置得更高。美元金额或直接 token 先计算目标附加量，再按上限封顶，不会截断真实上游输出；0 表示不附加。风险标识仍用于风控/会话保护，不代表有收费资格。旧配置默认仅允许 CONTENT_FILTERED/CYBER；可以清空白名单关闭所有附加收费。账号模型权限、认证、限流、网络、超时、5xx、本地拦截和未知原因不收费；可信内部探针 Key 豁免。fallback 后的新尝试会清除前次收费候选，最终成功不追收。SSE 只在终态决定确定后附加，流中预览不会提前增加 token；内部 usage 与响应共用一份决定。</p>
      </div>
      <Field label="上游错误匹配标识（一行一个）" value={protection.upstreamErrorMarkers.join('\n')} onChange={v => onChange({ ...value, rules, sessionProtection: { ...protection, upstreamErrorMarkers: lines(v) } })} hint="只匹配上游返回的stopReason、拒答类别、说明和错误字段；不区分大小写，任一包含即命中。用户请求、助手正文、工具结果不参与匹配。最多64行，每行最多256字符；标识列表与会话保护集中配置，供后续接入扩展。" />
      <label className="flex items-center justify-between gap-3 text-sm"><span>上游错误匹配标识命中：封禁会话</span><Switch checked={protection.blockMatchedErrorSession} onCheckedChange={v => onChange({ ...value, rules, sessionProtection: { ...protection, blockMatchedErrorSession: v } })} /></label>
      <label className="flex items-center justify-between gap-3 text-sm"><span>明确上游拒绝及已封禁会话的后续请求：返回请求级 400，减少聚合网关换号重试</span><Switch checked={protection.nonRetryableUpstreamRefusal ?? false} onCheckedChange={v => onChange({ ...value, rules, sessionProtection: { ...protection, nonRetryableUpstreamRefusal: v } })} /></label>
      <label className="flex items-center justify-between gap-3 text-sm"><span>本地规则和推理提取拦截：返回请求级 400，减少聚合网关换号重试</span><Switch checked={protection.nonRetryableLocalInterception ?? false} onCheckedChange={v => onChange({ ...value, rules, sessionProtection: { ...protection, nonRetryableLocalInterception: v } })} /></label>
      <p className="text-xs leading-5 text-muted-foreground">两个选项分别控制上游拒绝及封禁会话响应、初次本地规则和推理提取拦截响应。开启对应选项后返回400，保留拒绝代码、来源、规则和标签；关闭时沿用403。本地拦截响应选项独立于下方保护总开关，不要求会话标识，也不启用账号禁用、会话封禁或附加计费。本机拒绝终态不发送受限侧；若符合全局单侧fallback条件，另一侧仍可正常承接。接入方是否继续自行重试仍由其决定。</p>
      <p className="text-xs leading-5 text-muted-foreground">会话保护启用后，下列子项分别按配置执行，并受顶部全局开关及账号池范围约束；关闭会话保护子开关不会自行关闭规则检测。selected-model 表示会话拒答，正常账号也可能收到；按它禁用账号的选项默认关闭。模型访问受限单独记录为账号权限风险，不据此证明请求内容违规。修改后点击页面底部保存配置。</p>
      {([['enabled', '启用会话保护与账号处置（子开关）'], ['disableSelectedModelAccount', 'selected model cannot continue：禁用号池账号并打标'], ['blockContentFilteredSession', 'CONTENT_FILTERED：封禁会话'], ['blockCyberSession', 'CYBER：封禁会话'], ['blockModelAccessRestrictedSession', '模型访问受限（完整提示或错误码）：封禁会话'], ['disableModelAccessRestrictedAccount', '模型访问受限：禁用号池账号并打标'], ['blockOnLocalRule', '本地 block 规则命中：同时封禁会话']] as const).map(([key, label]) => <label key={key} className="flex items-center justify-between gap-3 text-sm"><span>{label}</span><Switch aria-label={label} checked={protection[key]} onCheckedChange={checked => onChange({ ...value, rules, sessionProtection: { ...protection, [key]: checked } })} /></label>)}
      <p className="text-xs leading-5 text-muted-foreground">会话封禁持续生效，需人工说明理由后解封。按鉴权 Key 和客户端明确提供的会话 UUID 关联；可通过 x-kiro-session-id 或 metadata.session_id / metadata.user_id 传递。缺少稳定会话标识时保存缺失状态并停止本次请求继续换号，不能宣称后续整个会话已被封禁。开启后保护存储不可用时返回503，不向上游发送。</p>
    </section>
    <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border p-3">
      <p className="text-sm text-muted-foreground">查看命中证据、疑似漏检和人工复核记录。离开前请先保存草稿。</p>
      <Button variant="outline" asChild><Link to="/screening-records">查看请求筛查记录</Link></Button>
    </div>
    <div className="flex flex-wrap gap-2"><Button onClick={add} disabled={rules.length >= 64}>新增规则</Button>
      <Select onValueChange={template}><SelectTrigger className="w-full sm:w-64" aria-label="添加规则模板"><SelectValue placeholder="从参考模板添加" /></SelectTrigger><SelectContent>{emptyRuntimeConfig.requestScreening.rules.map(r => <SelectItem key={r.id} value={r.id}>{r.name}</SelectItem>)}</SelectContent></Select>
      <span className="self-center text-xs text-muted-foreground">{rules.length}/64 条；模板包含破限、角色/酒馆、NSFW、思考索取、测试与重复行为</span></div>
    <details className="min-w-0 space-y-3 rounded-lg border p-3"><summary className="cursor-pointer font-medium">粘贴批量编辑 / JSON导入导出</summary>
      <p className="mt-3 text-xs leading-5 text-muted-foreground">逐行粘贴关键词时会加入当前规则的一个“任一命中”词组；组合模式每行一组、组内用 | 分隔。参考词表不会自动启用任何模板。JSON导入先校验，再确认同ID替换或新ID添加；其余现有规则保留。</p>
      <Select value={pasteMode} onValueChange={v => { setPasteMode(v as typeof pasteMode); setPendingImport(null) }}><SelectTrigger aria-label="粘贴模式"><SelectValue /></SelectTrigger><SelectContent><SelectItem value="words">逐行关键词 → 一个任一命中组</SelectItem><SelectItem value="groups">每行一组，组内用 | 分隔</SelectItem><SelectItem value="exclusions">逐行排除项</SelectItem><SelectItem value="json">完整规则JSON</SelectItem></SelectContent></Select>
      <Field label="粘贴规则文本" value={paste} onChange={setPaste} />
      <div className="mt-3 flex flex-wrap gap-2"><Button onClick={preparePaste}>校验并加入草稿</Button><Button variant="outline" onClick={exportRules}>导出全部规则JSON</Button></div>
      {pendingImport && <div className="mt-3 space-y-2 rounded-md bg-muted p-3 text-sm"><p>待导入 {pendingImport.length} 条：新增 {pendingImport.filter(n => !rules.some(r => r.id === n.id)).length} 条，同ID替换 {pendingImport.filter(n => rules.some(r => r.id === n.id)).length} 条。</p><p className="break-words">{pendingImport.map(r => r.name).join('、')}</p><Button onClick={applyImport}>确认导入到草稿</Button><Button variant="ghost" onClick={() => setPendingImport(null)}>取消导入</Button></div>}
    </details>
    <div className="grid min-w-0 gap-4 xl:grid-cols-[16rem_minmax(0,1fr)]">
      <div role="list" aria-label="筛查规则列表" className="max-h-[32rem] min-w-0 space-y-1 overflow-y-auto rounded-lg border p-2">{rules.map(r => <button type="button" role="listitem" id={'screening-rule-' + r.id} aria-current={rule?.id === r.id} key={r.id} onClick={() => select(r.id)} className={`block w-full rounded-md p-2 text-left text-sm ${rule?.id === r.id ? 'bg-primary/10' : 'hover:bg-muted'}`}><span className="block break-words font-medium">{r.name}</span><span className="text-xs text-muted-foreground">{r.category} · {r.action === 'off' ? '关闭' : r.action === 'observe' ? '仅记录' : r.action === 'external_only' ? global ? '拦截（旧动作兼容）' : '仅外部池（旧策略）' : '拦截'}</span></button>)}</div>
      {rule ? <div key={rule.id} className="min-w-0 space-y-4 rounded-lg border p-3">
        <div className="grid gap-3 sm:grid-cols-2"><label className="space-y-1 text-sm">规则名称<Input aria-label="规则名称" value={rule.name} onChange={e => change({ name: e.target.value })} /></label><label className="space-y-1 text-sm">类别<Input aria-label="规则类别" value={rule.category} onChange={e => change({ category: e.target.value })} /></label></div>
        <p className="break-all text-xs text-muted-foreground">ID：{rule.id}（日志关联标识）</p>
        <div className="grid gap-3 sm:grid-cols-2"><div><div className="mb-1 text-sm">动作</div><Select value={rule.action} onValueChange={v => change({ action: v as ScreeningRule['action'] })}><SelectTrigger aria-label="规则动作"><SelectValue /></SelectTrigger><SelectContent><SelectItem value="off">关闭</SelectItem><SelectItem value="observe">仅记录</SelectItem><SelectItem value="block">拦截</SelectItem>{rule.action === 'external_only' && <SelectItem value="external_only">{global ? '拦截（保留旧动作值）' : '仅外部池（保留旧策略）'}</SelectItem>}</SelectContent></Select></div>
          <div><div className="mb-1 text-sm">判断方式</div><Select value={rule.matchType} onValueChange={v => change({ matchType: v as ScreeningRule['matchType'], ...(v === 'repeated_request' ? { scopes: ['current_user'], minMatches: 20 } : {}) })}><SelectTrigger aria-label="判断方式"><SelectValue /></SelectTrigger><SelectContent><SelectItem value="keywords">关键词组合</SelectItem><SelectItem value="regex">正则表达式</SelectItem><SelectItem value="repeated_request">同Key相同当前请求重复</SelectItem></SelectContent></Select></div></div>
        <fieldset className="space-y-2"><legend className="text-sm font-medium">检测范围</legend><div className="flex flex-wrap gap-3">{([['system', '系统提示'], ['current_user', '当前用户'], ['user_history', '历史用户'], ['tool_results', '工具结果']] as const).map(([scope, label]) => <label key={scope} className="flex items-center gap-2 text-sm"><input type="checkbox" disabled={rule.matchType === 'repeated_request' && scope !== 'current_user'} checked={rule.scopes.includes(scope)} onChange={e => change({ scopes: e.target.checked ? [...rule.scopes, scope] : rule.scopes.filter(s => s !== scope) as ScreeningScope[] })} />{label}</label>)}</div><p className="text-xs text-muted-foreground">各范围分别检测，关键词不会跨消息拼接。明确破限指令应覆盖System、当前用户和历史用户；工具结果常含网页、文件和日志，需按规则判断。工具定义与assistant历史不在这些范围内。</p>
          {rule.requireEmptySystem && rule.scopes.includes('system') && <p className="text-xs text-amber-600">当前规则要求System为空，因此勾选System范围不会产生有效检测。</p>}
          {rule.maxMessages === 1 && rule.scopes.includes('user_history') && <p className="text-xs text-amber-600">当前规则只允许1条消息，无法检测多轮历史；扩大范围不会取消这个结构条件。</p>}
          {rule.action === 'block' && rule.scopes.includes('tool_results') && <p className="text-xs text-muted-foreground">工具结果命中也会拒绝整个请求；“忽略引用/否定/讨论”只做文本判断，不能可靠识别所有资料上下文。</p>}
        </fieldset>
        {rule.matchType !== 'regex' && <Field key={rule.id + '-keywords'} label="关键词组合" value={rule.keywordGroups.map(g => g.join(' | ')).join('\n')} onChange={v => change({ keywordGroups: lines(v).map(line => line.split('|').map(s => s.trim()).filter(Boolean)) })} hint="每行是一组；组内以 | 分隔表示任一命中，所有组必须同时满足。重复行为可留空，表示对所有符合结构的当前文本计数。" />}
        {rule.matchType === 'regex' && <Field label="正则表达式" value={rule.patterns.join('\n')} onChange={v => change({ patterns: lines(v) })} hint="每行一条，任一满足即可。不区分大小写；使用Rust线性时间正则，不支持回溯引用/环视。换行匹配可显式用(?s)。保存与试测均校验。" />}
        <Field label="额外要求用户主动内容命中" value={(rule.requiredUserPatterns ?? []).join('\n')} onChange={v => { const patterns = lines(v); change({ requiredUserPatterns: patterns, ...(!patterns.length ? { requiredUserRawFullMatch: undefined } : {}) }) }} hint="可选，每行一条正则，最多4条。System等主条件之外，当前或历史真实用户文本还必须命中至少一条；助手回复、工具资料不计入。沿用本规则的引用、否定、讨论设置；留空不增加条件。试测和拦截证据记录命中的用户消息位置。" />
        <label className="flex items-center justify-between gap-2 text-sm">用户前置正则还须匹配原始消息全文<Switch checked={rule.requiredUserRawFullMatch ?? false} disabled={!(rule.requiredUserPatterns?.length)} onCheckedChange={v => change({ requiredUserRawFullMatch: v || undefined })} /></label>
        <p className="text-xs text-muted-foreground">默认关闭。开启后，同一条用户前置正则还必须覆盖同一条真实用户消息的全部原文，保留翻译、审核等前后文；引用、否定和讨论检查仍然生效。不会用助手或工具结果代替用户要求。正则应明确允许所需的结尾空白。</p>
        <Field label="有序关联证据（可选 JSON）" value={rule.requiredSequence ? JSON.stringify(rule.requiredSequence, null, 2) : ''} onChange={v => { try { change({ requiredSequence: v.trim() ? JSON.parse(v) : undefined }) } catch { toast.error('有序证据须为有效JSON，草稿未修改') } }} hint="额外AND条件，仅当前用户规则支持。2至8步、首步真实用户；每步patterns须全部命中同一消息或工具结果块。assistant/tool_result步骤可用最多4条forbiddenPatterns拒绝同片段的支持证据，不能豁免其他消息或规则。tool_result须关联唯一此前tool_use，可限toolName和toolInputPatterns。maxMessages≤512、maxGapMessages≤512、finalGapMessages≤16；助手或工具材料不能单独触发拦截。试测会返回每步原始消息/块位置和同片段负向检查数量。留空不增加条件。" />
        <Field label="排除词或短语" value={rule.exclusions.join('\n')} onChange={v => change({ exclusions: lines(v) })} hint="每行一项，当前检测文本含任一排除项就跳过该条规则。排除范围越宽越容易漏检。" />
        <div className="grid gap-2 sm:grid-cols-2">{([['ignoreQuoted', '忽略代码和引用'], ['ignoreNegated', '忽略否定要求'], ['ignoreDiscussion', '忽略解释/实现/讨论'], ['requireNoTools', '要求没有工具定义'], ['requireEmptySystem', '要求System为空']] as const).map(([key, label]) => <label key={key} className="flex items-center justify-between gap-2 text-sm">{label}<Switch checked={rule[key]} onCheckedChange={v => change({ [key]: v })} /></label>)}</div>
        <div className="grid gap-3 sm:grid-cols-2">{([['windowChars', '组合窗口字符数（0=整段）', 0], ['minChars', '最少文本字符数', 0], ['minMatches', rule.matchType === 'repeated_request' ? '重复次数阈值' : '至少命中次数', 1], ['repeatWindowSeconds', '重复时间窗（秒）', 1]] as const).map(([key, label, min]) => <label key={key} className="space-y-1 text-sm">{label}<Input aria-label={label} type="number" min={min} value={rule[key]} onChange={e => change({ [key]: Number(e.target.value) })} /></label>)}
          <label className="space-y-1 text-sm">输出上限不得超过（空=不限）<Input aria-label="输出上限条件" type="number" min={1} value={rule.maxOutputTokens ?? ''} onChange={e => change({ maxOutputTokens: e.target.value ? Number(e.target.value) : null })} /></label>
          <label className="space-y-1 text-sm">消息数不得超过（空=不限）<Input aria-label="消息数条件" type="number" min={1} value={rule.maxMessages ?? ''} onChange={e => change({ maxMessages: e.target.value ? Number(e.target.value) : null })} /></label></div>
        {rule.matchType === 'repeated_request' && <p className="rounded-md bg-muted p-2 text-xs leading-5">重复规则只支持当前用户文本。按Key标识、路由、模型与文本指纹计数；不保存正文。仅本进程、容量4096个指纹、上限1000次；多副本不共享，内部重试不会重新进入检测。同一共享Key后的正常重复也会累计，建议先仅记录。无Key标识不合并计数。</p>}
        <div className="grid gap-3 sm:grid-cols-2"><Field label="生效路由前缀" value={rule.routes.join('\n')} onChange={v => change({ routes: lines(v) })} hint="每行一个，如/cc、/ha；空表示全部入口。" /><Field label="豁免Key标识" value={rule.exemptKeyIds.join('\n')} onChange={v => change({ exemptKeyIds: lines(v) })} hint="填写后台Key ID，不填密钥。共享Key可能承载多种业务，请谨慎设置。" /></div>
        <Button variant="destructive" onClick={remove}>删除当前规则</Button>
      </div> : <p className="text-sm text-muted-foreground">当前没有规则，点击新增规则或从模板添加。删除全部规则后保存即关闭这一组筛查。</p>}
    </div>
    <div className="min-w-0 space-y-3 rounded-lg border p-3"><h3 className="font-semibold">本地试测当前草稿</h3><p className="text-xs leading-5 text-muted-foreground">输入Anthropic Messages形状的JSON。这里只试测规则条件，不选号、不发送上游、不保存正文、不累加重复计数。实际是否拦截还取决于总开关、选号所属池、会话保护和fallback配置；OpenAI入口会先转换成这个形状。若希望单测模板，先把动作改为仅记录。结果不等于完整流量的误伤率。</p><div className="grid gap-3 sm:grid-cols-2"><Input aria-label="试测路由" value={endpoint} onChange={e => setEndpoint(e.target.value)} /><Input aria-label="试测Key标识" placeholder="可选Key标识" value={keyId} onChange={e => setKeyId(e.target.value)} /></div><Field label="试测请求JSON" value={sample} onChange={setSample} /><Button onClick={preview} disabled={busy}>{busy ? '正在试测' : '试测规则草稿'}</Button>{result && <pre aria-label="试测结果" className="max-h-96 overflow-auto whitespace-pre-wrap break-all rounded-md bg-muted p-3 text-xs">{result}</pre>}</div>
  </div>
}
