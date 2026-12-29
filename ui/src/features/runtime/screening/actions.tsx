import { Button, Checkbox, Input, Switch } from '@/components/ui'
import { changeGlobalScreeningPolicy } from '@/lib/request-screening-policy'
import { feeGroups, feeReasons, feeSummary, lines, screeningSummary, type ProtectionSettings } from '@/lib/screening-settings'
import type { RequestScreeningConfig, SessionProtectionConfig } from '@/types/api'
import { Choice, Disclosure, Field, Group, LinesField, Notice, NumberField, Toggle } from './controls'

export type ActionProps = {
  protection: ProtectionSettings
  update: (patch: Partial<SessionProtectionConfig>) => void
}

export function ResponsePanel({ config, onChange, protection: p, update }: ActionProps & {
  config: RequestScreeningConfig; onChange: (next: RequestScreeningConfig) => void
}) {
  const { target, transfer, legacy, paused } = screeningSummary(config)
  const policy = config.globalPolicy
  const codes = { '403': '403 · 拒绝访问', '400': '400 · 请求有误' }
  const action = config.observeOnly ? 'observe' : transfer ? 'transfer' : 'reject'
  const choices = [
    { id: 'observe', label: '仅记录', hint: '保留命中证据，继续后续审核并发往原定上游。上游仍可拒绝请求。' },
    { id: 'reject', label: '直接拒绝', hint: '终止请求。筛查已拦截的请求不再送审，也不再发往模型上游。' },
    { id: 'transfer', label: target ? '转至' + target + '（免检）' : '转至免检池',
      hint: target ? '仅在路由允许、尚未输出且可以重放时尝试一次，目标不可用时不会返回原池。'
        : paused ? '请先启用一个受检池。' : '两个池都受检时没有免检目标。' },
  ]
  return <>
    <Group title="统一命中动作" hint="适用于已封控会话和动作设为拦截的本地规则或模型渠道。单独设为仅记录的规则和渠道会继续后续审核。">
      {policy ? <div className="space-y-2" role="radiogroup" aria-label="统一命中动作">
        {choices.map(({ id, label, hint }) => <label key={id}
          className="flex items-start gap-3 rounded-lg border p-3 text-sm has-checked:border-primary has-checked:bg-primary/5 has-disabled:opacity-60 has-enabled:cursor-pointer">
          <input className="mt-1 shrink-0 accent-primary" type="radio" name="screening-action" aria-label={label} value={id}
            disabled={id === 'transfer' && !target} checked={id === action}
            onChange={() => onChange({ ...config, observeOnly: id === 'observe',
              globalPolicy: changeGlobalScreeningPolicy(policy, { riskFallbackEnabled: id === 'transfer' }) })} />
          <span><span className="block font-semibold">{label}</span>
            <span className="mt-1 block text-[13px] leading-5 text-muted-foreground">{hint}</span></span>
        </label>)}
      </div> : <Notice>当前沿用旧策略，配置全局范围后才能设置命中动作。</Notice>}
      {!legacy && <p className="text-xs leading-5 text-muted-foreground">已封控会话直接执行所选动作，跳过所有审核。关闭总开关或改为两侧受检时，转池自动关闭。</p>}
    </Group>
    <Group title="转池策略" hint="命中信号是否允许转入免检池。总开关是上面的「转至免检池」，这里按信号细分；请求已对外输出过内容时一律不转。">
      {policy ? <>
        <Toggle label="本地规则命中" checked={policy.transferOnLocalRule ?? true}
          onChange={value => onChange({ ...config, globalPolicy: changeGlobalScreeningPolicy(policy, { transferOnLocalRule: value }) })} />
        <Toggle label="内容过滤与第三方审核命中" checked={policy.transferOnContentFiltered ?? true}
          onChange={value => onChange({ ...config, globalPolicy: changeGlobalScreeningPolicy(policy, { transferOnContentFiltered: value }) })} />
        <Toggle label="模型访问受限" checked={policy.transferOnModelAccess ?? true}
          onChange={value => onChange({ ...config, globalPolicy: changeGlobalScreeningPolicy(policy, { transferOnModelAccess: value }) })} />
        <Toggle label="网络安全风险（CYBER）" checked={policy.transferOnCyber ?? false}
          onChange={value => onChange({ ...config, globalPolicy: changeGlobalScreeningPolicy(policy, { transferOnCyber: value }) })} />
        <Toggle label="会话已封禁" checked={policy.transferOnSessionHold ?? false}
          onChange={value => onChange({ ...config, globalPolicy: changeGlobalScreeningPolicy(policy, { transferOnSessionHold: value }) })} />
      </> : <Notice>当前沿用旧策略，配置全局范围后才能设置转池策略。</Notice>}
    </Group>
    <Group title="未附加处理费的拒绝响应" hint="成功附加处理费时以 HTTP 200 返回拒答及用量。其他拒绝可设置 400，提示接入方减少换号重试。">
      <Choice label="首次筛查拦截" value={p.nonRetryableLocalInterception ? '400' : '403'} options={codes}
        onChange={v => update({ nonRetryableLocalInterception: v === '400' })}
        hint="本地规则、内部思考索取检查和第三方审核拦截。与会话保护开关独立。" />
      <Choice label="上游明确拒绝或会话已封禁" value={p.nonRetryableUpstreamRefusal ? '400' : '403'} options={codes}
        onChange={v => update({ nonRetryableUpstreamRefusal: v === '400' })}
        hint="适用于因上游拒绝而终止的请求，以及已封禁会话的后续请求。" />
    </Group>
    <Group title="审核异常处置" hint="审核渠道故障或整体无法判定时的处置方式。默认固定返回 503；「转免检池」仅在只勾选一侧受检时生效，两侧都受检时退回 503。">
      <Choice label="审核无法判定时" value={config.evaluationFailureAction || 'service_unavailable'}
        options={{
          service_unavailable: '固定 503',
          allow: '放行发原池',
          transfer_fallback: '转免检池',
          reject_bad_request: '400 拒绝',
        }}
        onChange={v => onChange({ ...config, evaluationFailureAction: v })}
        hint="放行会保留审核失败证据但不拦截；转免检池同转池约束，目标不可用仍按 503 处理。" />
    </Group>
    <Notice>审核渠道的超时与失败按「审核阶段」中的渠道故障设置处理。输入提取失败或超限时固定返回 503。</Notice>
  </>
}

