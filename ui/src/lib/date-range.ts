/**
 * 时间范围选择器的纯逻辑：都按浏览器本地时区处理，精度到分钟。
 * 值的形态与 `datetime-local` 输入框一致（`YYYY-MM-DDTHH:mm`），分隔符也接受空格。
 */

export type DateTimeSeparator = 'T' | ' '
export type RangeSide = 'from' | 'to'

/** 选择器里正在编辑的四个输入框；内容可能是用户还没写完的文本。 */
export interface RangeDraft {
  fromDate: string
  fromTime: string
  toDate: string
  toTime: string
}

export const EMPTY_RANGE_DRAFT: RangeDraft = { fromDate: '', fromTime: '', toDate: '', toTime: '' }
export const DEFAULT_FROM_TIME = '00:00'
export const DEFAULT_TO_TIME = '23:59'
export const RANGE_ORDER_ERROR = '开始时间必须早于结束时间'

const pad = (value: number) => String(value).padStart(2, '0')
const DATE_TIME_PATTERN = /^(\d{4}-\d{2}-\d{2})[T ](\d{2}:\d{2})/

/** 真实存在的 `YYYY-MM-DD`（2 月 30 日这类不算）。 */
export function isValidDate(value: string): boolean {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value)
  if (!match) return false
  const [year, month, day] = [Number(match[1]), Number(match[2]), Number(match[3])]
  if (year < 1970 || month < 1 || month > 12 || day < 1) return false
  return day <= new Date(year, month, 0).getDate()
}

export function isValidTime(value: string): boolean {
  const match = /^(\d{2}):(\d{2})$/.exec(value)
  return !!match && Number(match[1]) <= 23 && Number(match[2]) <= 59
}

