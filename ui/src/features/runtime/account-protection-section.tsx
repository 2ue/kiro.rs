import { Input, Switch } from '@/components/ui'
import type { RuntimeConfig } from '@/types/api'

function SwitchRow({
  label,
  desc,
  checked,
  disabled,
  onChange,
}: {
  label: string
  desc: string
  checked: boolean
  disabled?: boolean
  onChange: (value: boolean) => void
}) {
  return (
    <label className="flex cursor-pointer items-start justify-between gap-4">
      <span className="space-y-1">
        <span className="block text-sm font-medium">{label}</span>
        <span className="block max-w-3xl text-xs leading-5 text-muted-foreground">{desc}</span>
      </span>
      <Switch checked={checked} disabled={disabled} onCheckedChange={onChange} />
    </label>
  )
}

function MsField({
  label,
  value,
  disabled,
  onChange,
}: {
  label: string
  value: number
  disabled?: boolean
  onChange: (value: number) => void
}) {
  return (
    <label className="space-y-1.5">
      <span className="block text-xs font-medium text-muted-foreground">{label}</span>
      <Input
        type="number"
        min={0}
        max={60000}
        step={10}
        className="w-40"
        disabled={disabled}
        value={Number.isFinite(value) ? value : 0}
        onChange={(event) => onChange(Number(event.target.value))}
      />
    </label>
  )
}

export function AccountProtectionSection({
  draft,
  setConfig,
}: {
  draft: RuntimeConfig
  setConfig: <K extends keyof RuntimeConfig>(key: K) => (value: RuntimeConfig[K]) => void
}) {
  const enabled = Boolean(draft.accountProtectionEnabled)
  const jitterEnabled = enabled && Boolean(draft.accountProtectionRequestJitterEnabled)

  return (
    <div className="space-y-5">
      <section className="space-y-4 rounded-lg border bg-muted/10 p-4">
        <div>
          <div className="text-sm font-semibold">账号防封</div>
          <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
            降低多账号被上游风控关联的概率。设备指纹（每账号独立 machineId）、代理、Region 轮换、429
            冷却等基础能力在各自配置区生效，不受这里的总开关影响。
          </div>
        </div>
        <div className="space-y-4">
          <SwitchRow
            label="防封总开关"
            desc="关闭后，下方的会话粘住账号与请求节拍抖动全部停用，调度退回「每次请求独立选号、无延迟发送」的原始行为。"
            checked={enabled}
            onChange={setConfig('accountProtectionEnabled')}
          />
          <SwitchRow
            label="会话粘住账号"
            desc="同一会话固定由同一账号处理，避免「一个对话在多个账号之间漂移」的关联特征。需要总开关开启。"
            checked={enabled && Boolean(draft.accountProtectionSessionStickyEnabled)}
            disabled={!enabled}
            onChange={setConfig('accountProtectionSessionStickyEnabled')}
          />
          <SwitchRow
            label="请求节拍抖动"
            desc="每次上游对话发送前随机等待一小段时间，打散固定请求节拍；换账号重试的首个路由同样生效。会略微增加响应延迟。需要总开关开启。"
            checked={jitterEnabled}
            disabled={!enabled}
            onChange={setConfig('accountProtectionRequestJitterEnabled')}
          />
        </div>
      </section>

      <section className="space-y-4 rounded-lg border bg-muted/10 p-4">
        <div>
          <div className="text-sm font-semibold">抖动区间</div>
          <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
            每次发送随机等待 min 与 max 之间的毫秒数。默认 30–400ms；设为 0–0 等价于关闭抖动。max 不能超过 60000。
          </div>
        </div>
        <div className="flex flex-wrap items-end gap-4">
          <MsField
            label="最小等待 (ms)"
            value={draft.accountProtectionRequestJitterMinMs}
            disabled={!jitterEnabled}
            onChange={setConfig('accountProtectionRequestJitterMinMs')}
          />
          <MsField
            label="最大等待 (ms)"
            value={draft.accountProtectionRequestJitterMaxMs}
            disabled={!jitterEnabled}
            onChange={setConfig('accountProtectionRequestJitterMaxMs')}
          />
        </div>
        {jitterEnabled
          && draft.accountProtectionRequestJitterMinMs > draft.accountProtectionRequestJitterMaxMs && (
            <div className="rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
              最小等待不能大于最大等待，保存会被拒绝。
            </div>
          )}
      </section>

      <section className="space-y-4 rounded-lg border bg-muted/10 p-4">
        <div>
          <div className="text-sm font-semibold">注入内容丢弃</div>
          <div className="mt-1 max-w-3xl text-xs leading-5 text-muted-foreground">
            Claude Code 会把项目/用户指令（如 AGENTS.md 全文）以 &lt;system-reminder&gt; 块
            注入每条请求；上游内容审查可能因此拒绝响应。开启后这些块在进入转换前被整块
            丢弃，变空的消息一并移除；客户端自身的 system 身份提示不受影响。默认关闭。
          </div>
        </div>
        <SwitchRow
          label="丢弃会话中的系统注入块"
          desc="按 <system-reminder> 开头的文本块整块移除，包含上面的 AGENTS.md 注入内容与任务提醒。"
          checked={Boolean(draft.stripSystemRemindersEnabled)}
          onChange={setConfig('stripSystemRemindersEnabled')}
        />
      </section>
    </div>
  )
}
