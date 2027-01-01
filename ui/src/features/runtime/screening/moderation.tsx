import { ArrowLeft, Check, ChevronRight, KeyRound, Plus, RotateCcw, Settings2, Trash2 } from 'lucide-react'
import { useConfirm } from '@/components/patterns'
import { Badge, Button, Input } from '@/components/ui'
import { emptyRuntimeConfig } from '@/lib/runtime-config-defaults'
import {
  aliyunEndpoint, aliyunRegions, aliyunServices, changeAliyunDestination, changeAliyunRegion, changeDestination, changeProvider,
  channelConnectionProblem, channelProviderPatch, maxModerationInputChars, moderationStages, newStage,
  providers, qwenActions, replaceStages, scopeNames, supportsReviewScore, validChannelWeight,
} from '@/lib/screening-settings'
import { cn } from '@/lib/utils'
import type { ModerationChannel, RequestScreeningConfig, ThirdPartyModerationConfig, ThirdPartyModerationProvider } from '@/types/api'
import { Choice, Disclosure, Field, Group, Notice, NumberField, PresetField, Scopes, Toggle } from './controls'

const providerHints = {
  open_ai: 'Moderations',
  type_safe: 'System One',
  aliyun_guardrails: 'MultiModalGuard',
  qwen3_guard: 'Chat Completions',
  safety_gateway: 'Safety Review',
}
const detection = {
  open_ai: '服务标记违规、任一分类命中或分类分数达到阈值，均视为命中。',
  type_safe: '任一分类问题的 noul 分数达到阈值即命中。',
  aliyun_guardrails: 'pass 放行，watch 仅记录并标记可疑。block 和 mask 执行命中动作，原文保持不变。',
  safety_gateway: 'block 按命中动作处理；allow 且风险为 suspicious 时仅记录并标记可疑；error 或 unavailable 按渠道故障处理。',
}
type Actions = NonNullable<ModerationChannel['qwenActions']>
const riskOptions = { observe: '仅记录，标记可疑', force_review: '强制复核', block: '拦截，统一处置' }

function QwenDecisions({ channel, next, onChange }: {
  channel: ModerationChannel; next: number; onChange: (actions: Actions) => void
}) {
  const actions = qwenActions(channel)
  return <>
    <div className="grid gap-3 @xl:grid-cols-3">
      <Choice label="Safe · 安全" value={actions.safe} options={{ pass: '按后续条件执行', force_review: '强制复核' }}
        onChange={safe => onChange({ ...actions, safe })} />
      <Choice label="Controversial · 有争议" value={actions.controversial} options={riskOptions}
        onChange={controversial => onChange({ ...actions, controversial })} />
      <Choice label="Unsafe · 不安全" value={actions.unsafe} options={riskOptions}
        onChange={unsafe => onChange({ ...actions, unsafe })} />
    </div>
    <p className="text-[13px] leading-5 text-muted-foreground">
      通过或仅记录后，仍按后续阶段的条件复核或抽检。
      {next >= 0 ? '强制复核会直接进入阶段 ' + (next + 1) + '，跳过可疑与抽检条件。'
        : '要强制复核，请在后续阶段启用至少一个渠道。'}
    </p>
  </>
}