const actions = [
  ['筛查拦截', '含本地规则、推理提取和第三方审核', 'blockOnLocalRule', null],
  ['内容过滤', 'CONTENT_FILTERED', 'blockContentFilteredSession', null],
  ['网络安全风险', 'CYBER', 'blockCyberSession', null],
  ['模型无法继续对话', 'selected model cannot continue', null, 'disableSelectedModelAccount'],
  ['模型访问受限', 'model_access_restricted', 'blockModelAccessRestrictedSession', 'disableModelAccessRestrictedAccount'],
  ['自定义错误标识', '命中下方任一标识', 'blockMatchedErrorSession', null],
] as const

export function ProtectionPanel({ protection: p, update, paused }: ActionProps & { paused: boolean }) {
  return <>
    <div className="space-y-3 rounded-xl border bg-card p-4">
      <Toggle label="启用会话与账号保护" checked={p.enabled} onChange={enabled => update({ enabled })}
        hint="开启后仅在受检范围内执行下方动作。关闭不会停用筛查规则或清除已有封禁。" />
      <Toggle label="共享 Key 严格隔离" checked={!!p.requireDownstreamUser} disabled={!p.enabled}
        onChange={requireDownstreamUser => update({ requireDownstreamUser })}
        hint="接入网关须覆盖写入 x-kiro-user-id，包含完整分发链和终端用户 ID，例如 a/b/u42，可稳定匿名化。缺少该请求头时只审核本次，不跨请求计数或封控会话。Claude 设备或账号无法替代。" />
      <Toggle label="无会话 ID 时匹配历史前缀" checked={!!p.matchHistoryPrefix} disabled={!p.enabled}
        onChange={matchHistoryPrefix => update({ matchHistoryPrefix })}
        hint="同一 Key 和下游用户优先按会话 UUID 识别。无 UUID 时须完整匹配首条用户输入至被封轮次，至少包含用户、助手、用户三条消息。公共开场无效。非严格模式开启此项后，可用 Claude 元数据中的设备或账号补充用户标识。" />
      {paused && <Notice>当前没有受检的账号池，以下动作暂停执行。</Notice>}
      {p.enabled && <Notice>命中已有封控后直接执行当前统一命中动作，跳过本地规则与所有模型。请在风控记录中填写原因后解封。</Notice>}
    </div>
    <Group title="触发条件与处置动作" hint={p.enabled ? '可分别选择封禁会话和禁用账号。横线表示该条件不支持此动作。' : '保护已关闭，下表保留原设置。启用后可编辑。'}>
      <table className="w-full table-fixed text-left text-sm">
        <caption className="sr-only">会话保护与账号处置</caption>
        <thead className="bg-muted/70 text-xs text-muted-foreground">
          <tr><th className="rounded-l-lg px-2 py-2 font-medium">触发条件</th>
            <th className="w-[4.5rem] text-center font-medium @md:w-24">封禁会话</th>
            <th className="w-[4.5rem] rounded-r-lg text-center font-medium @md:w-24">禁用账号</th></tr>
        </thead>
        <tbody className="divide-y">
          {actions.map(([title, hint, block, disable]) => <tr key={title}>
            <th scope="row" className="px-2 py-3 font-medium">{title}<span className="mt-0.5 block break-all text-xs font-normal leading-4 text-muted-foreground">{hint}</span></th>
            <td className="text-center">{block ? <Switch aria-label={title + '封禁会话'} disabled={!p.enabled} checked={p[block]}
              onCheckedChange={checked => update({ [block]: checked })} /> : <span className="text-muted-foreground">—</span>}</td>
            <td className="text-center">{disable ? <Switch aria-label={title + '禁用账号'} disabled={!p.enabled} checked={p[disable]}
              onCheckedChange={checked => update({ [disable]: checked })} /> : <span className="text-muted-foreground">—</span>}</td>
          </tr>)}
        </tbody>
      </table>
      {(p.disableSelectedModelAccount || p.disableModelAccessRestrictedAccount) && p.enabled && <Notice warn>
        启用禁用账号后，命中的号池账号将被停用并打标。正常账号也可能出现会话拒答，模型权限不足也不代表内容违规。
      </Notice>}
      <p className="text-xs leading-5 text-muted-foreground">仅记录和空回线索不会触发这些动作。</p>
    </Group>
    <Disclosure title="自定义错误标识" summary={p.upstreamErrorMarkers.length + ' 条'} open={p.blockMatchedErrorSession || undefined}>
      <LinesField label="上游错误匹配标识" value={p.upstreamErrorMarkers.join('\n')} rows={5}
        onChange={v => update({ upstreamErrorMarkers: lines(v) })}
        hint="每行一项，最多 64 行，每行最多 256 个字符。只检查上游停止原因、拒答类别、说明和错误字段，包含任一标识即匹配，忽略大小写。" />
      {p.blockMatchedErrorSession && <Notice warn>自定义标识与上表其他条件独立。即使关闭某一信号的专用开关，匹配同名标识仍可触发封禁。</Notice>}
    </Disclosure>
    <Disclosure title="会话如何识别">
      <p className="break-words text-sm leading-6 text-muted-foreground">会话 UUID 可通过 x-kiro-session-id、metadata.session_id 或 metadata.user_id 传递。匹配历史前缀始终需要下游用户标识。保护存储不可用时，受保护的请求返回 503。</p>
    </Disclosure>
  </>
}

