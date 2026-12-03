import { Button, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue, Switch } from '@/components/ui'
import type { RuntimeConfig, ThinkingPolicyRule } from '@/types/api'

const modeLabels = { follow_user: '跟随用户', force_on: '强制开启', force_off: '强制关闭' }
const displayLabels = { follow_user: '跟随用户', force_show: '强制显示', force_hide: '强制隐藏' }
export function ThinkingPolicySection({ value, onChange }: { value: RuntimeConfig; onChange: (patch: Partial<RuntimeConfig>) => void }) {
  const rules = value.thinkingPolicy?.rules ?? []
  const setRules = (next: ThinkingPolicyRule[]) => onChange({ thinkingPolicy: { rules: next } })
  const update = (id: string, patch: Partial<ThinkingPolicyRule>) => setRules(rules.map(r => r.id === id ? { ...r, ...patch } : r))
  return <div className="space-y-5">
    <p className="text-sm leading-6 text-muted-foreground">思考计算与思考内容显示独立配置，默认均跟随请求。按最长路由前缀、精确模型、模型前缀长度、最后一条规则的顺序选择。空路由和空模型匹配全部。强制开启会覆盖用户的关闭请求；旧模型要求输出上限大于1024。模型是否实际推理、是否能关闭及是否提供可见思考内容，仍取决于上游能力。</p>
    <label className="flex items-center justify-between gap-4 rounded-lg border p-4"><div><div className="text-sm font-semibold">全局强制隐藏思考文本</div><p className="mt-1 text-xs text-muted-foreground">优先于所有规则与用户请求；本地和外部池统一过滤思考内容，模型仍可继续推理。</p></div><Switch aria-label="全局强制隐藏思考文本" checked={value.forceHideThinking} onCheckedChange={forceHideThinking => onChange({ forceHideThinking })} /></label>
    <label className="flex items-center justify-between gap-4 rounded-lg border p-4"><div><div className="text-sm font-semibold">整理思考内容</div><p className="mt-1 text-xs text-muted-foreground">将上游提供的思考文本整理成独立内容块；不决定是否启用计算。</p></div><Switch aria-label="整理思考内容" checked={value.extractThinking} onCheckedChange={extractThinking => onChange({ extractThinking })} /></label>
    <div className="flex flex-wrap items-center gap-3"><Button disabled={rules.length >= 64} onClick={() => setRules([...rules, { id: crypto.randomUUID(), route: '', model: '', mode: 'follow_user', display: 'follow_user' }])}>新增思考策略</Button><span className="text-xs text-muted-foreground">{rules.length}/64 条，保存配置后生效</span></div>
    {rules.length === 0 && <p className="rounded-lg border p-4 text-sm text-muted-foreground">未配置覆盖规则，全部跟随用户。</p>}
    {rules.map(rule => <div key={rule.id} className="space-y-3 rounded-lg border p-4"><div className="grid gap-3 sm:grid-cols-2"><label className="space-y-1 text-sm">路由前缀<Input aria-label="思考策略路由" value={rule.route} placeholder="全部路由，或 /cc" onChange={e => update(rule.id, { route: e.target.value })} /></label><label className="space-y-1 text-sm">模型名称或前缀<Input aria-label="思考策略模型" value={rule.model} placeholder="全部模型，或 claude-sonnet-*" onChange={e => update(rule.id, { model: e.target.value })} /></label><div><div className="mb-1 text-sm">思考计算</div><Select value={rule.mode} onValueChange={mode => update(rule.id, { mode: mode as ThinkingPolicyRule['mode'] })}><SelectTrigger aria-label="思考计算模式"><SelectValue /></SelectTrigger><SelectContent>{Object.entries(modeLabels).map(([v, label]) => <SelectItem key={v} value={v}>{label}</SelectItem>)}</SelectContent></Select></div><div><div className="mb-1 text-sm">思考内容显示</div><Select value={rule.display} onValueChange={display => update(rule.id, { display: display as ThinkingPolicyRule['display'] })}><SelectTrigger aria-label="思考内容显示策略"><SelectValue /></SelectTrigger><SelectContent>{Object.entries(displayLabels).map(([v, label]) => <SelectItem key={v} value={v}>{label}</SelectItem>)}</SelectContent></Select></div></div><Button variant="outline" onClick={() => setRules(rules.filter(r => r.id !== rule.id))}>删除策略</Button></div>)}
    <p className="text-xs leading-5 text-muted-foreground">输入中索要思考内容的识别、按路由拒绝与仅转外部池，在“请求筛查”配置。强制显示只要求上游提供其可公开输出的思考内容；上游没有返回时不会补造。</p>
  </div>
}
