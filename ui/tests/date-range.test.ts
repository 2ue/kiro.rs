// Run with: node --test ui/tests/*.test.ts   (Node 22.18+ strips the TypeScript types natively)
import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  EMPTY_RANGE_DRAFT,
  dayPosition,
  draftError,
  draftFromValues,
  draftValues,
  formatRangeLabel,
  isValidDate,
  isValidTime,
  monthGrid,
  normalizeDateInput,
  normalizeDraft,
  normalizeTimeInput,
  pickDay,
  shiftMonth,
  splitLocalDateTime,
} from '../src/lib/date-range.ts'

const TODAY = new Date(2025, 11, 8, 9, 30)

test('dates and times are validated against the real calendar', () => {
  assert.equal(isValidDate('2024-02-29'), true)
  assert.equal(isValidDate('2025-02-29'), false)
  assert.equal(isValidDate('2025-13-01'), false)
  assert.equal(isValidDate('2025-1-1'), false)
  assert.equal(isValidDate(''), false)
  assert.equal(isValidTime('23:59'), true)
  assert.equal(isValidTime('24:00'), false)
  assert.equal(isValidTime('9:30'), false)
})

test('hand-typed dates are normalized, unknown text is rejected', () => {
  assert.equal(normalizeDateInput('2025-12-8', TODAY), '2025-12-08')
  assert.equal(normalizeDateInput('2025/1/5', TODAY), '2025-01-05')
  assert.equal(normalizeDateInput('2025.12.08', TODAY), '2025-12-08')
  assert.equal(normalizeDateInput('2025年12月8日', TODAY), '2025-12-08')
  assert.equal(normalizeDateInput('20251208', TODAY), '2025-12-08')
  assert.equal(normalizeDateInput('25-12-8', TODAY), '2025-12-08')
  assert.equal(normalizeDateInput('12-8', TODAY), '2025-12-08')
  assert.equal(normalizeDateInput('12/08', TODAY), '2025-12-08')
  assert.equal(normalizeDateInput('1208', TODAY), '2025-12-08')
  assert.equal(normalizeDateInput('  ', TODAY), '')
  assert.equal(normalizeDateInput('2025-02-30', TODAY), null)
  assert.equal(normalizeDateInput('tomorrow', TODAY), null)
  assert.equal(normalizeDateInput('2025-12', TODAY), null)
  assert.equal(normalizeDateInput('123', TODAY), null)
})

test('hand-typed times are normalized, out-of-range values are rejected', () => {
  assert.equal(normalizeTimeInput('9'), '09:00')
  assert.equal(normalizeTimeInput('930'), '09:30')
  assert.equal(normalizeTimeInput('0930'), '09:30')
  assert.equal(normalizeTimeInput('9:5'), '09:05')
  assert.equal(normalizeTimeInput('9：30'), '09:30')
  assert.equal(normalizeTimeInput('9.30'), '09:30')
  assert.equal(normalizeTimeInput('9时30分'), '09:30')
  assert.equal(normalizeTimeInput('12:30:45'), '12:30')
  assert.equal(normalizeTimeInput('23:59'), '23:59')
  assert.equal(normalizeTimeInput(''), '')
  assert.equal(normalizeTimeInput('24'), null)
  assert.equal(normalizeTimeInput('12:60'), null)
  assert.equal(normalizeTimeInput('noon'), null)
})

test('local date-time values split with either separator', () => {
  assert.deepEqual(splitLocalDateTime('2025-12-08T10:30'), { date: '2025-12-08', time: '10:30' })
  assert.deepEqual(splitLocalDateTime('2025-12-08 10:30'), { date: '2025-12-08', time: '10:30' })
  assert.deepEqual(splitLocalDateTime('2025-12-08T10:30:15'), { date: '2025-12-08', time: '10:30' })
  assert.equal(splitLocalDateTime('2025-12-08'), null)
  assert.equal(splitLocalDateTime('2025-02-30T10:30'), null)
  assert.equal(splitLocalDateTime('2025-12-08T25:00'), null)
  assert.equal(splitLocalDateTime(''), null)
  assert.deepEqual(draftFromValues('2025-12-08T10:30', ''), { fromDate: '2025-12-08', fromTime: '10:30', toDate: '', toTime: '' })
})

