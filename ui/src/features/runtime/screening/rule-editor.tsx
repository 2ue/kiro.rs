import { useState } from 'react'
import { ClipboardPaste, Code2, Trash2 } from 'lucide-react'
import {
  Button, Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, Input, Textarea,
} from '@/components/ui'
import { keywordGroups, lines, ruleActionLabel, ruleProblem } from '@/lib/screening-settings'
import type { ScreeningRule } from '@/types/api'
import { Choice, Disclosure, Field, Group, LinesField, Notice, NumberField, Scopes, Toggle } from './controls'

type Edit = (patch: Partial<ScreeningRule>) => void

function SequenceEditor({ rule, change }: { rule: ScreeningRule; change: Edit }) {
  const [text, setText] = useState<string>()
  const [error, setError] = useState('')
  const apply = () => {
    try {
      const sequence = text?.trim() ? JSON.parse(text) : null
      if (sequence !== null && (!Array.isArray(sequence?.steps) || sequence.steps.length < 2 ||
        sequence.steps[0]?.source !== 'user'))
        return setError('有序证据至少需要 2 步，第一步须为真实用户消息。')
      change({ requiredSequence: sequence })
      setText(undefined)
    } catch { setError('JSON 格式有误，请核对引号、括号和逗号。') }
  }
  return <>
    <div className="flex flex-wrap items-center justify-between gap-2 text-sm">
      <span>有序关联证据 · {rule.requiredSequence ? rule.requiredSequence.steps.length + ' 步' : '未设置'}</span>
      <Button variant="outline" size="sm" onClick={() => {
        setText(rule.requiredSequence ? JSON.stringify(rule.requiredSequence, null, 2) : '')
        setError('')
      }}><Code2 />编辑证据 JSON</Button>
    </div>
    <Dialog open={text !== undefined} onOpenChange={open => { if (!open) setText(undefined) }}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>有序关联证据</DialogTitle>
          <DialogDescription>主条件和有序证据须同时满足。只支持检测范围为「当前用户」的关键词或正则规则。留空可移除条件。</DialogDescription>
        </DialogHeader>
        <DialogBody className="space-y-3">
          <Textarea className="min-h-60 font-mono text-xs" aria-label="有序关联证据 JSON" value={text ?? ''}
            onChange={e => { setText(e.target.value); setError('') }} />
          {error && <Notice warn>{error}</Notice>}
          <div className="space-y-2 text-xs leading-5 text-muted-foreground">
            <p>steps 至少 2 步，以真实用户消息开始。每步的 patterns 必须全部命中同一条消息或工具结果块。</p>
            <p>assistant 和 tool_result 步骤可用 forbiddenPatterns 排除同一片段。工具结果须关联唯一的前序 tool_use，可按 toolName 和 toolInputPatterns 限制。</p>
            <p>maxMessages、maxGapMessages 和 finalGapMessages 均须为正数。试测可以核对每步命中的位置。</p>
          </div>
        </DialogBody>
        <DialogFooter>
          <Button variant="outline" onClick={() => setText(undefined)}>取消</Button>
          <Button onClick={apply}>{text?.trim() ? '应用到规则' : '移除条件'}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  </>
}

