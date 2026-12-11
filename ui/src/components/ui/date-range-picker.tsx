import * as React from 'react'
import { CalendarDays, ChevronLeft, ChevronRight, X } from 'lucide-react'
import { cn } from '@/lib/utils'
import {
  EMPTY_RANGE_DRAFT,
  RANGE_ORDER_ERROR,
  dateKey,
  dayPosition,
  draftError,
  draftFromValues,
  draftValues,
  formatRangeLabel,
  isValidDate,
  monthGrid,
  normalizeDateInput,
  normalizeDraft,
  normalizeTimeInput,
  pickDay,
  shiftMonth,
  timeKey,
  type DateTimeSeparator,
  type RangeDraft,
  type RangeSide,
} from '@/lib/date-range'
import { Button } from './button'
import { Input } from './input'
import { Popover, PopoverContent, PopoverTrigger } from './popover'

const WEEKDAYS = ['一', '二', '三', '四', '五', '六', '日']
const SIDE_LABEL: Record<RangeSide, string> = { from: '开始', to: '结束' }

export interface DateTimeRange {
  from: string
  to: string
}

export interface DateTimeRangePickerProps {
  /** 本地时间 `YYYY-MM-DDTHH:mm`（分隔符也可以是空格），没有则为空串。 */
  from: string
  to: string
  /** 点“应用”或清空时触发；编辑过程中不触发。 */
  onChange: (range: DateTimeRange) => void
  /** 输出值里日期与时间之间的分隔符，默认 `T`。 */
  separator?: DateTimeSeparator
  /** 必须同时给出起止；为 false 时允许只限定一端。 */
  requireBoth?: boolean
  clearable?: boolean
  placeholder?: string
  /** 当前没有值时，打开弹层用它预填（例如正在生效的预设范围）。 */
  fallback?: DateTimeRange
  size?: 'sm' | 'default'
  align?: 'start' | 'center' | 'end'
  /** 当前值正在生效时高亮触发按钮（和旁边的预设项互斥时用）。 */
  active?: boolean
  className?: string
  'aria-label'?: string
}

function monthOf(date: string): { year: number; month: number } {
  return { year: Number(date.slice(0, 4)), month: Number(date.slice(5, 7)) - 1 }
}