test('month grid is six Monday-first weeks padded with neighbouring days', () => {
  const december = monthGrid(2025, 11)
  assert.equal(december.length, 42)
  assert.deepEqual(december[0], { key: '2025-12-01', day: 1, inMonth: true })
  assert.deepEqual(december[30], { key: '2025-12-31', day: 31, inMonth: true })
  assert.deepEqual(december[41], { key: '2026-01-11', day: 11, inMonth: false })

  const february = monthGrid(2026, 1)
  assert.deepEqual(february[0], { key: '2026-01-26', day: 26, inMonth: false })
  assert.deepEqual(february[6], { key: '2026-02-01', day: 1, inMonth: true })
  assert.equal(february.filter((cell) => cell.inMonth).length, 28)

  assert.deepEqual(shiftMonth(2025, 11, 1), { year: 2026, month: 0 })
  assert.deepEqual(shiftMonth(2026, 0, -1), { year: 2025, month: 11 })
})

test('picking days sets the start first, then the end', () => {
  const first = pickDay(EMPTY_RANGE_DRAFT, 'from', '2025-12-08')
  assert.deepEqual(first, { draft: { fromDate: '2025-12-08', fromTime: '00:00', toDate: '', toTime: '' }, next: 'to' })

  const second = pickDay(first.draft, first.next, '2025-12-10')
  assert.deepEqual(second, { draft: { fromDate: '2025-12-08', fromTime: '00:00', toDate: '2025-12-10', toTime: '23:59' }, next: 'from' })

  // 终点点在起点之前：这一天变成新的起点，终点重新选。
  const earlier = pickDay(first.draft, 'to', '2025-12-05')
  assert.deepEqual(earlier, { draft: { fromDate: '2025-12-05', fromTime: '00:00', toDate: '', toTime: '' }, next: 'to' })

  // 同一天可以既是起点也是终点。
  const sameDay = pickDay(first.draft, 'to', '2025-12-08')
  assert.deepEqual(sameDay.draft, { fromDate: '2025-12-08', fromTime: '00:00', toDate: '2025-12-08', toTime: '23:59' })
})

test('re-picking the start keeps hand-set times and drops an end that is now too early', () => {
  const draft = { fromDate: '2025-12-08', fromTime: '08:15', toDate: '2025-12-10', toTime: '18:00' }
  assert.deepEqual(pickDay(draft, 'from', '2025-12-09'), {
    draft: { fromDate: '2025-12-09', fromTime: '08:15', toDate: '2025-12-10', toTime: '18:00' },
    next: 'to',
  })
  assert.deepEqual(pickDay(draft, 'from', '2025-12-12'), {
    draft: { fromDate: '2025-12-12', fromTime: '08:15', toDate: '', toTime: '' },
    next: 'to',
  })
  // 没有起点时，第一次点击总是定起点。
  assert.equal(pickDay(EMPTY_RANGE_DRAFT, 'to', '2025-12-08').draft.fromDate, '2025-12-08')
})

test('draft values fill default times and honour the separator', () => {
  const draft = { fromDate: '2025-12-08', fromTime: '', toDate: '2025-12-09', toTime: '' }
  assert.deepEqual(draftValues(draft), { from: '2025-12-08T00:00', to: '2025-12-09T23:59' })
  assert.deepEqual(draftValues(draft, ' '), { from: '2025-12-08 00:00', to: '2025-12-09 23:59' })
  assert.deepEqual(draftValues({ ...EMPTY_RANGE_DRAFT, toDate: '2025-12-09', toTime: '12:00' }), { from: '', to: '2025-12-09T12:00' })
  assert.deepEqual(draftValues(EMPTY_RANGE_DRAFT), { from: '', to: '' })
})