export function ChannelEditor({ channel, savedChannel, change }: {
  channel: ModerationChannel; savedChannel?: ModerationChannel
  change: (patch: Partial<ModerationChannel>) => void
}) {
  const m = channel.config
  const saved = savedChannel?.config
  const update = (patch: Partial<ThirdPartyModerationConfig>) => change({ config: { ...m, ...patch } })
  const ali = m.provider === 'aliyun_guardrails'
  const qwen = m.provider === 'qwen3_guard'
  const safety = m.provider === 'safety_gateway'
  const optionalKey = qwen || safety
  const destinationChanged = saved && (m.provider !== saved.provider || m.baseUrl !== saved.baseUrl)
  const hadKey = saved?.apiKeyConfigured || saved?.aliyunAccessKeyConfigured
  const hasKey = ali ? m.aliyunAccessKeyConfigured : m.apiKeyConfigured
  const setProvider = (config: ThirdPartyModerationConfig) => change(channelProviderPatch(channel, config, savedChannel))
  const apiKeyField = <Field label="API Key" hint={optionalKey ? '无需鉴权时可留空。' : !hasKey ? '启用时必填。' : undefined}>
    <Input aria-label="API Key" type="password" autoComplete="new-password" value={m.apiKey ?? ''}
      placeholder={hasKey ? '已配置，留空保留' : optionalKey ? '选填' : '填写 API Key'}
      onChange={e => update({ apiKey: e.target.value, clearApiKey: false })} />
  </Field>
  const resetConnection = () => {
    if (!saved) return
    setProvider({
      ...m, provider: saved.provider, baseUrl: saved.baseUrl, model: saved.model, aliyunRegion: saved.aliyunRegion,
      apiKey: undefined, clearApiKey: undefined, apiKeyConfigured: saved.apiKeyConfigured,
      aliyunAccessKeyId: undefined, aliyunAccessKeySecret: undefined, clearAliyunAccessKey: undefined,
      aliyunAccessKeyConfigured: saved.aliyunAccessKeyConfigured, aliyunAccessKeyIdMasked: saved.aliyunAccessKeyIdMasked,
      aliyunAccessKeySecretConfigured: saved.aliyunAccessKeySecretConfigured,
    })
  }
  return <>
    <Field label="渠道名称"><Input aria-label="渠道名称" value={channel.name} onChange={e => change({ name: e.target.value })} /></Field>

    <Group title="审核服务" action={(destinationChanged || (hadKey && !hasKey)) &&
      <Button variant="ghost" size="xs" onClick={resetConnection}><RotateCcw />恢复已保存的连接</Button>}>
      <div role="group" aria-label="选择审核服务" className="grid grid-cols-2 gap-2">
        {(Object.keys(providers) as ThirdPartyModerationProvider[]).map(provider => {
          const active = provider === m.provider
          return <button key={provider} type="button" aria-pressed={active} aria-label={providers[provider].name}
            className={cn('relative rounded-lg border px-3 py-2.5 text-left hover:border-primary/60',
              active && 'border-primary bg-primary/5 text-primary')}
            onClick={() => { if (!active) setProvider(changeProvider(m, provider)) }}>
            <span className="block pr-3 text-sm font-semibold">{providers[provider].name}</span>
            <span className="mt-1 hidden break-words text-xs text-muted-foreground @xs:block">{providerHints[provider]}</span>
            {active && <Check className="absolute right-2 top-3 size-4" />}
          </button>
        })}
      </div>
      {hadKey && !hasKey && <Notice warn>
        {destinationChanged ? '更换服务或地址后不会沿用原凭据。' : '已标记清除凭据。'}保存后原凭据将被移除。
      </Notice>}
      {ali ? <>
        <div className="grid gap-4 @lg:grid-cols-2">
          <PresetField label="输入检测服务" value={m.model} options={aliyunServices}
            onChange={model => update({ model })} placeholder="例如 query_security_check_pro"
            hint="可从预设选择，也可直接输入服务名。" />
          <PresetField label="阿里云地域" value={m.aliyunRegion} options={aliyunRegions}
            onChange={aliyunRegion => update(changeAliyunRegion(m, aliyunRegion))} placeholder="例如 us-east-1"
            hint="可从预设选择，也可直接输入地域 ID。" />
        </div>
        <Field label="服务地址（可选）"
          hint="留空时按地域自动生成；填写后将覆盖地域生成的地址，支持自定义 HTTPS 根地址（如 VPC 端点）。更改地址后需重新填写 AccessKey。">
          <Input aria-label="服务地址（可选）" value={m.baseUrl}
            onChange={e => update(changeAliyunDestination(m, e.target.value))}
            placeholder={m.aliyunRegion ? aliyunEndpoint(m.aliyunRegion) : 'https://green-cip.cn-shanghai.aliyuncs.com'} />
        </Field>
        <div className="grid gap-4 @lg:grid-cols-2">
          <Field label="AccessKey ID">
            <Input aria-label="AccessKey ID" value={m.aliyunAccessKeyId ?? ''} autoComplete="off"
              onChange={e => update({ aliyunAccessKeyId: e.target.value, clearAliyunAccessKey: false })}
              placeholder={m.aliyunAccessKeyIdMasked || '填写 AccessKey ID'} />
          </Field>
          <Field label="AccessKey Secret">
            <Input aria-label="AccessKey Secret" type="password" autoComplete="new-password"
              value={m.aliyunAccessKeySecret ?? ''} placeholder={m.aliyunAccessKeySecretConfigured ? '留空保留当前 Secret' : '填写 AccessKey Secret'}
              onChange={e => update({ aliyunAccessKeySecret: e.target.value, clearAliyunAccessKey: false })} />
          </Field>
        </div>
      </> : <>
        <Field label="服务地址" hint="填写服务根地址或以 /v1 结尾的基础地址。更改地址后需要重新填写密钥。">
          <Input aria-label="服务地址" value={m.baseUrl} onChange={e => update(changeDestination(m, e.target.value))}
            placeholder={providers[m.provider].baseUrl} />
        </Field>
        {safety ? apiKeyField : <div className="grid gap-4 @lg:grid-cols-2">
          <Field label="模型" hint={qwen ? '填写自建服务发布的模型名。' : undefined}>
            <Input aria-label="模型" value={m.model} onChange={e => update({ model: e.target.value })} />
          </Field>
          {apiKeyField}
        </div>}
      </>}
      {hasKey && <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="flex items-center gap-1.5 text-xs text-muted-foreground"><KeyRound className="size-3.5" />凭据已配置，留空保留原值</span>
        <Button variant="ghost" size="xs" className="text-destructive" onClick={() => update(ali ? {
          aliyunAccessKeyId: '', aliyunAccessKeySecret: '', clearAliyunAccessKey: true, aliyunAccessKeyIdMasked: '',
          aliyunAccessKeyConfigured: false, aliyunAccessKeySecretConfigured: false,
        } : { apiKey: '', clearApiKey: true, apiKeyConfigured: false })}>{ali ? '清除阿里云凭据' : '清除 API Key'}</Button>
      </div>}
    </Group>
  </>
}

