import { ArrowDown, ArrowLeft, ArrowUp, ChevronRight, Plus, Trash2 } from 'lucide-react'
import { useConfirm } from '@/components/patterns'
import { Badge, Button, Switch } from '@/components/ui'
import { emptyRuntimeConfig } from '@/lib/runtime-config-defaults'
import { channelProblem, moderationStages, newStage, providers, replaceStages, scopeNames, stageTrigger } from '@/lib/screening-settings'
import type { ModerationChannel, ModerationStage, RequestScreeningConfig } from '@/types/api'
import { Choice, Group, Notice, NumberField, Toggle } from './controls'
import { ChannelEditor } from './moderation'

const defaults = emptyRuntimeConfig.requestScreening.thirdPartyModeration
type StagePatch = (patch: Partial<ModerationStage>) => void

function StageSettings({ stage, update }: { stage: ModerationStage; update: StagePatch }) {
  const { mode, samplePercent, includeSuspicious } = stage
  return <>
    <div className="grid items-start gap-4 @lg:grid-cols-2">
      <Choice label="渠道调用方式" value={mode} options={{ parallel: '并行全检', weighted: '按权重分流' }}
        onChange={mode => update({ mode })} hint={mode === 'parallel'
          ? '同时调用所有启用渠道，按各渠道实际调用计费。' : '每次只选一个启用渠道。在渠道内设置权重。'} />
      <NumberField label={includeSuspicious ? '其余请求抽检比例' : '请求抽检比例'} unit="%" min={includeSuspicious ? 0 : 1}
        max={100} value={samplePercent} onChange={samplePercent => update({ samplePercent })}
        hint={includeSuspicious ? '设为 0 只复核可疑，100 复核全部。' : '设为 100 检查全部请求。'} />
    </div>
    <Toggle label="可疑请求全部复核" checked={includeSuspicious}
      onChange={v => update({ includeSuspicious: v, samplePercent: v ? samplePercent : samplePercent || 100 })}
      hint="此前的仅记录命中、可疑分类和达到复核阈值的请求都进入本阶段，其他请求按比例抽检。" />
    <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
      快速设置
      <Button size="xs" variant="outline" onClick={() => update({ includeSuspicious: false, samplePercent: 100 })}>全量</Button>
      <Button size="xs" variant="outline" onClick={() => update({ includeSuspicious: true, samplePercent: 0 })}>仅可疑</Button>
      <Button size="xs" variant="outline" onClick={() => update({ includeSuspicious: true, samplePercent: 5 })}>可疑 + 其余 5%</Button>
    </div>
  </>
}

function ChannelRow({ channel, totalWeight, legacy, edit, toggle, remove }: {
  channel: ModerationChannel; totalWeight?: number; legacy: boolean
  edit: () => void; toggle: (enabled: boolean) => void; remove: () => void
}) {
  const { config: m, name } = channel
  const problem = channelProblem(channel)
  const share = m.enabled && totalWeight ? (100 * channel.weight / totalWeight).toLocaleString(undefined, { maximumFractionDigits: 2 }) + '%' : ''
  return <div className="flex items-center gap-2 rounded-lg border px-2.5 py-2 hover:border-primary/50">
    <Switch aria-label={'启用渠道 ' + name} checked={m.enabled} disabled={legacy && !m.enabled} onCheckedChange={toggle} />
    <button type="button" className="flex min-w-0 flex-1 items-center gap-1 text-left" onClick={edit} aria-label={'编辑渠道 ' + name}>
      <span className="min-w-0 flex-1">
        <span className="flex flex-wrap items-center gap-1.5 text-sm font-semibold">
          <span className="break-all">{name || '未命名渠道'}</span>
          {problem ? <Badge tone="warning">待补全</Badge> : !m.enabled ? <Badge>已关闭</Badge> :
            <Badge tone={m.action === 'observe' ? 'info' : 'primary'}>{m.action === 'observe' ? '仅记录' : '拦截'}</Badge>}
          {share && <span className="text-xs tabular-nums text-primary">{share}</span>}
        </span>
        <span className="mt-1 block break-words text-xs leading-5 text-muted-foreground">
          {name !== providers[m.provider].name && providers[m.provider].name + ' · '}
          {m.scopes.map(s => scopeNames[s]).join('、') || '未选内容'}
          {totalWeight != null && ' · 权重 ' + channel.weight}
        </span>
      </span>
      <ChevronRight className="size-4 shrink-0 text-muted-foreground" />
    </button>
    <Button variant="ghost" size="xs" className="text-muted-foreground hover:text-destructive" onClick={remove}
      aria-label={'移除渠道 ' + name}><Trash2 /></Button>
  </div>
}

