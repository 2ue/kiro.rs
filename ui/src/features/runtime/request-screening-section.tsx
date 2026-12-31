import { useRef, useState, type ReactNode } from 'react'
import { Link, useSearchParams } from 'react-router-dom'
import {
  ArrowDown, ArrowRight, Check, ChevronRight, CircleCheck, CircleStop, Cloud, Coins, ExternalLink,
  FlaskConical, RotateCcw, Save, Server, Settings2, ShieldCheck,
} from 'lucide-react'
import { useConfirm } from '@/components/patterns'
import {
  Badge, Button, Checkbox, Sheet, SheetBody, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle, Spinner, Switch,
} from '@/components/ui'
import { changeGlobalScreeningPolicy, defaultGlobalScreeningPolicy } from '@/lib/request-screening-policy'
import { emptyRuntimeConfig } from '@/lib/runtime-config-defaults'
import {
  feeSummary, moderationStages, panelNames, protectionSettings, screeningProblem, screeningSummary, stageSummary,
  type ScreeningPanel,
} from '@/lib/screening-settings'
import { cn } from '@/lib/utils'
import type { GlobalScreeningPolicy, RequestScreeningConfig, RuntimeConfig, SessionProtectionConfig } from '@/types/api'
import { FeePanel, ProtectionPanel, ResponsePanel } from './screening/actions'
import { Notice } from './screening/controls'
import { ModerationPanel } from './screening/stages'
import { ChannelsPanel } from './screening/moderation'
import { initialSample } from './screening/rule-tools'
import { RulePreview, RulesPanel } from './screening/rules'

type Guard = RuntimeConfig['reasoningExtractionGuard']
type Panel = ScreeningPanel | 'test'

const panels = { ...panelNames, test: '本地试测' }
const poolOptions = [
  { key: 'localPoolEnabled', name: '本地账号', icon: Server },
  { key: 'externalPoolEnabled', name: '外部池', icon: Cloud },
] as const

function Step({ index, title, summary, action, onClick, status, paused }: {
  index: number; title: string; summary: ReactNode; action: string; onClick: () => void; status?: ReactNode; paused: boolean
}) {
  return <div className="flex items-start gap-2 @md:items-center @md:gap-3">
    <span className={cn('mt-0.5 flex size-7 shrink-0 items-center justify-center rounded-full text-sm font-semibold @md:mt-0',
      paused ? 'bg-muted text-muted-foreground' : 'bg-primary/10 text-primary')}>{index}</span>
    <div className="grid min-w-0 flex-1 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-2 gap-y-1">
      <div className="flex flex-wrap items-center gap-2">
        <h4 className="text-[15px] font-semibold">{title}</h4>
        {status}
      </div>
      <Button size="sm" variant="outline" onClick={onClick} className="px-2 @md:row-span-2">{action}<ChevronRight className="hidden @xs:block" /></Button>
      <div className="col-span-2 flex flex-wrap items-center gap-x-3 gap-y-1 break-all text-[13px] leading-5 text-muted-foreground @md:col-span-1">{summary}</div>
    </div>
  </div>
}

function AuxiliaryRow({ icon, title, status, hint, onClick, separate }: {
  icon: ReactNode; title: string; status: string; hint: string; onClick: () => void; separate?: boolean
}) {
  return <button type="button" className="flex w-full items-center gap-3 px-4 py-3.5 text-left hover:bg-muted/50 @lg:px-5"
    onClick={onClick} aria-label={'设置' + title}>
    <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-muted text-muted-foreground [&>svg]:size-4">{icon}</span>
    <span className="flex min-w-0 flex-1 flex-wrap items-center justify-between gap-x-3 gap-y-1">
      <span className="min-w-0">
        <span className="flex flex-wrap items-center gap-2 font-semibold">{title}{separate && <Badge>独立计费</Badge>}</span>
        <span className="mt-1 block text-[13px] leading-5 text-muted-foreground">{hint}</span>
      </span>
      <span className="text-[13px] font-medium">{status}</span>
    </span>
    <ChevronRight className="size-4 shrink-0 text-muted-foreground" />
  </button>
}