export function ChannelDecisionEditor({ channel, next, change, observeOnly, weighted }: {
  channel: ModerationChannel; next: number; change: (patch: Partial<ModerationChannel>) => void
  observeOnly: boolean; weighted: boolean
}) {
  const m = channel.config
  const ali = m.provider === 'aliyun_guardrails'
  const qwen = m.provider === 'qwen3_guard'
  const safety = m.provider === 'safety_gateway'
  const update = (patch: Partial<ThirdPartyModerationConfig>) => change({ config: { ...m, ...patch } })
  return <>
    <Toggle label="本阶段启用此渠道" checked={m.enabled} onChange={enabled => update({ enabled })} />
    {(weighted || !validChannelWeight(channel.weight)) && <NumberField label="分流权重" min={1} max={1000}
      value={channel.weight} onChange={weight => change({ weight })} />}
    <div className="space-y-4">
      <Scopes label="送审内容" value={m.scopes} onChange={scopes => update({ scopes })}
        hint={m.scopes.length ? '将' + m.scopes.map(scope => scopeNames[scope]).join('、') + '文本合并为整段，一次送审。没有可用文本时跳过。' : undefined} />
      {m.provider === 'qwen3_guard' ? <QwenDecisions channel={channel} next={next} onChange={qwenActions => change({ qwenActions })} /> : <>
        <div className="grid gap-4 @lg:grid-cols-2">
          <Choice label="审核命中后动作" value={m.action} options={{ observe: '仅记录，继续后续审核', block: '拦截，按统一策略处置' }}
            onChange={action => update({ action })} />
          {!ali && !safety && <NumberField label="命中阈值" unit="%" min={1} max={100} value={m.blockThresholdPercent}
            onChange={blockThresholdPercent => update({ blockThresholdPercent })} />}
        </div>
        <p className="text-[13px] leading-5 text-muted-foreground">{detection[m.provider]}</p>
      </>}
      {supportsReviewScore(m.provider) && <>
        <Toggle label="按分数标记可疑" checked={channel.reviewThresholdPercent != null}
          disabled={m.blockThresholdPercent <= 1 && channel.reviewThresholdPercent == null}
          hint="分数达到复核阈值但未命中时，交由后续开启可疑复核的阶段处理。"
          onChange={enabled => change({ reviewThresholdPercent: enabled ? Math.min(m.blockThresholdPercent - 1, 50) : undefined })} />
        {channel.reviewThresholdPercent != null && <NumberField label="复核阈值" unit="%" min={1} max={m.blockThresholdPercent - 1}
          value={channel.reviewThresholdPercent} onChange={reviewThresholdPercent => change({ reviewThresholdPercent })} />}
      </>}
      {observeOnly && <Notice>当前全局仅记录。「拦截」按仅记录处理。{qwen && '强制复核仍会执行。'}</Notice>}
    </div>
    <Disclosure title="调用限制" summary={m.maxInputChars.toLocaleString() + ' 字符 · ' + m.timeoutMs.toLocaleString() + ' 毫秒'}
      open={m.maxInputChars < 1 || m.maxInputChars > maxModerationInputChars || m.timeoutMs < 1 || m.timeoutMs > 30000 || undefined}>
      <div className="grid gap-4 @lg:grid-cols-2">
        <NumberField label="输入上限" unit="字符" min={1} max={maxModerationInputChars} value={m.maxInputChars}
          onChange={maxInputChars => update({ maxInputChars })} />
        <NumberField label="总超时" unit="毫秒" min={1} max={30000} value={m.timeoutMs} onChange={timeoutMs => update({ timeoutMs })} />
      </div>
    </Disclosure>
    <Notice>此处按字符计数，服务商还可能限制单次请求长度。提取失败或超过本渠道的输入上限时返回 HTTP 503。审核服务拒收、超时或无法判定时，按所在阶段的渠道故障设置处理。</Notice>
  </>
}

