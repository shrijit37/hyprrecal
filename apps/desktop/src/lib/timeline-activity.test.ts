// @ts-nocheck -- bun:test types are not part of the app tsconfig
import { describe, expect, test } from 'bun:test'

import {
  activityConfig,
  dailyActivity,
  dateKey,
  eventsForSelection,
  hasActivity,
  hourlyActivity,
  isChangedCapture,
  localDay,
  monthlyActivity,
} from './timeline-activity.ts'

function capture(at, status = 'changed', eventType = 'capture_run') {
  return { event_type: eventType, timestamp: at, payload: { status } }
}

// Built from local components so these assertions hold in every timezone.
const localAt = (y, m, d, h = 0, min = 0) =>
  new Date(y, m - 1, d, h, min).toISOString()

describe('timeline activity', () => {
  test('localDay and dateKey agree for an instant', () => {
    const d = new Date(2026, 9, 25, 14, 30)
    expect(localDay(d.toISOString())).toBe(dateKey(d))
  })

  test('only changed capture runs count as activity', () => {
    expect(isChangedCapture(capture(localAt(2026, 10, 25, 14)))).toBe(true)
    expect(isChangedCapture(capture(localAt(2026, 10, 25, 14), 'idle'))).toBe(false)
    expect(isChangedCapture(capture(localAt(2026, 10, 25, 14), 'changed', 'focus_observation'))).toBe(false)
  })

  test('hourly activity uses the local hour and ignores idle runs', () => {
    const day = dateKey(new Date(2026, 9, 25))
    const events = [
      capture(localAt(2026, 10, 25, 14, 5)),
      capture(localAt(2026, 10, 25, 14, 45)),
      capture(localAt(2026, 10, 25, 9, 10), 'idle'),
      capture(localAt(2026, 10, 26, 14, 10)),
    ]
    const activity = hourlyActivity(events, day)
    expect(activity.find((d) => d.key === '14').count).toBe(2)
    expect(activity.find((d) => d.key === '09').count).toBe(0)
    expect(activity.reduce((sum, d) => sum + d.count, 0)).toBe(2)
  })

  test('daily activity buckets events on their local day', () => {
    const weekStart = dateKey(new Date(2026, 9, 25))
    const events = [
      capture(localAt(2026, 10, 25, 8)),
      capture(localAt(2026, 10, 27, 23, 30)),
      capture(localAt(2026, 10, 26, 8), 'idle'),
    ]
    const days = dailyActivity(events, weekStart)
    expect(days).toHaveLength(7)
    expect(days.find((d) => d.key === dateKey(new Date(2026, 9, 25))).count).toBe(1)
    expect(days.find((d) => d.key === dateKey(new Date(2026, 9, 27))).count).toBe(1)
    expect(days.find((d) => d.key === dateKey(new Date(2026, 9, 26))).count).toBe(0)
  })

  test('monthly activity buckets events by local month', () => {
    const events = [capture(localAt(2026, 10, 31, 23, 59)), capture(localAt(2026, 11, 1, 0, 1))]
    const months = monthlyActivity(events, 2026)
    expect(months).toHaveLength(12)
    expect(months.find((d) => d.key === '2026-10').count).toBe(1)
    expect(months.find((d) => d.key === '2026-11').count).toBe(1)
  })

  test('drawer selection matches the chart counts for a day hour', () => {
    const today = dateKey(new Date(2026, 9, 25))
    const events = [
      capture(localAt(2026, 10, 25, 14, 5)),
      capture(localAt(2026, 10, 25, 14, 45)),
      capture(localAt(2026, 10, 25, 9, 10)),
      capture(localAt(2026, 10, 25, 14, 20), 'idle'),
      capture(localAt(2026, 10, 26, 14, 10)),
    ]
    const selected = eventsForSelection(events, 'day', '14', today)
    expect(selected).toHaveLength(2)
    const chart = hourlyActivity(events, today).find((d) => d.key === '14')
    expect(selected).toHaveLength(chart.count)
  })

  test('hourly activity handles boundary hours and ignores bad timestamps', () => {
    const day = dateKey(new Date(2026, 9, 25))
    const events = [
      capture(localAt(2026, 10, 25, 0, 1)),
      capture(localAt(2026, 10, 25, 23, 59)),
      capture({ ...capture(localAt(2026, 10, 25, 12)), timestamp: 'not-a-date' }),
    ]
    const activity = hourlyActivity(events, day)
    expect(activity[0].key).toBe('00')
    expect(activity[0].count).toBe(1)
    expect(activity[23].key).toBe('23')
    expect(activity[23].count).toBe(1)
    expect(activity.reduce((sum, d) => sum + d.count, 0)).toBe(2)
  })

  test('chart config and activity helper behave for empty data', () => {
    const activity = hourlyActivity([], dateKey(new Date(2026, 9, 25)))
    expect(hasActivity(activity)).toBe(false)
    expect(activityConfig(activity)['14'].label).toBe('14:00')
  })
})
