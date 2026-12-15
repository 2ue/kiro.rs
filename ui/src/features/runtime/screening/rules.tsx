import { useEffect, useRef, useState } from 'react'
import { ArrowLeft, ClipboardPaste, FlaskConical, Plus, Search } from 'lucide-react'
import { useConfirm } from '@/components/patterns'
import { Badge, Button, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui'
import { emptyRuntimeConfig } from '@/lib/runtime-config-defaults'
import { fullRule, ruleActionLabel, ruleProblem } from '@/lib/screening-settings'
import { cn } from '@/lib/utils'
import type { RequestScreeningConfig, RuntimeConfig, ScreeningRule } from '@/types/api'
import { Choice, Disclosure, Notice, Toggle } from './controls'
import { RuleEditor } from './rule-editor'
import { RulePreview, RuleTransfer } from './rule-tools'

const templates = emptyRuntimeConfig.requestScreening.rules
const kinds = { all: '全部', block: '拦截', observe: '仅记录', off: '关闭' } as const
const matchNames = { keywords: '关键词', regex: '正则', repeated_request: '重复检测' }
type Guard = RuntimeConfig['reasoningExtractionGuard']

export function RulesPanel({ config, update, initialRule, guard, setGuard, test }: {
  config: RequestScreeningConfig; update: (next: ScreeningRule[]) => void; initialRule?: string
  guard: Guard; setGuard: (value: Guard) => void; test: () => void
}) {
  const confirm = useConfirm()
  const editor = useRef<HTMLDivElement>(null)
  const { rules } = config
  const [selected, setSelected] = useState(initialRule || rules[0]?.id)
  const [query, setQuery] = useState('')
  const [filter, setFilter] = useState<keyof typeof kinds>('all')
  const [paste, setPaste] = useState<'json' | 'text'>()
  const legacy = !config.globalPolicy
  const rule = rules.find(r => r.id === selected)
  const normalized = query.trim().toLowerCase()
  const visible = rules.filter(r => {
    const action = r.action === 'external_only' && !legacy ? 'block' : r.action
    return (filter === 'all' || filter === action) && (!normalized ||
      [r.name, r.id, r.category, ...r.keywordGroups.flat(), ...r.patterns].some(s => s.toLowerCase().includes(normalized)))
  })
  const select = (id: string, reset = false) => {
    if (reset) { setQuery(''); setFilter('all') }
    setSelected(id)
    setPaste(undefined)
    requestAnimationFrame(() => {
      document.getElementById('screening-rule-' + id)?.scrollIntoView({ block: 'nearest' })
      editor.current?.scrollIntoView({ block: 'start' })
    })
  }
  useEffect(() => {
    if (initialRule) select(initialRule, true)
  }, [initialRule])

  const add = (template?: ScreeningRule) => {
    if (rules.length >= 64) return
    const id = (template?.id ?? 'custom').slice(0, 55) + '-' + crypto.getRandomValues(new Uint32Array(1))[0].toString(16)
    const next = fullRule(template ? { ...structuredClone(template), id } : { id, name: '新规则' })
    update([...rules, next])
    select(id, true)
  }
  const remove = async () => {
    if (!rule || !await confirm({
      title: '删除规则「' + (rule.name || rule.id) + '」', tone: 'danger', confirmText: '删除规则',
      message: '保存配置后生效。已有风控记录和会话封禁将保留。',
    })) return
    const next = rules.filter(r => r.id !== rule.id)
    update(next)
    select(next[0]?.id ?? '', true)
  }

  if (paste) return <div className="mx-auto max-w-2xl space-y-4">
    <Button variant="ghost" size="sm" onClick={() => setPaste(undefined)}><ArrowLeft />返回规则列表</Button>
    <RuleTransfer config={config} rule={rule} startWithJson={paste === 'json'} apply={(next, id) => {
      update(next)
      select(id, true)
    }} />
  </div>

  return <>
    <div className="flex flex-wrap items-center gap-2">
      <Button size="sm" onClick={() => add()} disabled={rules.length >= 64}><Plus />新增规则</Button>
      <Select value="" disabled={rules.length >= 64} onValueChange={id => {
        const template = templates.find(r => r.id === id)
        if (template) add(template)
      }}>
        <SelectTrigger size="sm" aria-label="添加规则模板" className="w-auto min-w-32"><SelectValue placeholder="从模板添加" /></SelectTrigger>
        <SelectContent className="max-w-[calc(100vw-2rem)]">{templates.map(r => <SelectItem key={r.id} value={r.id}>{r.name}</SelectItem>)}</SelectContent>
      </Select>
      <Button size="sm" variant="outline" onClick={() => setPaste('json')}><ClipboardPaste />导入导出</Button>
      <Button size="sm" variant="outline" className="sm:ml-auto" onClick={test}><FlaskConical />本地试测</Button>
    </div>
    <div className="grid min-w-0 items-start gap-4 md:grid-cols-[15rem_minmax(0,1fr)] lg:grid-cols-[17rem_minmax(0,1fr)]">
      <div className="min-w-0 space-y-3 md:sticky md:top-0">
        <div className="space-y-3 rounded-xl border bg-card p-3">
          <div className="flex items-center justify-between text-[13px] font-semibold">
            筛查规则<span className="font-normal tabular-nums text-muted-foreground">{rules.length} / 64 条</span>
          </div>
          <label className="relative block">
            <Search className="pointer-events-none absolute top-2.5 left-2.5 size-4 text-muted-foreground" />
            <Input type="search" aria-label="搜索本地规则" placeholder="名称、ID、关键词、正则" className="pl-8 text-[13px]" value={query} onChange={e => setQuery(e.target.value)} />
          </label>
          <div role="group" aria-label="按规则动作筛选" className="flex gap-0.5 rounded-lg bg-muted p-1">
            {(Object.keys(kinds) as (keyof typeof kinds)[]).map(key => <button type="button" key={key} aria-pressed={filter === key}
              className={cn('flex-1 whitespace-nowrap rounded-md px-1 py-1.5 text-xs font-medium text-muted-foreground', filter === key && 'bg-card text-primary shadow-sm')}
              onClick={() => setFilter(key)}>{kinds[key]}</button>)}
          </div>
          <ul aria-label="筛查规则列表" className="scrollbar-thin max-h-40 space-y-1 overflow-y-auto md:max-h-[max(10rem,calc(100dvh-30rem))]">
            {visible.map(item => <li key={item.id}>
              <button type="button" id={'screening-rule-' + item.id} aria-current={item.id === selected}
                onClick={() => select(item.id)} className={cn('block w-full rounded-lg border border-transparent px-2.5 py-2.5 text-left hover:bg-muted/70',
                  item.id === selected && 'border-primary/20 bg-primary/[.07] text-primary')}>
                <span className="block break-all text-sm font-medium">{item.name || '未命名规则'}</span>
                <span className="mt-1 flex flex-wrap items-center gap-2">
                  <Badge tone={item.action === 'off' ? 'neutral' : item.action === 'observe' ? 'info' : 'error'}>{ruleActionLabel(item.action, legacy)}</Badge>
                  <span className="text-xs text-muted-foreground">{matchNames[item.matchType]}</span>
                  {ruleProblem(item) && <span className="text-xs text-destructive">待补全</span>}
                </span>
              </button>
            </li>)}
            {!visible.length && <li className="py-3 text-center text-xs text-muted-foreground">{rules.length ? '没有找到符合条件的规则' : '暂无规则'}</li>}
          </ul>
        </div>
        <Disclosure title="内部思考索取检查" summary={guard.enabled ? '已开启' : '已关闭'}>
          <Toggle label="拒绝索要内部思考" checked={guard.enabled} onChange={enabled => setGuard({ ...guard, enabled })} />
          <Choice label="判断标准" value={guard.mode} disabled={!guard.enabled} options={{ explicit: '明确索取', extended: '扩展识别' }}
            onChange={mode => setGuard({ ...guard, mode })} />
          <p className="text-xs leading-5 text-muted-foreground">独立于上方规则。只检查当前用户，命中后按统一策略处置。与「接口兼容」共享同一设置，规则试测不包含此项。</p>
        </Disclosure>
      </div>
      <div className="@container min-w-0 scroll-mt-4 space-y-3" ref={editor}>
        {config.observeOnly && <Notice>当前全局仅记录。拦截规则命中后也会继续后续审核。</Notice>}
        {rule ? <>
          {(!visible.some(r => r.id === selected)) && <Notice>所选规则不在筛选结果中。当前编辑「{rule.name}」。</Notice>}
          <RuleEditor key={rule.id} rule={rule} legacy={legacy} paste={() => setPaste('text')}
            change={patch => update(rules.map(r => r.id === rule.id ? { ...rule, ...patch } : r))} remove={remove} />
        </> : <Notice warn={!!initialRule}>{rules.length ? '请在列表中选择规则。' : '可新增规则、从模板添加或导入 JSON。新规则默认关闭。'}
          {initialRule && !rules.some(r => r.id === initialRule) ? ' 找不到记录对应的规则，它可能已经被移除。' : ''}
        </Notice>}
      </div>
    </div>
  </>
}

export { RulePreview }
