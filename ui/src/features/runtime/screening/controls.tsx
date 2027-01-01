import { useState, type ReactNode } from 'react'
import { AlertCircle, ChevronDown } from 'lucide-react'
import {
  Checkbox, Input, Select, SelectContent, SelectItem, SelectTrigger, SelectValue, Switch, Textarea,
} from '@/components/ui'
import { scopeNames } from '@/lib/screening-settings'
import { cn } from '@/lib/utils'
import type { ScreeningScope } from '@/types/api'

export function Group({ title, hint, children, action }: {
  title: string; hint?: ReactNode; children: ReactNode; action?: ReactNode
}) {
  return <section className="min-w-0 space-y-4 rounded-xl border bg-card p-4 sm:p-5">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h4 className="font-semibold">{title}</h4>
      {action}
    </div>
    {hint && <p className="-mt-2 text-[13px] leading-5 text-muted-foreground">{hint}</p>}
    {children}
  </section>
}

export function Disclosure({ title, summary, children, open }: {
  title: string; summary?: ReactNode; children: ReactNode; open?: boolean
}) {
  return <details open={open} className="group/disclosure min-w-0 rounded-xl border bg-card">
    <summary className="flex cursor-pointer list-none items-center gap-3 px-4 py-3.5 marker:hidden [&::-webkit-details-marker]:hidden">
      <span className="shrink-0 text-sm font-medium">{title}</span>
      <span className="ml-auto truncate text-xs text-muted-foreground">{summary}</span>
      <ChevronDown className="size-4 shrink-0 text-muted-foreground transition-transform group-open/disclosure:rotate-180" />
    </summary>
    <div className="space-y-4 border-t p-4">{children}</div>
  </details>
}

export function Notice({ children, warn = false }: { children: ReactNode; warn?: boolean }) {
  return <div role={warn ? 'alert' : 'note'} className={cn(
    'flex items-start gap-2.5 rounded-lg px-3 py-2.5 text-[13px] leading-5',
    warn ? 'bg-amber-50 text-amber-900 dark:bg-amber-500/10 dark:text-amber-200' : 'bg-primary/[.07] text-foreground',
  )}>
    <AlertCircle className={cn('mt-0.5 size-4 shrink-0', !warn && 'text-primary')} />
    <div className="min-w-0 break-words">{children}</div>
  </div>
}

export function Toggle({ label, hint, checked, disabled, onChange, ariaLabel }: {
  label: string; hint?: ReactNode; checked: boolean; disabled?: boolean; onChange: (value: boolean) => void; ariaLabel?: string
}) {
  return <label className={cn('flex items-center justify-between gap-4 text-sm', disabled ? 'text-muted-foreground' : 'cursor-pointer')}>
    <span className="min-w-0">
      <span className="font-medium">{label}</span>
      {hint && <span className="mt-1 block text-xs leading-5 text-muted-foreground">{hint}</span>}
    </span>
    <Switch aria-label={ariaLabel ?? label} disabled={disabled} checked={checked} onCheckedChange={onChange} />
  </label>
}

export function Field({ label, hint, children }: { label: string; hint?: ReactNode; children: ReactNode }) {
  return <label className="block min-w-0 space-y-1.5 text-sm">
    <span className="block font-medium">{label}</span>
    {children}
    {hint && <span className="block text-xs leading-5 text-muted-foreground">{hint}</span>}
  </label>
}

// Keep separators and unfinished lines while typing, while committing parsed values on every keystroke.
export function LinesField({ label, value, onChange, hint, placeholder, rows = 3 }: {
  label: string; value: string; onChange: (value: string) => void; hint?: ReactNode; placeholder?: string; rows?: number
}) {
  const [typing, setTyping] = useState<string>()
  return <Field label={label} hint={hint}>
    <Textarea aria-label={label} className="min-h-16 font-mono text-[13px] leading-5" rows={rows}
      placeholder={placeholder} value={typing ?? value} onBlur={() => setTyping(undefined)}
      onChange={event => { setTyping(event.target.value); onChange(event.target.value) }} />
  </Field>
}