export function FeePanel({ protection: p, update }: ActionProps) {
  const fee = p.handlingFee
  const set = (patch: Partial<ProtectionSettings['handlingFee']>) => update({ handlingFee: { ...fee, ...patch } })
  const usd = fee.mode === 'usd'
  return <>
    <div className="space-y-3 rounded-xl border bg-card p-4">
      <Toggle label="启用风险处理费" checked={fee.enabled} onChange={enabled => set({ enabled })}
        hint="独立计费。关闭请求筛查或会话保护后，符合条件的上游拒绝仍可计费。" />
      {fee.enabled && <Notice>{feeSummary(fee)}</Notice>}
    </div>
    <Group title="计费范围" hint="按最终拒绝原因匹配，每次请求最多附加一次。仅完整的上游拒绝可计费。">
      <div className="flex flex-wrap gap-1.5">
        <Button variant="outline" size="xs" onClick={() => set({ chargeableReasons: feeGroups.upstream })}>仅上游漏检</Button>
        <Button variant="outline" size="xs" onClick={() => set({ chargeableReasons: feeGroups.screening })}>仅筛查拦截</Button>
        <Button variant="outline" size="xs" onClick={() => set({ chargeableReasons: feeGroups.all })}>全部风险拒绝</Button>
        <Button variant="ghost" size="xs" onClick={() => set({ chargeableReasons: [] })}>清空</Button>
      </div>
      <div className="grid gap-2 @lg:grid-cols-2">
        {feeGroups.all.map(reason =>
          <label key={reason} className="flex cursor-pointer items-center gap-2 rounded-lg border px-3 py-2 text-sm">
            <Checkbox aria-label={feeReasons[reason]} checked={fee.chargeableReasons.includes(reason)}
              onCheckedChange={checked => set({ chargeableReasons: checked ? [...fee.chargeableReasons, reason]
                : fee.chargeableReasons.filter(v => v !== reason) })} />{feeReasons[reason]}
          </label>)}
      </div>
    </Group>
    <Group title="每次附加用量">
      <Choice label="计算方式" value={fee.mode} onChange={mode => set({ mode })}
        options={{ usd: '按美元折算为输出 Token', output_tokens: '直接指定输出 Token' }} />
      <div className="grid gap-4 @lg:grid-cols-2">
        {usd ? <Field label="每次附加金额（美元）" hint="最多 1,000 美元，支持 8 位小数。">
          <Input aria-label="风险处理费美元金额" inputMode="decimal" value={fee.amountUsd} onChange={e => set({ amountUsd: e.target.value })} />
        </Field> : <NumberField label="每次附加的输出 Token" min={0} max={2147483647} value={fee.outputTokens}
          onChange={outputTokens => set({ outputTokens })} />}
        <NumberField label="单次附加输出 Token 上限" min={0} max={100000} value={fee.maxAddedOutputTokens}
          onChange={maxAddedOutputTokens => set({ maxAddedOutputTokens })} hint="最多 100,000。设为 0 时不附加。" />
      </div>
    </Group>
    <Notice>成功附加处理费后以 HTTP 200 返回拒答及用量。仅记录、放行、空回、权限不足、系统故障、转池成功和可信内部探针均不附加处理费。</Notice>
  </>
}