/** 起止时间选择：日历上依次点起点、终点，也可以直接在输入框里写日期和时间。 */
export function DateTimeRangePicker({
  from,
  to,
  onChange,
  separator = 'T',
  requireBoth = false,
  clearable = true,
  placeholder = '选择时间范围',
  fallback,
  size = 'default',
  align = 'start',
  active = false,
  className,
  'aria-label': ariaLabel = '时间范围',
}: DateTimeRangePickerProps) {
  const [open, setOpen] = React.useState(false)
  const [draft, setDraft] = React.useState<RangeDraft>(EMPTY_RANGE_DRAFT)
  const [side, setSide] = React.useState<RangeSide>('from')
  const [view, setView] = React.useState(() => monthOf(dateKey(new Date())))
  const [hover, setHover] = React.useState<string | null>(null)
  const [attempted, setAttempted] = React.useState(false)

  const today = dateKey(new Date())
  const label = formatRangeLabel(from, to)
  const showClear = clearable && label !== ''

  const handleOpenChange = (next: boolean) => {
    if (next) {
      const current = draftFromValues(from, to)
      const seeded = !current.fromDate && !current.toDate && fallback ? draftFromValues(fallback.from, fallback.to) : current
      setDraft(seeded)
      setSide(seeded.fromDate && !seeded.toDate ? 'to' : 'from')
      setView(monthOf(seeded.toDate || seeded.fromDate || today))
      setHover(null)
      setAttempted(false)
    }
    setOpen(next)
  }

  const setField = (field: keyof RangeDraft, value: string) => setDraft((current) => ({ ...current, [field]: value }))

  /** 失焦时把手输的内容整理成标准写法；认不出来的先留着，点“应用”时再提示。 */
  const settleField = (field: keyof RangeDraft) => {
    const isDate = field === 'fromDate' || field === 'toDate'
    const normalized = isDate ? normalizeDateInput(draft[field]) : normalizeTimeInput(draft[field])
    if (normalized === null) return
    if (normalized !== draft[field]) setField(field, normalized)
    if (isDate && isValidDate(normalized)) setView(monthOf(normalized))
  }

  const chooseDay = (day: string) => {
    const result = pickDay(normalizeDraft(draft), side, day)
    setDraft(result.draft)
    setSide(result.next)
    setHover(null)
    const shown = monthOf(day)
    if (shown.year !== view.year || shown.month !== view.month) setView(shown)
  }

  const endNow = () => {
    const now = new Date()
    setDraft((current) => ({ ...current, toDate: dateKey(now), toTime: timeKey(now) }))
    setView(monthOf(dateKey(now)))
    setSide('from')
  }

  const commit = () => {
    const next = normalizeDraft(draft)
    setDraft(next)
    if (draftError(next, requireBoth)) {
      setAttempted(true)
      return
    }
    onChange(draftValues(next, separator))
    setOpen(false)
  }

  const applyOnEnter = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key === 'Enter' && !event.nativeEvent.isComposing) {
      event.preventDefault()
      commit()
    }
  }

  const settled = normalizeDraft(draft)
  const problem = draftError(settled, requireBoth)
  const message = problem && (attempted || problem === RANGE_ORDER_ERROR) ? problem : null
  const fromDate = isValidDate(settled.fromDate) ? settled.fromDate : ''
  const toDate = isValidDate(settled.toDate) ? settled.toDate : ''
  // 轮到选终点时，鼠标经过的日子先按终点预览（盖过已有的终点），移开后恢复。
  const previewTo = side === 'to' && fromDate && hover && hover >= fromDate ? hover : ''
  const isCurrentMonth = view.year === monthOf(today).year && view.month === monthOf(today).month

  return (
    <Popover open={open} onOpenChange={handleOpenChange}>
      <div className={cn('relative min-w-0', className)}>
        <PopoverTrigger asChild>
          <button
            type="button"
            aria-label={ariaLabel}
            className={cn(
              'flex w-full items-center gap-2 rounded-md border border-input bg-card px-2.5 text-left text-foreground shadow-xs transition-colors',
              'hover:border-border-strong focus-visible:outline-none focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/25',
              'data-[state=open]:border-ring data-[state=open]:ring-2 data-[state=open]:ring-ring/25',
              size === 'sm' ? 'h-8 text-[0.8125rem]' : 'h-9 text-sm',
              showClear && 'pr-8',
              active && 'border-primary/50 bg-primary/5 font-medium',
            )}
          >
            <CalendarDays className={cn('size-4 shrink-0', active ? 'text-primary' : 'text-muted-foreground')} />
            <span className={cn('min-w-0 flex-1 truncate tabular-nums', !label && 'text-muted-foreground/70')}>
              {label || placeholder}
            </span>
          </button>
        </PopoverTrigger>
        {showClear && (
          <button
            type="button"
            aria-label="清空时间范围"
            title="清空时间范围"
            onClick={() => onChange({ from: '', to: '' })}
            className="absolute right-1.5 top-1/2 flex size-5 -translate-y-1/2 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-muted hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
          >
            <X className="size-3.5" />
          </button>
        )}
      </div>

      <PopoverContent align={align} className="w-[19.5rem] p-0">
        <div className="flex items-center justify-between px-3 pt-3">
          <Button variant="ghost" size="icon-xs" aria-label="上个月" onClick={() => setView(shiftMonth(view.year, view.month, -1))}>
            <ChevronLeft />
          </Button>
          <div className="flex items-baseline gap-2">
            <span className="text-sm font-semibold tabular-nums">{view.year} 年 {view.month + 1} 月</span>
            {!isCurrentMonth && (
              <button type="button" className="text-xs font-medium text-link hover:underline" onClick={() => setView(monthOf(today))}>
                回到本月
              </button>
            )}
          </div>
          <Button variant="ghost" size="icon-xs" aria-label="下个月" onClick={() => setView(shiftMonth(view.year, view.month, 1))}>
            <ChevronRight />
          </Button>
        </div>

        <div className="px-3 pb-3 pt-2">
          <div className="grid grid-cols-7 pb-1 text-center text-[0.7rem] font-medium text-muted-foreground">
            {WEEKDAYS.map((day) => <span key={day}>{day}</span>)}
          </div>
          <div className="grid grid-cols-7 gap-y-0.5" onMouseLeave={() => setHover(null)}>
            {monthGrid(view.year, view.month).map((cell) => {
              const position = dayPosition(cell.key, fromDate, previewTo || toDate)
              const solid = position === 'single' || position === 'start' || (position === 'end' && !previewTo)
              return (
                <button
                  key={cell.key}
                  type="button"
                  aria-label={cell.key}
                  aria-pressed={solid}
                  onClick={() => chooseDay(cell.key)}
                  onMouseEnter={() => setHover(cell.key)}
                  onFocus={() => setHover(cell.key)}
                  className={cn(
                    'relative flex h-8 items-center justify-center text-[0.8125rem] tabular-nums transition-colors',
                    'focus-visible:z-10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/60',
                    position === 'outside' && 'rounded-md hover:bg-muted',
                    position === 'inside' && 'bg-primary/10',
                    position === 'single' && 'rounded-md',
                    position === 'start' && 'rounded-l-md',
                    position === 'end' && 'rounded-r-md',
                    solid && 'bg-primary font-semibold text-primary-foreground',
                    !solid && position === 'end' && 'bg-primary/20',
                    !solid && (cell.inMonth ? 'text-foreground' : 'text-muted-foreground/45'),
                  )}
                >
                  {cell.day}
                  {cell.key === today && (
                    <span className={cn('absolute bottom-1 size-1 rounded-full', solid ? 'bg-primary-foreground' : 'bg-brand')} />
                  )}
                </button>
              )
            })}
          </div>
        </div>

        <div className="space-y-2 border-t border-border px-3 py-3">
          {(['from', 'to'] as const).map((key) => (
            <div key={key} className="flex items-center gap-2">
              <button
                type="button"
                aria-pressed={side === key}
                title={`接下来在日历上点选${SIDE_LABEL[key]}日期`}
                onClick={() => setSide(key)}
                className={cn(
                  'w-10 shrink-0 rounded-md py-1.5 text-xs font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50',
                  side === key ? 'bg-primary/10 text-primary' : 'text-muted-foreground hover:bg-muted hover:text-foreground',
                )}
              >
                {SIDE_LABEL[key]}
              </button>
              <Input
                value={draft[`${key}Date`]}
                onChange={(event) => setField(`${key}Date`, event.target.value)}
                onFocus={() => setSide(key)}
                onBlur={() => settleField(`${key}Date`)}
                onKeyDown={applyOnEnter}
                placeholder="YYYY-MM-DD"
                inputMode="numeric"
                aria-label={`${SIDE_LABEL[key]}日期`}
                className="h-8 min-w-0 flex-1 px-2 text-[0.8125rem] tabular-nums"
              />
              <Input
                value={draft[`${key}Time`]}
                onChange={(event) => setField(`${key}Time`, event.target.value)}
                onBlur={() => settleField(`${key}Time`)}
                onKeyDown={applyOnEnter}
                placeholder={key === 'from' ? '00:00' : '23:59'}
                inputMode="numeric"
                aria-label={`${SIDE_LABEL[key]}时间`}
                className="h-8 w-[4.5rem] shrink-0 px-2 text-center text-[0.8125rem] tabular-nums"
              />
            </div>
          ))}
          <p className={cn('min-h-4 text-xs leading-4', message ? 'text-destructive' : 'text-muted-foreground')} role={message ? 'alert' : undefined}>
            {message ?? `点选或输入${SIDE_LABEL[side]}日期，时间留空按 ${side === 'from' ? '00:00' : '23:59'}`}
          </p>
        </div>

        <div className="flex items-center gap-1.5 border-t border-border px-3 py-2.5">
          <Button variant="ghost" size="xs" onClick={() => { setDraft(EMPTY_RANGE_DRAFT); setSide('from'); setAttempted(false) }}>
            清空
          </Button>
          <Button variant="ghost" size="xs" title="把结束时间设为此刻" onClick={endNow}>
            到现在
          </Button>
          <div className="ml-auto flex items-center gap-1.5">
            <Button variant="outline" size="xs" onClick={() => setOpen(false)}>取消</Button>
            <Button size="xs" onClick={commit}>应用</Button>
          </div>
        </div>
      </PopoverContent>
    </Popover>
  )
}
