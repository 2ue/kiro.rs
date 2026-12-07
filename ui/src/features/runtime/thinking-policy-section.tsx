import { Button, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue, Switch } from '@/components/ui'
import type { RuntimeConfig, ThinkingDefaults, ThinkingOverrides, ThinkingPolicyRule } from '@/types/api'

const modeLabels = { follow_user: '跟随请求与默认值', force_on: '强制开启', force_off: '强制关闭' }
const displayLabels = { follow_user: '跟随请求与默认值', force_show: '强制显示', force_hide: '强制隐藏' }
const computationDefaults = { preserve: '保留请求的思考模式', official: '官方默认', enabled: '缺省开启', disabled: '缺省关闭' }
const displayDefaults = { preserve: '保留请求的展示设置', official: '官方默认', summarized: '可见摘要', omitted: '隐藏内容', updates: '仅进度说明' }
const officialDefaults: ThinkingDefaults = { computation: 'official', display: 'official', budgetTokens: 'official' }
const follow: ThinkingOverrides = { mode: 'follow_user', display: 'follow_user' }

function Choice({ label, value, options, onChange }: { label: string; value: string; options: Record<string, string>; onChange: (value: string) => void }) {
  return <label className="space-y-1 text-sm"><span>{label}</span><Select value={value} onValueChange={onChange}><SelectTrigger aria-label={label}><SelectValue /></SelectTrigger><SelectContent>{Object.entries(options).map(([key, text]) => <SelectItem key={key} value={key}>{text}</SelectItem>)}</SelectContent></Select></label>
}

function DefaultsFields({ value, onChange }: { value: ThinkingDefaults; onChange: (next: ThinkingDefaults) => void }) {
  return <div className="grid gap-3 sm:grid-cols-2">
    <Choice label="推理计算默认值" value={value.computation} options={computationDefaults} onChange={computation => onChange({ ...value, computation: computation as ThinkingDefaults['computation'] })} />
    <Choice label="推理展示默认值" value={value.display} options={displayDefaults} onChange={display => onChange({ ...value, display: display as ThinkingDefaults['display'] })} />
    <Choice label="固定预算默认值" value={typeof value.budgetTokens === 'number' ? 'custom' : value.budgetTokens} options={{ preserve: '保留请求预算', official: '协议兼容默认', custom: '自定义预算' }} onChange={mode => onChange({ ...value, budgetTokens: mode === 'custom' ? 1024 : mode as 'preserve' | 'official' })} />
    {typeof value.budgetTokens === 'number' && <label className="space-y-1 text-sm">默认预算 tokens<Input aria-label="默认推理预算" type="number" min={1024} max={2147483647} value={value.budgetTokens} onChange={event => onChange({ ...value, budgetTokens: Number(event.target.value) })} /></label>}
  </div>
}

function OverrideFields({ value, onChange }: { value: ThinkingOverrides; onChange: (next: ThinkingOverrides) => void }) {
  return <div className="grid gap-3 sm:grid-cols-2">
    <Choice label="推理计算强制策略" value={value.mode} options={modeLabels} onChange={mode => onChange({ ...value, mode: mode as ThinkingOverrides['mode'] })} />
    <Choice label="推理展示强制策略" value={value.display} options={displayLabels} onChange={display => onChange({ ...value, display: display as ThinkingOverrides['display'] })} />
  </div>
}