export function ChannelsPanel({ config, saved, onChange, selected, select, configureStages }: {
  config: RequestScreeningConfig; saved: RequestScreeningConfig; onChange: (next: RequestScreeningConfig) => void
  selected?: string; select: (id?: string) => void; configureStages: () => void
}) {
  const confirm = useConfirm()
  const stages = moderationStages(config)
  const channels = stages.flatMap(stage => stage.channels)
  const stageIndex = stages.findIndex(stage => stage.channels.some(channel => channel.id === selected))
  const editing = channels.find(channel => channel.id === selected)
  const apply = (next: typeof stages) => onChange(replaceStages(config, next))
  const change = (id: string, patch: Partial<ModerationChannel>) => apply(stages.map(stage => ({
    ...stage, channels: stage.channels.map(channel => channel.id === id ? { ...channel, ...patch } : channel),
  })))
  const add = () => {
    const defaults = emptyRuntimeConfig.requestScreening.thirdPartyModeration
    const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
    const channel: ModerationChannel = { id, name: providers[defaults.provider].name, weight: 1, config: { ...defaults } }
    apply(stages.length ? stages.map((stage, index) => index === 0 ? { ...stage, channels: [...stage.channels, channel] } : stage)
      : [newStage(channel)])
    select(id)
  }
  const remove = async (channel: ModerationChannel) => {
    if (!await confirm({ title: '删除渠道「' + channel.name + '」', tone: 'danger', confirmText: '删除渠道',
      message: '保存后删除此渠道的连接、凭据及阶段中的送审判定设置。已有风控记录保留。' })) return
    apply(stages.map(stage => ({ ...stage, channels: stage.channels.filter(item => item.id !== channel.id) }))
      .filter(stage => stage.channels.length > 0))
  }
  if (editing) return <>
    <div className="flex flex-wrap items-center gap-3">
      <Button variant="outline" size="sm" onClick={() => select()}><ArrowLeft />返回渠道列表</Button>
      <span className="min-w-0 flex-1 break-all text-sm font-medium">{editing.name || '未命名渠道'}</span>
    </div>
    <ChannelEditor channel={editing} savedChannel={moderationStages(saved).flatMap(stage => stage.channels).find(channel => channel.id === editing.id)}
      change={patch => change(editing.id, patch)} />
    <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border p-4">
      <span className="text-sm">送审与判定配置于阶段 {stageIndex + 1}</span>
      <Button size="sm" variant="outline" onClick={configureStages}><Settings2 />配置审核阶段</Button>
    </div>
  </>
  return <>
    <div className="flex flex-wrap items-center justify-between gap-3">
      <span className="text-sm font-medium">{channels.length} / 16 个审核渠道</span>
      <Button size="sm" disabled={channels.length >= 16} onClick={add}><Plus />新增审核渠道</Button>
    </div>
    {channels.length === 0 && <Notice>添加审核服务的连接和凭据后，进入审核阶段配置送审与判定。</Notice>}
    {stages.flatMap((stage, index) => stage.channels.map(channel => {
      const problem = channelConnectionProblem(channel)
      return <div key={channel.id} className="flex items-center gap-2 rounded-xl border bg-card p-3">
        <button type="button" aria-label={'编辑渠道 ' + channel.name} onClick={() => select(channel.id)}
          className="flex min-w-0 flex-1 items-center gap-3 text-left">
          <span className="min-w-0 flex-1">
            <span className="flex flex-wrap items-center gap-2 text-sm font-semibold">
              <span className="break-all">{channel.name || '未命名渠道'}</span>
              <Badge>{providers[channel.config.provider].name}</Badge>
              {problem && <Badge tone="warning">待补全</Badge>}
            </span>
            <span className="mt-1 block break-all text-xs leading-5 text-muted-foreground">{channel.config.model || (channel.config.provider === 'safety_gateway' ? providers.safety_gateway.name : '未填写模型')} · 阶段 {index + 1}</span>
          </span>
          <ChevronRight className="size-4 shrink-0 text-muted-foreground" />
        </button>
        <Button size="xs" variant="ghost" aria-label={'删除渠道 ' + channel.name} onClick={() => remove(channel)}><Trash2 /></Button>
      </div>
    }))}
    <Button size="sm" variant="outline" onClick={configureStages}><Settings2 />配置审核阶段</Button>
  </>
}
