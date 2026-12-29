import { useEffect, useRef, useState } from 'react'
import { ArrowDown, ArrowUp, ChevronDown, Settings2, Trash2 } from 'lucide-react'
import { useConfirm } from '@/components/patterns'
import { Badge, Button, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui'
import {
  changeStageAudience, channelProblem, historyReviewProblem, moderationStages, moveItem, newStage, nextEnabledStage,
  providers, qwenSummary, relocateModerationChannel, removeModerationStage, replaceStages, scopeNames, stageAudience, stageAudiences, stageTrigger,
} from '@/lib/screening-settings'
import type { ModerationChannel, ModerationStage, RequestScreeningConfig } from '@/types/api'
import { Choice, Field, Group, Notice, NumberField, Toggle } from './controls'
import { ChannelDecisionEditor } from './moderation'

type StagePatch = (patch: Partial<ModerationStage>) => void

const modeHints = {
  parallel: '同时调用所有启用渠道，等全部返回。任一渠道故障时按所选策略处理。',
  weighted: '跳过停用和无文本渠道，按权重选一个渠道整段送审。该渠道故障时执行所选策略。',
  failover: '从上到下跳过停用和无文本渠道。首个通过、可疑或命中结果结束本阶段。故障时尝试备用，耗尽后执行故障策略。',
}

function SampleRate({ label, value, update }: { label: string; value: number; update: StagePatch }) {
  const [draft, setDraft] = useState('')
  const invalid = !Number.isInteger(value) || value < 1 || value > 99
  return <Field label={label} hint={invalid && <span className="text-destructive">请输入 1 至 99 的整数。其余情况请选择「全量」或「仅可疑」。</span>}>
    <span className="relative block">
      <Input type="number" min={1} max={99} step={1} className="pr-9" aria-invalid={invalid} aria-label={label}
        value={Number.isNaN(value) ? draft : value} onChange={event => {
          const input = event.currentTarget
          setDraft(input.value)
          // Zero and 100 select other audiences, so keep incomplete edits local.
          update({ samplePercent: input.validity.valid ? input.valueAsNumber : NaN })
        }} />
      <span className="pointer-events-none absolute inset-y-0 right-3 flex items-center text-xs text-muted-foreground">%</span>
    </span>
  </Field>
}

function HistoryReview({ stage, update }: { stage: ModerationStage; update: StagePatch }) {
  const { historyReview: history, samplePercent } = stage
  const minPercent = Number.isInteger(samplePercent) ? samplePercent + 1 : 1
  return <div className="space-y-3 rounded-lg bg-muted/40 p-3">
    <Toggle label="按历史风险提高抽检比例" checked={!!history}
      hint="仅统计同一 Key、可靠下游用户及会话的历史风险。同一请求命中多次只计一次。"
      onChange={enabled => update({ historyReview: enabled
        ? { windowMinutes: 60, minRequests: 1, samplePercent: 100, includeUpstream: false }
        : undefined })} />
    {history && <>
      <div className="grid items-start gap-3 @lg:grid-cols-3">
        <NumberField label="统计窗口" unit="分钟" min={1} max={1440} value={history.windowMinutes}
          onChange={windowMinutes => update({ historyReview: { ...history, windowMinutes } })} />
        <NumberField label="风险请求数" unit="次" min={1} max={100} value={history.minRequests}
          onChange={minRequests => update({ historyReview: { ...history, minRequests } })} />
        <NumberField label="提高至" unit="%" min={minPercent} max={100} value={history.samplePercent}
          onChange={samplePercent => update({ historyReview: { ...history, samplePercent } })} />
      </div>
      <Toggle label="计入可信上游风险" checked={history.includeUpstream}
        onChange={includeUpstream => update({ historyReview: { ...history, includeUpstream } })} />
      {!historyReviewProblem(stage) && <p className="text-xs leading-5 text-muted-foreground">
        近 {history.windowMinutes} 分钟内至少 {history.minRequests} 次风险请求时，本阶段抽检比例提高至 {history.samplePercent}%。
        缺少可靠标识时沿用基础比例，历史查询失败时按提高后的比例抽检。
      </p>}
    </>}
  </div>
}

function StageSettings({ stage, index, next, update }: {
  stage: ModerationStage; index: number; next: number; update: StagePatch
}) {
  const { mode, samplePercent, onFailure = 'reject' } = stage
  const audience = stageAudience(stage)
  const audienceHints = {
    all: index === 0 ? '本地未拦截的请求全部进入。' : '前面未拦截的请求全部进入，包括已通过和仅记录的请求。',
    suspicious: '此前命中「仅记录」规则、渠道或被标记为可疑的请求全部复核，其他请求基础抽检比例为 0%。',
    mixed: '此前仅记录的命中和可疑结果全部复核，其他请求按比例抽检。',
    sample: '对所有请求使用同一基础抽检比例，包括可疑请求。',
  }
  const failureHints = {
    reject: '记录故障并终止请求，返回 HTTP 503。默认策略。',
    allow: '记录故障，后续阶段按原条件执行。没有后续审核时发往原定上游。',
    next_stage: next >= 0 ? '记录故障，强制进入阶段 ' + (next + 1) + '，跳过可疑与抽检条件。若无可审文本，执行目标阶段的故障策略。'
      : '请在后续阶段启用至少一个渠道。故障时跳过可疑与抽检条件，强制送审。',
  }
  return <>
    <div className="grid items-start gap-3 @lg:grid-cols-[2fr_1fr]">
      <Choice label="进入本阶段的请求" value={audience} options={stageAudiences}
        onChange={choice => update(changeStageAudience(stage, choice))} hint={audienceHints[audience]} />
      {(audience === 'mixed' || audience === 'sample') &&
        <SampleRate label={audience === 'mixed' ? '其余请求抽检比例' : '请求抽检比例'} value={samplePercent} update={update} />}
    </div>
    {audience !== 'all' && <HistoryReview stage={stage} update={update} />}
    <div className="grid items-start gap-4 @lg:grid-cols-2">
      <Choice label="渠道调用方式" value={mode}
        options={{ parallel: '并行全检', weighted: '按权重分流', failover: '按顺序主备' }}
        onChange={mode => update({ mode })} hint={modeHints[mode] +
          (mode === 'parallel' && onFailure !== 'reject' ? '已有明确拦截时优先执行命中处置。' : '')} />
      <Choice label="渠道故障时" value={onFailure}
        options={{ reject: '拒绝请求（503）', allow: '记录并放过本阶段', next_stage: '强制转下一阶段' }}
        onChange={onFailure => update({ onFailure })} hint={failureHints[onFailure]} />
    </div>
  </>
}

function StageChannel({ channel, stageIndex, stages, totalWeight, next, observeOnly, change, relocate, manageChannels, selected, order }: {
  channel: ModerationChannel; stageIndex: number; stages: ModerationStage[]; totalWeight?: number
  next: number; observeOnly: boolean; change: (patch: Partial<ModerationChannel>) => void
  relocate: (target: number) => void; manageChannels: (id?: string) => void
  selected: boolean
  order?: { index: number; length: number; primary: number; move: (to: number) => void }
}) {
  const { config: m, name } = channel
  const problem = channelProblem(channel, next)
  const qwen = m.provider === 'qwen3_guard'
  const share = m.enabled && totalWeight ? (100 * channel.weight / totalWeight).toLocaleString(undefined, { maximumFractionDigits: 2 }) + '%' : ''
  const observe = m.action === 'observe' || observeOnly
  const channelRef = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (selected) channelRef.current?.scrollIntoView({ block: 'nearest' })
  }, [selected])
  return <div ref={channelRef} className="rounded-xl border bg-card">
    <details className="group/channel" open={problem || selected ? true : undefined}>
      <summary className="flex cursor-pointer list-none items-center gap-3 px-3 py-3 marker:hidden [&::-webkit-details-marker]:hidden">
        <span className="min-w-0 flex-1">
          <span className="flex flex-wrap items-center gap-1.5 text-sm font-semibold">
            <span className="break-all">{name || '未命名渠道'}</span>
            {problem ? <Badge tone="warning">待补全</Badge> : !m.enabled ? <Badge>已关闭</Badge> :
              qwen ? <Badge tone="info">三级判定</Badge> : <Badge tone={observe ? 'info' : 'primary'}>{observe ? '仅记录' : '拦截'}</Badge>}
            {share && <span className="text-xs tabular-nums text-primary">{share}</span>}
          </span>
          <span className="mt-1 block break-words text-xs leading-5 text-muted-foreground">
            {order && m.enabled && <strong className="text-foreground">{order.index === order.primary ? '主用' : '备用'} · </strong>}
            {name !== providers[m.provider].name && providers[m.provider].name + ' · '}
            {m.scopes.map(scope => scopeNames[scope]).join('、') || '未选内容'}
            {totalWeight != null && ' · 权重 ' + channel.weight}
            {qwen && <span className="block">{qwenSummary(channel, observeOnly)}</span>}
          </span>
        </span>
        <ChevronDown className="size-4 shrink-0 text-muted-foreground transition-transform group-open/channel:rotate-180" />
      </summary>
      <div className="space-y-4 border-t p-3 sm:p-4">
        <div className="flex justify-end">
          <Button variant="ghost" size="xs" onClick={() => manageChannels(channel.id)}><Settings2 />连接设置</Button>
        </div>
        {stages.length > 1 && <Choice label={'渠道「' + (name || '未命名渠道') + '」所属阶段'} value={String(stageIndex)}
          options={Object.fromEntries(stages.map((_, index) => [String(index), '阶段 ' + (index + 1)]))}
          onChange={value => relocate(Number(value))}
          hint={stages[stageIndex].channels.length === 1 ? '移走后，本阶段会随之移除，其余阶段按顺序重新编号。' : undefined} />}
        <Group title="送审内容" hint="送审范围在连接设置里；这里控制媒体内容与并发。">
          <Choice label="媒体内容" value={m.mediaMode || 'strip'}
            options={{ strip: '剥离媒体（仅文本送审）', placeholder: '保留媒体占位标记' }}
            onChange={value => change({ config: { ...m, mediaMode: value } })}
            hint="剥离后图片不进入审核；占位模式会让渠道看到媒体存在及其类型与大小。" />
          <NumberField label="同时审核上限" min={0} max={10000} value={m.maxConcurrent ?? 0}
            onChange={value => change({ config: { ...m, maxConcurrent: value } })}
            hint="0 = 不限。达到上限的请求跳过本渠道，自动溢出到其他渠道，不排队。" />
        </Group>
        <ChannelDecisionEditor channel={channel} next={next} change={change} observeOnly={observeOnly} weighted={totalWeight != null} />
      </div>
    </details>
    {order && order.length > 1 && <div className="flex items-center justify-end gap-1 border-t px-3 py-2">
      <Button variant="ghost" size="xs" aria-label={'上移渠道 ' + name} disabled={order.index === 0}
        onClick={() => order.move(order.index - 1)}><ArrowUp />上移</Button>
      <Button variant="ghost" size="xs" aria-label={'下移渠道 ' + name} disabled={order.index === order.length - 1}
        onClick={() => order.move(order.index + 1)}><ArrowDown />下移</Button>
    </div>}
  </div>
}