export function NumberField({ label, value, min, max, onChange, hint, unit }: {
  label: string; value: number; min: number; max: number; onChange: (value: number) => void; hint?: string; unit?: string
}) {
  const [empty, setEmpty] = useState(false)
  const invalid = value < min || value > max || !Number.isInteger(value)
  return <Field label={label} hint={invalid ? <span className="text-destructive">请输入 {min} 至 {max.toLocaleString()} 的整数</span> : hint}>
    <span className="relative block">
      <Input aria-label={label} type="number" min={min} max={max} step={1} aria-invalid={invalid}
        value={empty ? '' : value} onBlur={() => setEmpty(false)}
        className={cn('aria-invalid:border-destructive', unit && 'pr-16')}
        onChange={e => { setEmpty(!e.target.value); onChange(Number(e.target.value)) }} />
      {unit && <span className="pointer-events-none absolute inset-y-0 right-3 flex items-center text-xs text-muted-foreground">{unit}</span>}
    </span>
  </Field>
}

export function Choice<T extends string>({ label, value, options, onChange, disabled, hint }: {
  label: string; value: T; options: Record<T, string>; onChange: (value: T) => void; disabled?: boolean; hint?: ReactNode
}) {
  return <Field label={label} hint={hint}>
    <Select value={value} onValueChange={next => onChange(next as T)} disabled={disabled}>
      <SelectTrigger aria-label={label} className="min-w-0 [&>span]:break-all"><SelectValue /></SelectTrigger>
      <SelectContent className="max-w-[calc(100vw-2rem)]">
        {(Object.keys(options) as T[]).map(key => <SelectItem key={key} value={key} className="break-all">{options[key]}</SelectItem>)}
      </SelectContent>
    </Select>
  </Field>
}

export function PresetField({ label, value, options, onChange, placeholder, hint }: {
  label: string; value: string; options: Record<string, string>; onChange: (value: string) => void; placeholder?: string; hint?: ReactNode
}) {
  const keys = Object.keys(options)
  const preset = Object.prototype.hasOwnProperty.call(options, value)
  return <Field label={label} hint={hint}>
    <div className="space-y-2">
      <Select value={value} onValueChange={onChange}>
        <SelectTrigger aria-label={label + '预设'} className="min-w-0 [&>span]:break-all">
          <SelectValue placeholder="选择预设" />
        </SelectTrigger>
        <SelectContent className="max-w-[calc(100vw-2rem)]">
          {keys.map(key => <SelectItem key={key} value={key} className="break-all">{options[key]}（{key}）</SelectItem>)}
          {value && !preset && <SelectItem value={value} className="break-all">自定义：{value}</SelectItem>}
        </SelectContent>
      </Select>
      <Input aria-label={label} value={value} placeholder={placeholder} onChange={e => onChange(e.target.value)} />
    </div>
  </Field>
}

export function Scopes({ label, value, onChange, currentOnly, hint }: {
  label: string; value: ScreeningScope[]; onChange: (next: ScreeningScope[]) => void; currentOnly?: boolean; hint?: ReactNode
}) {
  return <fieldset className="min-w-0 space-y-2">
    <legend className="mb-2 text-sm font-medium">{label}</legend>
    <div className="grid grid-cols-2 gap-2 @lg:grid-cols-4">
      {(Object.keys(scopeNames) as ScreeningScope[]).map(scope => {
        const checked = value.includes(scope)
        return <label key={scope} className={cn(
          'flex min-h-10 items-center gap-2 rounded-lg border px-2.5 text-[13px] font-medium',
          checked && 'border-primary/40 bg-primary/5', currentOnly ? 'text-muted-foreground' : 'cursor-pointer',
        )}>
          <Checkbox checked={checked} disabled={currentOnly} aria-label={scopeNames[scope]}
            onCheckedChange={next => onChange(next ? [...value, scope] : value.filter(v => v !== scope))} />
          {scopeNames[scope]}
        </label>
      })}
    </div>
    {!value.length && <p className="text-xs text-destructive">至少选择一项</p>}
    {hint && <p className="text-xs leading-5 text-muted-foreground">{hint}</p>}
  </fieldset>
}
