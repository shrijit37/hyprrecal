/** Pure activity aggregation shared by the timeline chart and its detail drawer. */

export type Period = 'day' | 'week' | 'year'

export interface ActivityDatum {
  key: string
  label: string
  count: number
}

/** Only changed capture runs are activity — one rule for chart and drawer. */
export function isChangedCapture(event: unknown): boolean {
  const e = event as Record<string, unknown>
  if (e.event_type !== 'capture_run') return false
  const payload = e.payload as Record<string, unknown> | undefined
  return payload?.status === 'changed'
}

/** The local calendar day of an ISO instant, as `YYYY-MM-DD`. */
export function localDay(at: string): string {
  const d = new Date(at)
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
}

/** The local calendar date of a Date, as `YYYY-MM-DD`. */
export function dateKey(d: Date): string {
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
}

/** Derive per-hour activity for the selected day from capture events. */
export function hourlyActivity(events: unknown[], date: string): ActivityDatum[] {
  const counts = new Array(24).fill(0) as number[]
  for (const event of events) {
    if (!isChangedCapture(event)) continue
    const at = (event as Record<string, unknown>).timestamp as string | undefined
    if (!at || localDay(at) !== date) continue
    const hour = new Date(at).getHours()
    if (hour >= 0 && hour < 24) counts[hour] += 1
  }
  return counts.map((count, hour) => ({
    key: String(hour).padStart(2, '0'),
    label: `${String(hour).padStart(2, '0')}:00`,
    count,
  }))
}

/** Derive per-day activity for the selected week from capture events. */
export function dailyActivity(events: unknown[], weekStart: string): ActivityDatum[] {
  const counts = new Map<string, number>()
  const labels = new Map<string, string>()
  for (let i = 0; i < 7; i += 1) {
    // Parse as a local date and key/label it locally, so weekdays line up with
    // the local days the events are bucketed into.
    const d = new Date(`${weekStart}T00:00:00`)
    d.setDate(d.getDate() + i)
    const key = dateKey(d)
    counts.set(key, 0)
    labels.set(key, d.toLocaleDateString(undefined, { weekday: 'short' }))
  }
  for (const event of events) {
    if (!isChangedCapture(event)) continue
    const at = (event as Record<string, unknown>).timestamp as string | undefined
    if (!at) continue
    const key = localDay(at)
    if (counts.has(key)) counts.set(key, (counts.get(key) ?? 0) + 1)
  }
  return Array.from(counts.entries()).map(([key, count]) => ({
    key,
    label: labels.get(key) ?? key,
    count,
  }))
}

/** Derive per-month activity for the selected year from capture events. */
export function monthlyActivity(events: unknown[], year: number): ActivityDatum[] {
  const counts = new Map<string, number>()
  const labels = new Map<string, string>()
  for (let m = 0; m < 12; m += 1) {
    const d = new Date(year, m, 1)
    const key = `${year}-${String(m + 1).padStart(2, '0')}`
    counts.set(key, 0)
    labels.set(key, d.toLocaleDateString(undefined, { month: 'short' }))
  }
  for (const event of events) {
    if (!isChangedCapture(event)) continue
    const at = (event as Record<string, unknown>).timestamp as string | undefined
    if (!at) continue
    const key = localDay(at).slice(0, 7)
    if (counts.has(key)) counts.set(key, (counts.get(key) ?? 0) + 1)
  }
  return Array.from(counts.entries()).map(([key, count]) => ({
    key,
    label: labels.get(key) ?? key,
    count,
  }))
}

/** Events within the selected hour, day or month, newest first. */
export function eventsForSelection(
  events: unknown[],
  period: Period,
  selected: string | null,
  today: string,
): unknown[] {
  if (!selected) return []
  const out: unknown[] = []
  for (const event of events) {
    if (!isChangedCapture(event)) continue
    const at = (event as Record<string, unknown>).timestamp as string | undefined
    if (!at) continue
    const day = localDay(at)
    let match = false
    if (period === 'day') {
      match = day === today && String(new Date(at).getHours()).padStart(2, '0') === selected
    } else if (period === 'week') match = day === selected
    else if (period === 'year') match = day.slice(0, 7) === selected
    if (match) out.push(event)
  }
  out.sort(
    (a, b) =>
      Number(new Date(String((b as Record<string, unknown>).timestamp))) -
      Number(new Date(String((a as Record<string, unknown>).timestamp))),
  )
  return out
}

/** The chart config: each activity key gets its label. */
export function activityConfig(data: ActivityDatum[]): Record<string, { label: string }> {
  const config: Record<string, { label: string }> = {}
  for (const d of data) config[d.key] = { label: d.label }
  return config
}

/** Whether the period has any captures to show. */
export function hasActivity(data: ActivityDatum[]): boolean {
  return data.some((d) => d.count > 0)
}