function ThinkingInputCompatibility({ value, onChange }: { value: RuntimeConfig; onChange: (patch: Partial<RuntimeConfig>) => void }) {
  const compat = value.localRequestCompat
  const effortFlags = [compat.dropEffortNone, compat.normalizeEffortCase, compat.dropUnknownEffort]
  const mode = effortFlags.every(Boolean) ? 'compatible' : effortFlags.every(flag => !flag) ? 'strict' : 'custom'
  const options: Record<string, string> = { compatible: '兼容处理，沿用既有策略', strict: '不做 effort 容错' }
  if (mode === 'custom') options.custom = '自定义（保留已有设置）'
  const setCompat = (key: keyof RuntimeConfig['localRequestCompat']) => (enabled: boolean) =>
    onChange({ localRequestCompat: { ...compat, [key]: enabled } })
  const setMode = (next: string) => {
    if (next === 'custom') return
    const enabled = next === 'compatible'
    onChange({ localRequestCompat: { ...compat, dropEffortNone: enabled, normalizeEffortCase: enabled, dropUnknownEffort: enabled } })
  }
  const toggle = (label: string, description: string, key: keyof RuntimeConfig['localRequestCompat']) =>
    <label className="flex items-center justify-between gap-4 rounded-lg border p-3"><div><div className="text-sm font-medium">{label}</div><p className="mt-1 text-xs leading-5 text-muted-foreground">{description}</p></div><Switch aria-label={label} checked={compat[key]} onCheckedChange={setCompat(key)} /></label>
  return <section className="space-y-3 rounded-lg border p-4">
    <h3 className="font-semibold">输入参数兼容</h3>
    <Choice label="effort 非法值处理" value={mode} options={options} onChange={setMode} />
    <p className="text-xs leading-5 text-muted-foreground">兼容处理会将 none、空串和未知字符串按未指定处理，将 High 等写法规整为 high。合法 effort 与未传值不变；修复后沿用下方默认值和强制策略，不统一改成 high 或 max。严格校验会保留非法值交给原校验和强制策略处理。</p>
    <details className="space-y-3">
      <summary className="cursor-pointer text-sm font-medium">高级兼容细项</summary>
      <div className="grid gap-3 pt-2 sm:grid-cols-2">
        {toggle('none 按未指定处理', '不将 none 解释为关闭思考；删除 effort 后沿用现有默认处理。', 'dropEffortNone')}
        {toggle('修正 effort 大小写和空白', '例如 " High " 改为 high，合法档位保持不变。', 'normalizeEffortCase')}
        {toggle('未知 effort 按未指定处理', '空串和不认识的字符串沿用默认值；不会猜测成某个强度。', 'dropUnknownEffort')}
        {toggle('兼容思考类型别名', '沿用原有类型别名处理。跟随请求且有效默认值为保留请求时不改写类型；强制开启或关闭仍优先。', 'thinkingTypeAliases')}
        {toggle('修复思考预算', '合法预算保持原样；即使选择保留请求预算，也按此开关修复缺失、过小或与 max_tokens 冲突的预算。关闭后交给原校验，自定义默认预算和强制策略仍优先。', 'repairThinkingBudget')}
      </div>
      <p className="text-xs leading-5 text-muted-foreground">已有 effort 细项组合会显示为自定义，打开或保存此页面不会自动重置。effort 容错只修复非法字符串，数字、null、对象和重复字段继续按原校验及强制策略处理；不会开启已关闭的思考，也不影响合法预算或结构化输出格式。</p>
    </details>
  </section>
}