type Props = {
  value: RequestScreeningConfig
  saved: RequestScreeningConfig
  onChange: (config: RequestScreeningConfig) => void
  guard: Guard
  setGuard: (guard: Guard) => void
  savedGuard: Guard
  reset: () => void
  save: () => void
  saveDisabled: boolean
  saving: boolean
  conflict: boolean
}

export function RequestScreeningSection({ value, saved, onChange, guard, setGuard, savedGuard, reset, save, saveDisabled, saving, conflict }: Props) {
  const confirm = useConfirm()
  const [params, setParams] = useSearchParams()
  const initialRule = params.get('rule') || undefined
  const selectedChannel = params.get('channel') || undefined
  const [sample, setSample] = useState(initialSample)
  const requested = params.get('panel')
  const panel: Panel | undefined = initialRule ? 'rules' :
    requested && Object.prototype.hasOwnProperty.call(panels, requested) ? requested as Panel : undefined
  const opener = useRef<HTMLElement | null>(null)
  const open = (next?: Panel, rule?: string, channel?: string) => {
    if (!panel) opener.current = document.activeElement as HTMLElement
    setParams({ ...(params.get('section') === 'screening' && { section: 'screening' }),
      ...(next && { panel: next }), ...(rule && { rule }), ...(channel && { channel }) }, { replace: true })
  }
  const dirty = JSON.stringify(value) !== JSON.stringify(saved) || JSON.stringify(guard) !== JSON.stringify(savedGuard)
  const config = { ...value, thirdPartyModeration: { ...emptyRuntimeConfig.requestScreening.thirdPartyModeration, ...value.thirdPartyModeration } }
  const global = config.globalPolicy
  const { scope, paused, legacy, localRulesEnabled, counts, missingPool, transfer, fallback, target } = screeningSummary(config)
  const localRulesDisabled = !localRulesEnabled
  const problem = screeningProblem(config)
  const stages = moderationStages(config)
  const stageNames = stages.map(stage => stageSummary(stage, config.observeOnly)).filter(Boolean)
  const activeChannels = stages.flatMap(s => s.channels).filter(c => c.config.enabled).length
  const p = protectionSettings(value.sessionProtection)
  const fee = p.handlingFee
  const setPolicy = (globalPolicy: GlobalScreeningPolicy) => onChange({ ...value, globalPolicy })
  const setGlobal = (patch: Partial<GlobalScreeningPolicy>) => {
    if (global) setPolicy(changeGlobalScreeningPolicy(global, patch))
  }
  const updateProtection = (patch: Partial<SessionProtectionConfig>) => onChange({ ...value, sessionProtection: { ...p, ...patch } })
  const actionProps = { protection: p, update: updateProtection }
  const undo = async () => {
    if (await confirm({
      title: '撤销筛查改动', message: '恢复上次保存的筛查、内部思考索取检查和处理费设置。其他运行配置的草稿不受影响。', confirmText: '撤销改动',
    })) reset()
  }
  const countsText = [
    counts.block + ' 条拦截', counts.observe + ' 条仅记录',
    counts.external_only ? counts.external_only + ' 条仅外部池' : '', counts.off ? counts.off + ' 条关闭' : '',
    guard.enabled ? '内部思考索取检查已开启' : '',
  ].filter(Boolean)
  const enabledActions = [p.blockOnLocalRule, p.blockContentFilteredSession, p.blockCyberSession, p.blockModelAccessRestrictedSession,
    p.blockMatchedErrorSession].filter(Boolean).length
  const disableAccounts = [p.disableSelectedModelAccount, p.disableModelAccessRestrictedAccount].filter(Boolean).length
  const inactive = paused || !activeChannels
  const modeText = problem?.panel === 'moderation' ? '待补全' : !activeChannels ? '未开启' : paused ? '已暂停' : activeChannels + ' 个渠道'
  const blocker = config.observeOnly ? '仅记录' : transfer ? '尝试转至' + target : '直接拒绝'
  return <fieldset className="@container min-w-0 space-y-4" disabled={saving}>
    <header className="flex flex-wrap items-center justify-between gap-3">
      <div className="flex items-center gap-2.5">
        <span className="flex size-9 items-center justify-center rounded-xl bg-primary/10 text-primary"><ShieldCheck className="size-5" /></span>
        <h2 className="text-lg font-semibold">请求筛查</h2>
        {dirty && <Badge tone="warning">未保存</Badge>}
      </div>
      <div className="flex flex-wrap items-center gap-1 @xs:gap-2 [&_svg]:hidden @xs:[&_svg]:block">
        {dirty && <Button variant="ghost" size="sm" disabled={saving} onClick={undo}><RotateCcw />撤销改动</Button>}
        <Button size="sm" variant="ghost" asChild><Link to="/screening-records" target="_blank" rel="noreferrer">风控记录<ExternalLink /></Link></Button>
        <Button size="sm" variant="outline" onClick={() => open('test')}><FlaskConical />本地试测</Button>
        <Button size="sm" variant="outline" onClick={() => open('channels')}><Settings2 />审核渠道</Button>
      </div>
    </header>

    {problem && <Notice warn>
      {problem.message}
      <Button variant="link" size="xs" onClick={() => open(problem.panel, problem.rule, problem.channel)}>去补全<ArrowRight /></Button>
    </Notice>}
    <section aria-label="检查范围" className="space-y-3 rounded-xl border border-primary/15 bg-primary/[.035] p-3 @lg:p-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2.5">
          <h3 className="text-[15px] font-semibold">检查范围</h3>
          <span role="status" className="inline-flex"><Badge dot tone={missingPool ? 'warning' : legacy || paused ? 'neutral' : 'success'}>{scope}</Badge></span>
        </div>
        {global && <label className="flex cursor-pointer items-center gap-2 text-sm font-medium">
          <span className="hidden @sm:block">筛查总开关</span><Switch aria-label="启用本机内容审查总开关" checked={global.enabled} onCheckedChange={enabled => setGlobal({ enabled })} />
        </label>}
      </div>
      {global ? <>
        <div className="grid grid-cols-2 gap-2 @sm:gap-3">
          {poolOptions.map(({ key, name, icon: Icon }) => {
            const checked = global[key]
            const active = global.enabled && checked
            return <label key={key} className={cn(
              'flex min-h-11 items-center gap-2 rounded-lg border bg-card px-2 py-2 transition-colors @sm:min-h-14 @sm:px-3.5 @sm:py-3',
              active && 'border-primary/60', global.enabled ? 'cursor-pointer hover:border-primary/60' : 'cursor-not-allowed',
            )}>
              <Checkbox aria-label={'检查' + name} checked={checked} disabled={!global.enabled} onCheckedChange={next => setGlobal({ [key]: next === true })} />
              <Icon className={cn('hidden size-4 @sm:block', active ? 'text-primary' : 'text-muted-foreground')} />
              <span className="text-[13px] font-medium @sm:text-sm">{name}</span>
              <span className={cn('ml-auto hidden text-[13px] @xs:block', active ? 'font-medium text-primary' : 'text-muted-foreground')}>{active ? '受检' : '免检'}</span>
            </label>
          })}
        </div>
        <p className={cn('text-[13px] leading-5 text-muted-foreground', missingPool && 'text-amber-800 dark:text-amber-300')}>
          {missingPool ? '请至少选择一个账号池。当前两个池都免检。' : paused
            ? '两侧都免检，原有选项和封禁记录保留。风险处理费由独立开关控制。'
            : '按请求实际发往的账号池判断。' + (target ? target + '跳过下方检查和会话处置。' : '本地账号与外部池使用同一套检查规则。')}
        </p>
      </> : <>
        <p className="text-sm leading-6 text-muted-foreground">目前沿用升级前的规则和会话保护。可继续编辑原策略，或改为按账号池控制。新范围初始关闭，保存后才会切换。</p>
        <Button size="sm" variant="outline" onClick={() => setPolicy(defaultGlobalScreeningPolicy())}>配置账号池范围</Button>
      </>}
    </section>

    <section aria-label="请求处理顺序" className="space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-[15px] font-semibold">请求处理顺序</h3>
        {paused && <Badge>已暂停，可预先配置</Badge>}
      </div>
      <div className="overflow-hidden rounded-xl border">
        <div className="space-y-2 p-3 @lg:p-5">
          <Step index={1} title="会话保护" status={<Badge>{!p.enabled ? '未开启' : paused ? '已暂停' : '已开启'}</Badge>}
            paused={paused || !p.enabled} action="设置保护" onClick={() => open('protection')}
            summary={p.enabled ? <><span>{enabledActions} 项封禁会话 · {disableAccounts} 项禁用账号</span>
              <span>已封控会话{legacy ? '按旧策略处置' : blocker}，跳过后续审核</span></> : '可按筛查拦截或上游信号封控会话、禁用账号'} />
          <ArrowDown className="mx-1 size-5 text-primary/60" />
          <Step index={2} title="本地规则" status={<Badge tone={localRulesDisabled ? 'neutral' : undefined}>{localRulesDisabled ? '已关闭' : value.rules.length + ' 条'}</Badge>} paused={paused || localRulesDisabled}
            action="管理规则" onClick={() => open('rules')}
            summary={<>
              <label className="flex cursor-pointer items-center gap-1.5">
                <Switch aria-label="启用本地规则校验" checked={localRulesEnabled} onCheckedChange={checked => onChange({ ...value, localRulesEnabled: checked })} />
                <span>{localRulesDisabled ? '本地规则校验已关闭，直接进入审核阶段' : '本地规则校验已开启'}</span>
              </label>
              {localRulesDisabled ? <span>已跳过 {value.rules.length} 条本地规则</span> : countsText.map(item => <span key={item}>{item}</span>)}
            </>} />
          <div className="flex items-center gap-3 py-1.5 text-xs text-muted-foreground">
            <ArrowDown className="mx-1 size-5 shrink-0 text-primary/60" />
            {localRulesDisabled ? '本地规则校验已关闭，请求直接进入模型审核。'
              : activeChannels ? config.observeOnly ? '全局仅记录，本地命中后仍进入模型审核。' : '未命中或仅记录时进入模型审核。' : '模型审核已关闭，未拦截的请求直接发往上游。'}
          </div>
          <Step index={3} title="审核阶段" paused={inactive}
            status={<Badge tone={inactive ? 'neutral' : problem?.panel === 'moderation' ? 'warning' : 'success'} dot>{modeText}</Badge>}
            action="配置阶段" onClick={() => open('moderation')}
            summary={activeChannels ? stageNames.join(' → ')
              : '可选 OpenAI、TypeSafe、阿里云或自建 Qwen'} />
        </div>
        <div className="grid border-t bg-muted/35 @xl:grid-cols-[.8fr_1.2fr]">
          <div className="flex items-start gap-2.5 p-4 @lg:px-5">
            <CircleCheck className="mt-0.5 size-4 shrink-0 text-success" />
            <div>
              <p className="text-sm font-medium">通过或仅记录</p>
              <p className="mt-1 text-[13px] text-muted-foreground">发往原定上游</p>
            </div>
          </div>
          <button type="button" className="flex items-center gap-2.5 border-t p-4 text-left hover:bg-muted @lg:px-5 @xl:border-t-0 @xl:border-l"
            onClick={() => open('response')} aria-label="设置命中处置">
            <CircleStop className="mt-0.5 size-4 shrink-0 self-start text-destructive" />
            <span className="min-w-0 flex-1">
              <span className="block text-sm font-medium">命中处置 · {legacy ? '沿用旧策略' : blocker}</span>
              <span className="mt-1 block text-[13px] leading-5 text-muted-foreground">{fallback}</span>
            </span>
            <ChevronRight className="size-4 shrink-0 text-muted-foreground" />
          </button>
        </div>
      </div>
      {!!activeChannels && !paused && <p className="text-xs leading-5 text-muted-foreground">
        渠道故障按各阶段设置处理，默认拒绝请求。输入提取失败或超限时固定返回 503。
      </p>}
    </section>
    <section aria-label="附加处置" className="space-y-3">
      <div className="divide-y overflow-hidden rounded-xl border">
        <AuxiliaryRow icon={<Coins />} title="风险处理费" separate hint="按最终拒绝原因计费，每次请求最多附加一次"
          status={feeSummary(fee)} onClick={() => open('fee')} />
      </div>
    </section>
    {global && localRulesEnabled && value.rules.some(r => r.action === 'external_only') && <Notice>旧版「仅外部池」规则按拦截处理，实际动作由「命中处置」决定。原动作值保留。</Notice>}

    <Sheet open={!!panel} onOpenChange={isOpen => { if (!isOpen) open() }}>
      {panel && <SheetContent width={panel === 'rules' ? 'sm:max-w-[63rem]' : 'sm:max-w-2xl'} className="h-dvh"
        onCloseAutoFocus={e => { if (opener.current) { e.preventDefault(); opener.current.focus() } }}>
        <SheetHeader>
          <SheetTitle className="flex flex-wrap items-center gap-2">{panels[panel]}{dirty && <Badge tone="warning">未保存</Badge>}</SheetTitle>
          <SheetDescription>{panel === 'fee' ? '独立计费' : panel === 'test' ? '仅运行本地规则' : scope}
            {panel !== 'test' && ' · 关闭保留草稿，保存生效'}</SheetDescription>
        </SheetHeader>
        <SheetBody key={panel + (selectedChannel || '')} className="@container px-3 py-4 sm:px-5">
          <fieldset disabled={saving} className="min-w-0 space-y-4">
            {conflict && <Notice warn>运行配置已在其他位置更新，请返回总览处理冲突。</Notice>}
            {problem?.panel === panel && <Notice warn>
              {problem.message}
              {problem.channel && problem.channel !== selectedChannel &&
                <Button size="xs" variant="link" onClick={() => open(panel, undefined, problem.channel)}>去补全<ArrowRight /></Button>}
            </Notice>}
            {panel === 'moderation' && <ModerationPanel config={config} onChange={onChange} paused={paused}
              selectedChannel={selectedChannel} manageChannels={id => open('channels', undefined, id)} />}
            {panel === 'channels' && <ChannelsPanel config={config} saved={saved} onChange={onChange} selected={selectedChannel}
              select={id => open('channels', undefined, id)} configureStages={() => open('moderation', undefined, selectedChannel)} />}
            {panel === 'response' && <ResponsePanel {...actionProps} config={config} onChange={onChange} />}
            {panel === 'protection' && <ProtectionPanel {...actionProps} paused={paused} />}
            {panel === 'fee' && <FeePanel {...actionProps} />}
            {panel === 'rules' && <RulesPanel config={config} initialRule={initialRule} update={rules => onChange({ ...value, rules })}
              guard={guard} setGuard={setGuard} test={() => open('test')} />}
            {panel === 'test' && <RulePreview config={config} edit={id => open('rules', id)} sample={sample} setSample={setSample} />}
          </fieldset>
        </SheetBody>
        <SheetFooter className="justify-between px-3 sm:px-5">
          {panel === 'channels' && selectedChannel
            ? <Button size="sm" variant="outline" onClick={() => open('channels')}>返回渠道列表</Button>
            : <Button size="sm" variant="outline" onClick={() => open()}>返回总览</Button>}
          {panel === 'test' ? <Button size="sm" onClick={() => open('rules')}>管理规则<ChevronRight /></Button> :
            <div className="flex flex-wrap items-center gap-3">
              <span className="hidden text-xs text-muted-foreground sm:flex sm:items-center sm:gap-1">
                {saveDisabled && !dirty && !saving ? <><Check className="size-3.5" />已保存</> : '保存请求筛查配置'}
              </span>
              <Button size="sm" onClick={save} disabled={saveDisabled}>
                {saving ? <Spinner size="sm" /> : <Save />}保存配置
              </Button>
            </div>}
        </SheetFooter>
      </SheetContent>}
    </Sheet>
  </fieldset>
}