export function ModerationPanel({ config, saved, onChange, selected, select, paused }: {
  config: RequestScreeningConfig; saved: RequestScreeningConfig; onChange: (next: RequestScreeningConfig) => void
  selected?: string; select: (id?: string) => void; paused: boolean
}) {
  const confirm = useConfirm()
  const stages = moderationStages(config)
  const channels = stages.flatMap(s => s.channels)
  const active = channels.filter(c => c.config.enabled).length
  const legacy = !config.globalPolicy
  const index = stages.findIndex(s => s.channels.some(c => c.id === selected))
  const editing = channels.find(c => c.id === selected)
  const apply = (next: ModerationStage[]) => onChange(replaceStages(config, next))
  const update = (i: number, patch: Partial<ModerationStage>) => apply(stages.map((s, idx) => idx === i ? { ...s, ...patch } : s))
  const change = (i: number, id: string, patch: Partial<ModerationChannel>) =>
    update(i, { channels: stages[i].channels.map(c => c.id === id ? { ...c, ...patch } : c) })
  const move = (i: number, to: number) => {
    const next = [...stages]
    next.splice(to, 0, ...next.splice(i, 1))
    apply(next)
  }
  const add = (i?: number) => {
    const id = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
    const channel = { id, name: providers[defaults.provider].name, weight: 1, config: { ...defaults } }
    if (i === undefined) apply([...stages, newStage(channel)])
    else update(i, { channels: [...stages[i].channels, channel] })
    select(id)
  }
  const remove = async (i: number, channel: ModerationChannel) => {
    const remaining = stages[i].channels.filter(c => c.id !== channel.id)
    const effect = channels.length === 1 ? '移除后将关闭模型审核。' : !remaining.length ? '该阶段将一并移除。' : ''
    if (!await confirm({ title: '移除渠道「' + channel.name + '」', tone: 'danger',
      message: effect + '保存后清除该渠道的连接和凭据，保留已有审查记录。', confirmText: '移除渠道' })) return
    if (remaining.length) update(i, { channels: remaining })
    else apply(stages.filter((_, idx) => idx !== i))
  }
  if (editing) return <>
    <div className="flex flex-wrap items-center gap-3">
      <Button variant="outline" size="sm" onClick={() => select()}><ArrowLeft />返回审核流程</Button>
      <span className="min-w-0 flex-1 break-all text-sm font-medium">阶段 {index + 1} · {editing.name || '未命名渠道'}</span>
    </div>
    <ChannelEditor channel={editing} saved={moderationStages(saved).flatMap(s => s.channels).find(c => c.id === editing.id)?.config}
      change={patch => change(index, editing.id, patch)} paused={paused} legacy={legacy}
      observeOnly={!!config.observeOnly} weighted={stages[index].mode === 'weighted'} />
  </>

  return <>
    <div className="flex flex-wrap items-center justify-between gap-2">
      <span className="text-sm font-medium">{stages.length} / 8 个阶段 · {active} / {channels.length} 个渠道启用</span>
      <Button size="sm" disabled={stages.length >= 8 || channels.length >= 16} onClick={() => add()}><Plus />新增阶段</Button>
    </div>
    <p className="text-[13px] leading-5 text-muted-foreground">
      本地规则通过后，按顺序执行各阶段。要节省调用，可先用自建模型全量审核，第二阶段只复核可疑请求。
      {config.observeOnly ? '全局仅记录时，命中后继续后续审核。' : '任一渠道拦截，后续阶段停止。'}
    </p>
    {legacy ? <Notice warn>请先回到总览配置账号池范围，再启用模型审核。</Notice>
      : paused ? <Notice>当前没有受检的账号池。启用检查范围后才会送审。</Notice>
        : !active && <Notice>模型审核已关闭。添加并启用渠道后才会发送请求。</Notice>}
    {stages.map((stage, i) => {
      const weight = stage.channels.reduce((sum, c) => sum + (c.config.enabled ? c.weight : 0), 0)
      return <Group key={stage.channels[0].id} title={'阶段 ' + (i + 1)} action={
        <div className="flex flex-wrap items-center gap-1.5">
          <Badge tone={weight ? 'primary' : 'neutral'}>{weight ? stageTrigger(stage) : '未启用'}</Badge>
          {stages.length > 1 && <>
            <Button variant="ghost" size="xs" disabled={i === 0} aria-label={'上移阶段 ' + (i + 1)} onClick={() => move(i, i - 1)}><ArrowUp /></Button>
            <Button variant="ghost" size="xs" disabled={i === stages.length - 1} aria-label={'下移阶段 ' + (i + 1)} onClick={() => move(i, i + 1)}><ArrowDown /></Button>
          </>}
        </div>}>
        <StageSettings stage={stage} update={patch => update(i, patch)} />
        <div className="space-y-2 border-t pt-3">
          <div className="flex items-center justify-between gap-2">
            <span className="text-sm font-medium">审核渠道</span>
            <Button size="xs" variant="outline" disabled={channels.length >= 16} onClick={() => add(i)}><Plus />添加渠道</Button>
          </div>
          {stage.channels.map(c => <ChannelRow key={c.id} channel={c} totalWeight={stage.mode === 'weighted' ? weight : undefined}
            edit={() => select(c.id)} toggle={enabled => change(i, c.id, { config: { ...c.config, enabled } })}
            legacy={legacy} remove={() => remove(i, c)} />)}
        </div>
      </Group>
    })}
    <p className="text-xs leading-5 text-muted-foreground">最多 8 个阶段、合计 16 个渠道。每次请求重试时复用审核结果。审核异常时返回 503，记录异常并停止转池。</p>
  </>
}
