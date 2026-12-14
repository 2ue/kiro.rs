import { Check, KeyRound, RotateCcw } from 'lucide-react'
import { Button, Input } from '@/components/ui'
import { changeDestination, changeProvider, providers, scopeNames, supportsReviewScore } from '@/lib/screening-settings'
import { cn } from '@/lib/utils'
import type { ModerationChannel, ThirdPartyModerationConfig, ThirdPartyModerationProvider } from '@/types/api'
import { Choice, Disclosure, Field, Group, Notice, NumberField, Scopes, Toggle } from './controls'

const providerHints = {
  open_ai: 'Moderations',
  type_safe: 'System One',
  aliyun_guardrails: 'MultiModalGuard',
  qwen3_guard: 'Chat Completions',
}
const detection = {
  open_ai: '服务标记违规、任一分类命中或分类分数达到阈值，均视为命中。',
  type_safe: '任一分类问题的 noul 分数达到阈值即命中。',
  aliyun_guardrails: 'pass 放行，watch 仅记录。block 和 mask 使用下面的命中动作，原文保持不变。',
  qwen3_guard: 'Safe、Controversial、Unsafe 分别按 0%、50%、100% 计分，达到阈值即命中。',
}
const aliyunServices = ['query_security_check_pro', 'query_security_check', 'query_security_check_cb']