export function ModerationPanel({ config, onChange, paused, manageChannels, selectedChannel }: {
  config: RequestScreeningConfig; onChange: (next: RequestScreeningConfig) => void
  paused: boolean; manageChannels: (id?: string) => void
  selectedChannel?: string
}) {
  const confirm = useConfirm()
  const stages = moderationStages(config)
  const channels = stages.flatMap(stage => stage.channels)
  const active = channels.filter(channel => channel.config.enabled).length
  const legacy = !config.globalPolicy
  const apply = (next: ModerationStage[]) => onChange(replaceStages(config, next))
  const update = (index: number, patch: Partial<ModerationStage>) =>
    apply(stages.map((stage, current) => current === index ? { ...stage, ...patch } : stage))
  const change = (index: number, id: string, patch: Partial<ModerationChannel>) =>
    update(index, { channels: stages[index].channels.map(channel => channel.id === id ? { ...channel, ...patch } : channel) })
  const movable = stages.flatMap((stage, index) => stage.channels.length > 1
    ? stage.channels.map(channel => ({ channel, index })) : [])
  const addStage = (id: string) => {
    const source = movable.find(item => item.channel.id === id)
    if (!source || stages.length >= 8) return
    apply([
      ...stages.map((stage, index) => index === source.index
        ? { ...stage, channels: stage.channels.filter(channel => channel.id !== id) } : stage),
      newStage(source.channel),
    ])
  }
  const removeStage = async (index: number) => {
    if (stages.length < 2) return
    const target = index < stages.length - 1 ? index + 1 : index - 1
    const names = stages[index].channels.map(channel => '「' + (channel.name || '未命名渠道') + '」').join('、')
    if (!await confirm({
      title: '删除阶段 ' + (index + 1), tone: 'danger', confirmText: '删除阶段并保留渠道',
      message: names + ' 将追加到当前阶段 ' + (target + 1) + '，保留连接、凭据和各渠道的送审判定配置。' +
        '保存后将使用目标阶段的进入条件、渠道调用方式和故障策略。被删除阶段的这些设置会移除，其余阶段按顺序重新编号。',
    })) return
    apply(removeModerationStage(stages, index))
  }

  return <>
    <div className="flex flex-wrap items-center justify-between gap-2">
      <span className="text-sm font-medium">{stages.length} / 8 个阶段 · {active} / {channels.length} 个渠道启用</span>
      <Button size="sm" variant="outline" onClick={() => manageChannels()}><Settings2 />管理审核渠道</Button>
    </div>
    {legacy ? <Notice warn>请先回到总览配置账号池范围，再启用模型审核。</Notice>
      : paused ? <Notice>当前没有受检的账号池。启用检查范围后才会送审。</Notice>
        : !active && <Notice>{channels.length ? '请展开下方阶段中的渠道，开启「本阶段启用此渠道」。'
          : '请先在审核渠道中添加连接，再到审核阶段启用渠道。'}</Notice>}
    {stages.length === 1 && <p className="text-xs leading-5 text-muted-foreground">
      唯一阶段用于保留渠道配置。暂停送审可关闭阶段中的渠道，删除连接请前往审核渠道列表。
    </p>}
    <div className="flex flex-wrap items-center gap-3 rounded-xl border bg-card p-4">
      <span className="min-w-0 flex-1 text-[13px] leading-5 text-muted-foreground">
        {channels.length === 0 ? '先配置审核渠道，再安排审核阶段。'
          : movable.length === 0 ? '请先在审核渠道中增加渠道，再将其安排到新阶段。'
            : '选择现有渠道移到新阶段，连接、凭据和判定配置会一同保留。'}
      </span>
      <Select value="" disabled={stages.length >= 8 || !movable.length} onValueChange={addStage}>
        <SelectTrigger size="sm" aria-label="选择渠道新增审核阶段" className="w-auto min-w-36"><SelectValue placeholder="新增审核阶段" /></SelectTrigger>
        <SelectContent className="max-w-[calc(100vw-2rem)]">
          {movable.map(({ channel, index }) => <SelectItem key={channel.id} value={channel.id}>
            {channel.name || '未命名渠道'} · 阶段 {index + 1}
          </SelectItem>)}
        </SelectContent>
      </Select>
    </div>
    {stages.map((stage, index) => {
      const weight = stage.channels.reduce((sum, channel) => sum + (channel.config.enabled ? channel.weight : 0), 0)
      const primary = stage.channels.findIndex(channel => channel.config.enabled)
      const next = nextEnabledStage(stages, index)
      const key = stage.channels.map(channel => channel.id).sort().join(',')
      return <Group key={key} title={'阶段 ' + (index + 1)} action={
        <div className="flex flex-wrap items-center gap-1.5">
          <Badge tone={weight ? 'primary' : 'neutral'}>{weight ? stageTrigger(stage) : '未启用'}</Badge>
          <Button variant="ghost" size="xs" disabled={index === 0} aria-label={'上移阶段 ' + (index + 1)}
            onClick={() => apply(moveItem(stages, index, index - 1))}><ArrowUp /></Button>
          <Button variant="ghost" size="xs" disabled={index === stages.length - 1} aria-label={'下移阶段 ' + (index + 1)}
            onClick={() => apply(moveItem(stages, index, index + 1))}><ArrowDown /></Button>
          <Button variant="ghost" size="xs" className="text-muted-foreground hover:text-destructive"
            disabled={stages.length === 1} aria-label={'删除阶段 ' + (index + 1)}
            title={stages.length === 1 ? '唯一阶段用于保留渠道配置，可关闭渠道或前往审核渠道列表删除连接' : undefined}
            onClick={() => removeStage(index)}><Trash2 /></Button>
        </div>}>
        <StageSettings stage={stage} index={index} next={next} update={patch => update(index, patch)} />
        <div className="space-y-3 border-t pt-3">
          <h5 className="text-sm font-medium">送审与判定</h5>
          {stage.channels.map((channel, position) => <StageChannel key={channel.id} channel={channel} stageIndex={index}
            selected={channel.id === selectedChannel}
            stages={stages} next={next} totalWeight={stage.mode === 'weighted' ? weight : undefined}
            change={patch => change(index, channel.id, patch)} observeOnly={!!config.observeOnly}
            relocate={target => apply(relocateModerationChannel(stages, channel.id, target))}
            manageChannels={manageChannels}
            order={stage.mode === 'failover' ? {
              index: position, length: stage.channels.length, primary,
              move: target => update(index, { channels: moveItem(stage.channels, position, target) }),
            } : undefined} />)}
        </div>
      </Group>
    })}
    <p className="text-xs leading-5 text-muted-foreground">最多 8 个阶段、合计 16 个渠道。仅记录的命中会标记可疑，后续通过仍保留标记。输入提取失败或超限时固定返回 503。</p>
  </>
}