export function dateKey(date: Date): string {
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`
}

export function timeKey(date: Date): string {
  return `${pad(date.getHours())}:${pad(date.getMinutes())}`
}

/** 把 `YYYY-MM-DDTHH:mm`（或空格分隔）拆成日期与时间；不合法时返回 null。 */
export function splitLocalDateTime(value: string): { date: string; time: string } | null {
  const match = DATE_TIME_PATTERN.exec(value.trim())
  if (!match || !isValidDate(match[1]) || !isValidTime(match[2])) return null
  return { date: match[1], time: match[2] }
}

export function joinLocalDateTime(date: string, time: string, separator: DateTimeSeparator = 'T'): string {
  return `${date}${separator}${time}`
}

/**
 * 把手输的日期整理成 `YYYY-MM-DD`。接受 `2025-12-8`、`2025/12/08`、`2025.12.8`、`20251208`，
 * 以及省略年份的 `12-8`、`12/08`、`1208`（按 `today` 的年份）。空串返回空串，认不出来返回 null。
 */
export function normalizeDateInput(raw: string, today: Date = new Date()): string | null {
  const text = raw.trim()
  if (!text) return ''
  let year: number
  let month: number
  let day: number
  const parts = text.split(/[-/.\s年月日]+/).filter(Boolean)
  if (parts.some((part) => !/^\d+$/.test(part))) return null
  if (parts.length === 3) {
    ;[year, month, day] = parts.map(Number)
    if (parts[0].length === 2) year += 2000
  } else if (parts.length === 2) {
    year = today.getFullYear()
    ;[month, day] = parts.map(Number)
  } else if (parts.length === 1 && parts[0].length === 8) {
    year = Number(parts[0].slice(0, 4))
    month = Number(parts[0].slice(4, 6))
    day = Number(parts[0].slice(6, 8))
  } else if (parts.length === 1 && parts[0].length === 4) {
    year = today.getFullYear()
    month = Number(parts[0].slice(0, 2))
    day = Number(parts[0].slice(2, 4))
  } else {
    return null
  }
  const value = `${String(year).padStart(4, '0')}-${pad(month)}-${pad(day)}`
  return isValidDate(value) ? value : null
}

/**
 * 把手输的时间整理成 `HH:mm`。接受 `9`（→ 09:00）、`930`、`0930`、`9:5`、`9：30`、`9.30`。
 * 空串返回空串，认不出来或越界返回 null。
 */
export function normalizeTimeInput(raw: string): string | null {
  const text = raw.trim().replace(/[：.\s时分]+/g, ':').replace(/:+$/, '')
  if (!text) return ''
  let hour: number
  let minute: number
  if (/^\d{1,2}:\d{1,2}(:\d{1,2})?$/.test(text)) {
    ;[hour, minute] = text.split(':').map(Number)
  } else if (/^\d{1,2}$/.test(text)) {
    hour = Number(text)
    minute = 0
  } else if (/^\d{3,4}$/.test(text)) {
    hour = Number(text.slice(0, -2))
    minute = Number(text.slice(-2))
  } else {
    return null
  }
  return hour <= 23 && minute <= 59 ? `${pad(hour)}:${pad(minute)}` : null
}

export interface CalendarDay {
  /** `YYYY-MM-DD` */
  key: string
  day: number
  /** 是否属于当前展示的月份；前后补齐的日子为 false。 */
  inMonth: boolean
}

/** 固定 6 行×7 列的月历，周一开头；`month` 从 0 开始。 */
export function monthGrid(year: number, month: number): CalendarDay[] {
  const first = new Date(year, month, 1)
  const lead = (first.getDay() + 6) % 7
  return Array.from({ length: 42 }, (_, index) => {
    const date = new Date(year, month, index - lead + 1)
    return { key: dateKey(date), day: date.getDate(), inMonth: date.getMonth() === first.getMonth() }
  })
}

export function shiftMonth(year: number, month: number, delta: number): { year: number; month: number } {
  const date = new Date(year, month + delta, 1)
  return { year: date.getFullYear(), month: date.getMonth() }
}

export function draftFromValues(from: string, to: string): RangeDraft {
  const start = splitLocalDateTime(from)
  const end = splitLocalDateTime(to)
  return {
    fromDate: start?.date ?? '',
    fromTime: start?.time ?? '',
    toDate: end?.date ?? '',
    toTime: end?.time ?? '',
  }
}

/**
 * 在日历上点一天：先定起点再定终点。终点点在起点之前时，这一天改作新的起点，终点重新选。
 * 返回新的草稿和下一次点击要定的那一端。
 */
export function pickDay(draft: RangeDraft, side: RangeSide, day: string): { draft: RangeDraft; next: RangeSide } {
  if (side === 'from' || !isValidDate(draft.fromDate) || day < draft.fromDate) {
    const keepEnd = isValidDate(draft.toDate) && draft.toDate >= day
    return {
      draft: {
        fromDate: day,
        fromTime: isValidTime(draft.fromTime) ? draft.fromTime : DEFAULT_FROM_TIME,
        toDate: keepEnd ? draft.toDate : '',
        toTime: keepEnd ? draft.toTime : '',
      },
      next: 'to',
    }
  }
  return {
    draft: { ...draft, toDate: day, toTime: isValidTime(draft.toTime) ? draft.toTime : DEFAULT_TO_TIME },
    next: 'from',
  }
}

/** 草稿里两端的最终值；某一端没填日期时为空串。时间留空按起点 00:00、终点 23:59 补。 */
export function draftValues(draft: RangeDraft, separator: DateTimeSeparator = 'T'): { from: string; to: string } {
  const from = draft.fromDate.trim()
    ? joinLocalDateTime(draft.fromDate.trim(), draft.fromTime.trim() || DEFAULT_FROM_TIME, separator)
    : ''
  const to = draft.toDate.trim()
    ? joinLocalDateTime(draft.toDate.trim(), draft.toTime.trim() || DEFAULT_TO_TIME, separator)
    : ''
  return { from, to }
}

/** 草稿不能提交的原因；可以提交时返回 null。`requireBoth` 为 false 时允许只填一端或两端都空。 */
export function draftError(draft: RangeDraft, requireBoth: boolean): string | null {
  const sides = [
    { label: '开始', date: draft.fromDate.trim(), time: draft.fromTime.trim() },
    { label: '结束', date: draft.toDate.trim(), time: draft.toTime.trim() },
  ]
  for (const side of sides) {
    if (!side.date && side.time) return `请填写${side.label}日期`
    if (side.date && !isValidDate(side.date)) return `${side.label}日期格式应为 YYYY-MM-DD`
    if (side.time && !isValidTime(side.time)) return `${side.label}时间格式应为 HH:mm`
  }
  if (requireBoth && sides.some((side) => !side.date)) return '请选择开始和结束时间'
  const { from, to } = draftValues(draft)
  if (from && to && from >= to) return RANGE_ORDER_ERROR
  return null
}

/** 把四个输入框里的文本都整理一遍；认不出来的保留原文，由 `draftError` 报出来。 */
export function normalizeDraft(draft: RangeDraft, today: Date = new Date()): RangeDraft {
  const date = (value: string) => normalizeDateInput(value, today) ?? value.trim()
  const time = (value: string) => normalizeTimeInput(value) ?? value.trim()
  return {
    fromDate: date(draft.fromDate),
    fromTime: time(draft.fromTime),
    toDate: date(draft.toDate),
    toTime: time(draft.toTime),
  }
}

function shortDateTime(value: { date: string; time: string }, currentYear: number): string {
  const date = value.date.startsWith(`${currentYear}-`) ? value.date.slice(5) : value.date
  return `${date} ${value.time}`
}

/** 触发按钮上的文字：今年的日期省略年份，起止在同一天时终点只写时间。两端都没有时返回空串。 */
export function formatRangeLabel(from: string, to: string, today: Date = new Date()): string {
  const start = splitLocalDateTime(from)
  const end = splitLocalDateTime(to)
  const year = today.getFullYear()
  if (start && end) {
    const tail = start.date === end.date ? end.time : shortDateTime(end, year)
    return `${shortDateTime(start, year)} 至 ${tail}`
  }
  if (start) return `${shortDateTime(start, year)} 起`
  if (end) return `截至 ${shortDateTime(end, year)}`
  return ''
}

/** 某一天相对起止日期的位置，用来给日历格子上色。 */
export function dayPosition(day: string, fromDate: string, toDate: string): 'start' | 'end' | 'single' | 'inside' | 'outside' {
  const hasFrom = isValidDate(fromDate)
  const hasTo = isValidDate(toDate)
  if (hasFrom && hasTo && fromDate === toDate && day === fromDate) return 'single'
  if (hasFrom && day === fromDate) return hasTo ? 'start' : 'single'
  if (hasTo && day === toDate) return hasFrom ? 'end' : 'single'
  if (hasFrom && hasTo && day > fromDate && day < toDate) return 'inside'
  return 'outside'
}