export function ChannelEditor({ channel, saved, change, legacy, paused, observeOnly, weighted }: {
  channel: ModerationChannel; saved?: ThirdPartyModerationConfig
  change: (patch: Partial<ModerationChannel>) => void; legacy: boolean; paused: boolean; observeOnly: boolean; weighted: boolean
}) {
  const m = channel.config
  const update = (patch: Partial<ThirdPartyModerationConfig>) => change({ config: { ...m, ...patch } })
  const ali = m.provider === 'aliyun_guardrails'
  const qwen = m.provider === 'qwen3_guard'
  const destinationChanged = saved && (m.provider !== saved.provider || m.baseUrl !== saved.baseUrl)
  const hadKey = saved?.apiKeyConfigured || saved?.aliyunAccessKeyConfigured
  const hasKey = ali ? m.aliyunAccessKeyConfigured : m.apiKeyConfigured
  const setProvider = (next: ThirdPartyModerationConfig) => {
    const provider = providers[next.provider]
    change({
      name: channel.name === providers[m.provider].name ? provider.name : channel.name,
      config: next,
      reviewThresholdPercent: supportsReviewScore(next.provider) ? channel.reviewThresholdPercent : undefined,
    })
  }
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
    <div className="space-y-3 rounded-xl border bg-card p-4">
      <Toggle label="启用渠道" checked={m.enabled} disabled={legacy && !m.enabled} onChange={enabled => update({ enabled })} />
      <div className={cn('grid gap-4', weighted && '@lg:grid-cols-[2fr_1fr]')}>
        <Field label="渠道名称"><Input aria-label="渠道名称" value={channel.name} onChange={e => change({ name: e.target.value })} /></Field>
        {weighted && <NumberField label="分流权重" min={1} max={1000} value={channel.weight} onChange={weight => change({ weight })} />}
      </div>
      {legacy ? <Notice warn>先回到总览配置账号池范围，再启用第三方审核。</Notice>
        : paused ? <Notice>当前没有受检的账号池。可以预先配置，启用检查范围后才会送审。</Notice>
          : !m.enabled && <Notice>可以先填写并保存参数，启用后才会发出请求。</Notice>}
    </div>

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
        <div className="grid gap-4 @lg:grid-cols-[1.5fr_1fr]">
          <Choice label="输入检测服务" value={m.model} onChange={model => update({ model })}
            options={Object.fromEntries(aliyunServices.map(name => [name, name]))} />
          <Choice label="阿里云地域" value={m.aliyunRegion} onChange={aliyunRegion => update({ aliyunRegion })}
            options={{ 'cn-shanghai': '上海', 'cn-beijing': '北京', 'cn-shenzhen': '深圳', 'ap-southeast-1': '新加坡' }} />
        </div>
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
        <Notice warn>每 2,000 个字符分块检测，长文本可能产生多次调用费用。全部分块共用一次超时设置。</Notice>
      </> : <>
        <Field label="服务地址" hint="填写服务根地址或以 /v1 结尾的基础地址。更改地址后需要重新填写密钥。">
          <Input aria-label="服务地址" value={m.baseUrl} onChange={e => update(changeDestination(m, e.target.value))}
            placeholder={providers[m.provider].baseUrl} />
        </Field>
        <div className="grid gap-4 @lg:grid-cols-2">
          <Field label="模型" hint={qwen ? '填写自建服务发布的模型名。' : undefined}>
            <Input aria-label="模型" value={m.model} onChange={e => update({ model: e.target.value })} />
          </Field>
          <Field label="API Key" hint={qwen ? '无需鉴权时可留空。' : !hasKey ? '启用时必填。' : undefined}>
            <Input aria-label="API Key" type="password" autoComplete="new-password" value={m.apiKey ?? ''}
              placeholder={hasKey ? '已配置，留空保留' : qwen ? '选填' : '填写 API Key'}
              onChange={e => update({ apiKey: e.target.value, clearApiKey: false })} />
          </Field>
        </div>
      </>}
      {hasKey && <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="flex items-center gap-1.5 text-xs text-muted-foreground"><KeyRound className="size-3.5" />凭据已配置，留空保留原值</span>
        <Button variant="ghost" size="xs" className="text-destructive" onClick={() => update(ali ? {
          aliyunAccessKeyId: '', aliyunAccessKeySecret: '', clearAliyunAccessKey: true, aliyunAccessKeyIdMasked: '',
          aliyunAccessKeyConfigured: false, aliyunAccessKeySecretConfigured: false,
        } : { apiKey: '', clearApiKey: true, apiKeyConfigured: false })}>{ali ? '清除阿里云凭据' : '清除 API Key'}</Button>
      </div>}
    </Group>

    <Group title="送审与判定">
      <Scopes label="送审内容" value={m.scopes} onChange={scopes => update({ scopes })}
        hint={m.scopes.length ? '仅发送所选的' + m.scopes.map(scope => scopeNames[scope]).join('、') + '文本。没有可用文本时跳过。' : undefined} />
      <div className="grid gap-4 @lg:grid-cols-2">
        <Choice label="审核命中后动作" value={m.action} options={{ observe: '仅记录，继续后续审核', block: '拦截，按统一策略处置' }}
          onChange={action => update({ action })} />
        {!ali && <NumberField label="命中阈值" unit="%" min={1} max={100} value={m.blockThresholdPercent}
          onChange={blockThresholdPercent => update({ blockThresholdPercent })} />}
      </div>
      <p className="text-[13px] leading-5 text-muted-foreground">{detection[m.provider]}</p>
      {supportsReviewScore(m.provider) && <>
        <Toggle label="按分数标记可疑" checked={channel.reviewThresholdPercent != null}
          disabled={m.blockThresholdPercent <= 1 && channel.reviewThresholdPercent == null}
          hint="分数达到复核阈值但未命中时，交由后续开启可疑复核的阶段处理。"
          onChange={enabled => change({ reviewThresholdPercent: enabled ? Math.min(m.blockThresholdPercent - 1, 50) : undefined })} />
        {channel.reviewThresholdPercent != null && <NumberField label="复核阈值" unit="%" min={1} max={m.blockThresholdPercent - 1}
          value={channel.reviewThresholdPercent} onChange={reviewThresholdPercent => change({ reviewThresholdPercent })} />}
      </>}
      {observeOnly && <Notice>当前全局仅记录。该渠道命中后保留记录并继续后续审核。</Notice>}
    </Group>
    <Disclosure title="调用限制" summary={m.maxInputChars.toLocaleString() + ' 字符 · ' + m.timeoutMs.toLocaleString() + ' 毫秒'}
      open={m.maxInputChars < 1 || m.maxInputChars > 64000 || m.timeoutMs < 1 || m.timeoutMs > 30000 || undefined}>
      <div className="grid gap-4 @lg:grid-cols-2">
        <NumberField label="输入上限" unit="字符" min={1} max={64000} value={m.maxInputChars}
          onChange={maxInputChars => update({ maxInputChars })} />
        <NumberField label="总超时" unit="毫秒" min={1} max={30000} value={m.timeoutMs} onChange={timeoutMs => update({ timeoutMs })} />
      </div>
    </Disclosure>
    <Notice>超出输入上限、服务异常或无法判定时返回 HTTP 503，不截断文本，也不转池。选择「仅记录」时同样适用。</Notice>
  </>
}