export function ThinkingPolicySection({ value, onChange }: { value: RuntimeConfig; onChange: (patch: Partial<RuntimeConfig>) => void }) {
  const policy = value.thinkingPolicy ?? { rules: [] }
  const legacyForcedDefaults: ThinkingDefaults = value.forcedModelMapping?.enabled ? {
    computation: value.forcedModelMapping.defaultThinkingEnabled ? 'enabled' : 'official',
    display: value.forcedModelMapping.defaultThinkingDisplay === 'model' ? 'official' : value.forcedModelMapping.defaultThinkingDisplay,
    budgetTokens: 'official',
  } : officialDefaults
  const defaults = { ...legacyForcedDefaults, ...policy.defaults }
  const overrides = { ...follow, ...policy.overrides }
  const rules = policy.rules
  const setRules = (next: ThinkingPolicyRule[]) => onChange({ thinkingPolicy: { ...policy, rules: next } })
  const update = (id: string, patch: Partial<ThinkingPolicyRule>) => setRules(rules.map(rule => rule.id === id ? { ...rule, ...patch } : rule))
  return <div className="space-y-5">
    <p className="text-sm leading-6 text-muted-foreground">先按“输入参数兼容”处理非法 effort，再沿用强制策略 → 合法用户参数 → 默认值的优先级。保留请求模式会保留合法参数和未传值。推理计算与内容展示独立，强制显示不会开启已关闭的推理。</p>
    <ThinkingInputCompatibility value={value} onChange={onChange} />
    <section className="space-y-3 rounded-lg border p-4"><h3 className="font-semibold">全局默认值</h3><DefaultsFields value={defaults} onChange={next => onChange({ thinkingPolicy: { ...policy, defaults: next } })} /><p className="text-xs text-muted-foreground">默认值仅补缺失或非法参数。合法的 updates、omitted 不会被“可见摘要”默认值覆盖。固定预算仅用于 enabled；兼容默认沿用现有预算修复，新增缺省场景采用最低合法预算。未设置新默认时映射已有强制模型默认；显式设置后以这里为准。</p></section>
    <section className="space-y-3 rounded-lg border p-4"><h3 className="font-semibold">全局强制策略</h3><OverrideFields value={overrides} onChange={next => onChange({ thinkingPolicy: { ...policy, overrides: next } })} /></section>
    <label className="flex items-center justify-between gap-4 rounded-lg border p-4"><div><div className="text-sm font-semibold">全局强制隐藏思考文本</div><p className="mt-1 text-xs text-muted-foreground">保留的最高优先隐藏开关，会覆盖上面的强制显示和所有规则；不表示关闭推理计算。</p></div><Switch aria-label="全局强制隐藏思考文本" checked={value.forceHideThinking} onCheckedChange={forceHideThinking => onChange({ forceHideThinking })} /></label>
    <label className="flex items-center justify-between gap-4 rounded-lg border p-4"><div><div className="text-sm font-semibold">整理思考内容</div><p className="mt-1 text-xs text-muted-foreground">将上游提供的思考文本整理成独立内容块；不决定是否启用计算。</p></div><Switch aria-label="整理思考内容" checked={value.extractThinking} onCheckedChange={extractThinking => onChange({ extractThinking })} /></label>
    <div className="flex flex-wrap items-center gap-3"><Button disabled={rules.length >= 64} onClick={() => setRules([...rules, { id: crypto.randomUUID(), route: '', model: '', ...follow }])}>新增思考策略</Button><span className="text-xs text-muted-foreground">{rules.length}/64 条，保存配置后生效</span></div>
    <p className="text-xs text-muted-foreground">按最长路由前缀、精确模型、模型前缀长度、最后一条规则选择。命中规则的“跟随请求”取消对应的普通全局强制；规则未设置默认值时继承全局默认。</p>
    {rules.map(rule => <section key={rule.id} className="space-y-4 rounded-lg border p-4">
      <div className="grid gap-3 sm:grid-cols-2"><label className="space-y-1 text-sm">路由前缀<Input aria-label="思考策略路由" value={rule.route} placeholder="全部路由，或 /cc" onChange={event => update(rule.id, { route: event.target.value })} /></label><label className="space-y-1 text-sm">模型名称或前缀<Input aria-label="思考策略模型" value={rule.model} placeholder="全部模型，或 claude-sonnet-*" onChange={event => update(rule.id, { model: event.target.value })} /></label></div>
      <label className="flex items-center justify-between gap-3 text-sm">为此规则设置默认值<Switch aria-label="规则自定义默认值" checked={Boolean(rule.defaults)} onCheckedChange={enabled => update(rule.id, { defaults: enabled ? { ...defaults } : null })} /></label>
      {rule.defaults && <DefaultsFields value={{ ...defaults, ...rule.defaults }} onChange={next => update(rule.id, { defaults: next })} />}
      <OverrideFields value={rule} onChange={next => update(rule.id, next)} />
      <Button variant="outline" onClick={() => setRules(rules.filter(item => item.id !== rule.id))}>删除策略</Button>
    </section>)}
    <p className="text-xs leading-5 text-muted-foreground">上游不支持关闭计算时应明确报错，不能把隐藏当作关闭。强制显示只要求上游提供可公开输出的思考内容，上游未返回时不会补造。索取思考内容的入站匹配仍在“请求筛查”配置。</p>
  </div>
}