test('draft errors explain what blocks the range', () => {
  const complete = { fromDate: '2025-12-08', fromTime: '00:00', toDate: '2025-12-08', toTime: '13:00' }
  assert.equal(draftError(complete, true), null)
  assert.equal(draftError(EMPTY_RANGE_DRAFT, false), null)
  assert.equal(draftError(EMPTY_RANGE_DRAFT, true), '请选择开始和结束时间')
  assert.equal(draftError({ ...complete, toDate: '', toTime: '' }, false), null)
  assert.equal(draftError({ ...complete, toDate: '', toTime: '' }, true), '请选择开始和结束时间')
  assert.equal(draftError({ ...complete, toTime: '00:00' }, true), '开始时间必须早于结束时间')
  assert.equal(draftError({ ...complete, toDate: '2025-12-07' }, false), '开始时间必须早于结束时间')
  assert.equal(draftError({ ...complete, fromDate: '2025-12-8' }, true), '开始日期格式应为 YYYY-MM-DD')
  assert.equal(draftError({ ...complete, toTime: '25:00' }, true), '结束时间格式应为 HH:mm')
  assert.equal(draftError({ ...EMPTY_RANGE_DRAFT, fromTime: '08:00' }, false), '请填写开始日期')
})

test('normalizing a draft tidies what it can and keeps the rest for the error message', () => {
  assert.deepEqual(
    normalizeDraft({ fromDate: '12-8', fromTime: '9', toDate: ' 2025/12/9 ', toTime: '1830' }, TODAY),
    { fromDate: '2025-12-08', fromTime: '09:00', toDate: '2025-12-09', toTime: '18:30' },
  )
  const messy = normalizeDraft({ fromDate: 'soon', fromTime: '99', toDate: '', toTime: '' }, TODAY)
  assert.deepEqual(messy, { fromDate: 'soon', fromTime: '99', toDate: '', toTime: '' })
  assert.equal(draftError(messy, false), '开始日期格式应为 YYYY-MM-DD')
})

test('range label drops the current year and a repeated end date', () => {
  assert.equal(formatRangeLabel('2025-12-08T00:00', '2025-12-08T13:00', TODAY), '12-08 00:00 至 13:00')
  assert.equal(formatRangeLabel('2025-12-01 00:00', '2025-12-08 13:00', TODAY), '12-01 00:00 至 12-08 13:00')
  assert.equal(formatRangeLabel('2024-12-31T22:00', '2025-01-01T02:00', TODAY), '2024-12-31 22:00 至 01-01 02:00')
  assert.equal(formatRangeLabel('2025-12-08T09:00', '', TODAY), '12-08 09:00 起')
  assert.equal(formatRangeLabel('', '2025-12-08T09:00', TODAY), '截至 12-08 09:00')
  assert.equal(formatRangeLabel('', '', TODAY), '')
  assert.equal(formatRangeLabel('garbage', '', TODAY), '')
})

test('calendar cells know where they sit in the range', () => {
  assert.equal(dayPosition('2025-12-08', '2025-12-08', '2025-12-10'), 'start')
  assert.equal(dayPosition('2025-12-09', '2025-12-08', '2025-12-10'), 'inside')
  assert.equal(dayPosition('2025-12-10', '2025-12-08', '2025-12-10'), 'end')
  assert.equal(dayPosition('2025-12-11', '2025-12-08', '2025-12-10'), 'outside')
  assert.equal(dayPosition('2025-12-08', '2025-12-08', '2025-12-08'), 'single')
  assert.equal(dayPosition('2025-12-08', '2025-12-08', ''), 'single')
  assert.equal(dayPosition('2025-12-09', '2025-12-08', ''), 'outside')
  assert.equal(dayPosition('2025-12-10', '', '2025-12-10'), 'single')
})