export function RuleEditor({ rule, change, remove, legacy, paste }: {
  rule: ScreeningRule; change: Edit; remove: () => void; legacy: boolean; paste: () => void
}) {
  const matchType = rule.matchType
  const imported = matchType === 'lanjie'
  const repeated = rule.matchType === 'repeated_request'
  const regex = rule.matchType === 'regex'
  const prerequisites = rule.requiredUserPatterns?.length ?? 0
  const problem = ruleProblem(rule)
  const optionalInt = (v: string) => v ? Number(v) : null
  return <div className="min-w-0 space-y-3">
    <Group title="规则设置" action={<span className="max-w-full break-all font-mono text-xs text-muted-foreground">{rule.id}</span>}>
      <div className="grid gap-3 @lg:grid-cols-[1.3fr_1fr]">
        <Field label="规则名称"><Input aria-label="规则名称" value={rule.name} onChange={e => change({ name: e.target.value })} /></Field>
        <Choice label="规则动作" value={rule.action}
          options={{ observe: '仅记录', block: '拦截',
            ...(rule.action === 'external_only' ? { external_only: ruleActionLabel(rule.action, legacy) } : {}),
            ...(rule.action === 'off' ? { off: '关闭（旧版停用）' } : {}) } as Record<ScreeningRule['action'], string>}
          onChange={action => change({ action, ...(action !== 'off' ? { enabled: true } : {}) })} />
        <Toggle label="规则启用" checked={rule.enabled !== false && rule.action !== 'off'}
          onChange={enabled => change({ enabled, ...(enabled && rule.action === 'off' ? { action: imported ? 'block' as const : 'observe' as const } : {}) })}
          hint="停用后本条规则完全不进入筛查与试测，与命中动作无关。" />
      </div>
      {problem ? <Notice warn>{problem}</Notice> : <p className="text-[13px] leading-5 text-muted-foreground">
        {rule.enabled === false || rule.action === 'off' ? '本条规则已停用，不参与筛查或试测。'
          : rule.action === 'observe' ? '命中后保留风控记录，继续后续检查。' : rule.action === 'external_only' && legacy
            ? '按旧策略只使用外部池。' : '命中后按「命中处置」设置处理。'}
      </p>}
    </Group>

    {imported ? <Group title="Lanjie 消息条件">
      <p className="text-sm">{rule.lanjie?.source_sha256 ? '系统原文和当前用户原文的 SHA-256 必须同时匹配'
        : rule.lanjie?.latest_user_history_only ? '只检查最近一轮真实用户历史，同时验证当前任务'
          : '按单条消息匹配，' + (rule.lanjie?.match === 'all' ? '须满足所有条件' : '满足任一条件即可')}</p>
      <p className="text-xs text-muted-foreground">条件随 JSON 整条导入。可单独修改启用状态、命中动作、路由与豁免，转池仍按 K1 策略处理。</p>
      <Disclosure title="查看匹配条件" summary={rule.scopes.join(' / ')}>
        <pre className="max-h-64 overflow-auto whitespace-pre-wrap break-all text-xs">{JSON.stringify({
          ...rule.lanjie, windowChars: rule.windowChars, downstreamGroups: rule.downstreamGroups,
        }, null, 2)}</pre>
      </Disclosure>
    </Group> : <>
    <Group title="匹配条件" action={<Button variant="outline" size="xs" onClick={paste}><ClipboardPaste />批量粘贴</Button>}>
      <Choice label="判断方式" value={matchType}
        options={{ keywords: '关键词组合', regex: '正则表达式', repeated_request: '重复请求' }}
        onChange={matchType => change({ matchType,
          ...(matchType === 'repeated_request' ? { scopes: ['current_user'], minMatches: 20, plainUserExceptions: [] }
            : repeated ? { minMatches: 1 } : {}) })} />
      <Scopes label="检测范围" value={rule.scopes} currentOnly={repeated}
        onChange={scopes => change({ scopes, ...(!scopes.includes('current_user') ? { plainUserExceptions: [] } : {}) })}
        hint={repeated ? '重复请求只检查当前用户的文本。' : '不同消息分别匹配，不跨消息拼接。不检查工具定义和助手历史。'} />
      {rule.requireEmptySystem && rule.scopes.includes('system') && <Notice warn>本规则要求系统提示为空，因此无法在系统提示中匹配。</Notice>}
      {rule.maxMessages === 1 && rule.scopes.includes('user_history') && <Notice warn>消息数量上限为 1，无法检测历史用户消息。</Notice>}
      {rule.action === 'block' && rule.scopes.includes('tool_results') && <Notice warn>工具结果可能包含文件或网页。选中后，工具结果命中也会拦截整个请求。</Notice>}
      {regex ? <LinesField label="正则表达式" rows={4} value={rule.patterns.join('\n')}
        onChange={v => change({ patterns: lines(v) })} hint="每行一条，任一匹配即命中。忽略大小写，支持 Rust 正则，不支持环视和反向引用。" />
        : <LinesField label={repeated ? '只统计符合这些关键词的消息（可选）' : '关键词组合'} rows={4}
          value={rule.keywordGroups.map(group => group.join(' | ')).join('\n')}
          onChange={v => change({ keywordGroups: keywordGroups(v) })} placeholder={'报价单 | 合同\n外发 | 转发'}
          hint={'同一行用 | 分隔，满足任一词即可。不同的行必须同时满足。' + (repeated ? '留空则统计所有符合条件的当前消息。' : '')} />}
      {repeated && <>
        <div className="grid grid-cols-2 gap-3">
          <NumberField label="重复次数阈值" min={1} max={1000} value={rule.minMatches} onChange={minMatches => change({ minMatches })} />
          <NumberField label="重复时间窗" unit="秒" min={1} max={3600} value={rule.repeatWindowSeconds}
            onChange={repeatWindowSeconds => change({ repeatWindowSeconds })} />
        </div>
        <Notice>按 Key、下游用户、路由、模型和文本指纹在单个进程内计数。共享 Key 严格隔离时，缺少网关写入的 x-kiro-user-id 就只审本次。非严格模式下无法识别用户时按 Key 合并。无 Key 或内部重试不累加。</Notice>
      </>}
    </Group>

    <Disclosure title="排除与忽略" summary={rule.exclusions.length + ' 个排除项 · ' + [rule.ignoreQuoted, rule.ignoreNegated, rule.ignoreDiscussion].filter(Boolean).length + ' 项忽略'}>
      <LinesField label="排除词或短语" value={rule.exclusions.join('\n')} onChange={v => change({ exclusions: lines(v) })}
        hint="每行一项。检测文本包含任一排除项时跳过本条规则。" />
      {!repeated && rule.scopes.includes('current_user') && <LinesField label="单轮纯文本全文例外" value={(rule.plainUserExceptions ?? []).join('\n')}
        onChange={v => change({ plainUserExceptions: lines(v) })}
        hint="每行一条正则。只对没有系统、工具和历史的单条用户原文做全文匹配，仅排除本规则。" />}
      <Toggle label="忽略代码和引用" checked={rule.ignoreQuoted} onChange={ignoreQuoted => change({ ignoreQuoted })} />
      <Toggle label="忽略否定要求" checked={rule.ignoreNegated} onChange={ignoreNegated => change({ ignoreNegated })} />
      <Toggle label="忽略解释、实现和讨论" checked={rule.ignoreDiscussion} onChange={ignoreDiscussion => change({ ignoreDiscussion })} />
    </Disclosure>
    <Disclosure title="次数与请求结构" summary={[rule.requireNoTools && '无工具', rule.requireEmptySystem && '系统提示为空',
      rule.maxMessages && '≤ ' + rule.maxMessages + ' 条消息', rule.maxOutputTokens && '≤ ' + rule.maxOutputTokens + ' Token'].filter(Boolean).join(' · ') || '长度、消息数、工具'}>
      <div className="grid gap-3 @lg:grid-cols-2">
        {!regex && <NumberField label="组合窗口字符数" hint="0 表示整段文本" value={rule.windowChars} min={0} max={4096}
          onChange={windowChars => change({ windowChars })} />}
        {!repeated && <NumberField label="至少命中次数" value={rule.minMatches} min={1} max={1000} onChange={minMatches => change({ minMatches })} />}
        <NumberField label="最少文本字符数" min={0} max={8388608} value={rule.minChars} onChange={minChars => change({ minChars })} />
        <Field label="请求的输出上限不得超过"><Input type="number" min={1} max={1000000} aria-label="输出上限条件" value={rule.maxOutputTokens ?? ''}
          placeholder="不限" onChange={e => change({ maxOutputTokens: optionalInt(e.target.value) })} /></Field>
        <Field label="最多消息数"><Input type="number" min={1} max={100000} aria-label="消息数条件" value={rule.maxMessages ?? ''}
          placeholder="不限" onChange={e => change({ maxMessages: optionalInt(e.target.value) })} /></Field>
      </div>
      <Toggle label="要求没有工具定义" checked={rule.requireNoTools} onChange={requireNoTools => change({ requireNoTools })} />
      <Toggle label="要求系统提示为空" checked={rule.requireEmptySystem} onChange={requireEmptySystem => change({ requireEmptySystem })} />
    </Disclosure>
    <Disclosure title="用户前置条件与有序证据" summary={prerequisites || rule.requiredSequence ? '已设置' : '可选'}>
      <LinesField label="用户前置正则" value={(rule.requiredUserPatterns ?? []).join('\n')}
        onChange={v => {
          const patterns = lines(v)
          change({ requiredUserPatterns: patterns, ...(!patterns.length ? { requiredUserRawFullMatch: false } : {}) })
        }}
        hint="额外条件，每行一条。当前或历史用户消息须命中其中一条，助手和工具结果不计。留空取消条件。" />
      <Toggle label="同时匹配原始用户消息全文" checked={!!rule.requiredUserRawFullMatch} disabled={!prerequisites}
        hint="同一条前置正则须覆盖整条用户原文，包括前后文与结尾空白。仍执行忽略设置。"
        onChange={requiredUserRawFullMatch => change({ requiredUserRawFullMatch })} />
      <SequenceEditor rule={rule} change={change} />
    </Disclosure>
    </>}
    <Disclosure title="类别、路由与豁免" summary={(rule.routes.length ? rule.routes.length + ' 个路由' : '全部路由') + ' · ' + rule.exemptKeyIds.length + ' 项豁免'}>
      <Field label="规则类别"><Input aria-label="规则类别" value={rule.category} onChange={e => change({ category: e.target.value })} /></Field>
      <LinesField label="生效路由前缀" value={rule.routes.join('\n')} onChange={v => change({ routes: lines(v) })} hint="每行一个，如 /cc、/ha。留空适用全部入口。" />
      <LinesField label="豁免 Key 标识" value={rule.exemptKeyIds.join('\n')} onChange={v => change({ exemptKeyIds: lines(v) })} hint="每行一个，填写后台 Key ID。请勿填写密钥。" />
    </Disclosure>
    <div className="flex justify-end">
      <Button variant="ghost" size="sm" className="text-destructive" onClick={remove}><Trash2 />删除当前规则</Button>
    </div>
  </div>
}
