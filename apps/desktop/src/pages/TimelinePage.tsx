'use client'

import { useMemo, useState } from 'react'

import { Badge } from '@/components/kino/badge'
import { Button } from '@/components/kino/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/kino/card'
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from '@/components/kino/collapsible'
import {
  Drawer,
  DrawerContent,
  DrawerTitle,
} from '@/components/kino/drawer'
import { Empty, EmptyDescription, EmptyTitle } from '@/components/kino/empty'
import {
  SegmentedControl,
  SegmentedControlItem,
} from '@/components/kino/segmented-control'
import { ChartLegend, ChartTooltip } from '@/components/kino/chart'
import { WaffleChart } from '@/components/kino/waffle-chart'
import { useUiSnapshot } from '@/hooks/use-ui-snapshot'
import { useIsActivePage } from '@/App'
import { formatTime } from '@/lib/format'

import {
  ActivityIcon,
  CalendarIcon,
  ClockIcon,
  LayoutGridIcon,
} from 'lucide-react'

type Period = 'day' | 'week' | 'year'

const PERIODS: Record<Period, { label: string; icon: React.ComponentType<any> }> = {
  day: { label: 'Day', icon: ClockIcon },
  week: { label: 'Week', icon: CalendarIcon },
  year: { label: 'Year', icon: LayoutGridIcon },
}

interface ActivityDatum {
  key: string
  label: string
  count: number
}

/** Only changed capture runs are activity — the single rule for chart and drawer. */
function isChangedCapture(event: unknown): boolean {
  const e = event as Record<string, unknown>
  if (e.event_type !== 'capture_run') return false
  const payload = e.payload as Record<string, unknown> | undefined
  return payload?.status === 'changed'
}

/** The local calendar day of an ISO instant, as `YYYY-MM-DD`. */
function localDay(at: string): string {
  const d = new Date(at)
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
}

/** The local calendar date of a Date, as `YYYY-MM-DD`. */
function dateKey(d: Date): string {
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
}

/** Derive per-hour activity for the selected day from capture events. */
function hourlyActivity(events: unknown[], date: string): ActivityDatum[] {
  const counts = new Array(24).fill(0)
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
function dailyActivity(events: unknown[], weekStart: string): ActivityDatum[] {
  const counts = new Map<string, number>()
  const labels = new Map<string, string>()
  for (let i = 0; i < 7; i += 1) {
    // Parse as a local date, and key/label it locally, so weekdays line up
    // with the local days the events are bucketed into.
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
function monthlyActivity(events: unknown[], year: number): ActivityDatum[] {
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

/** The events that fall within the selected hour, day or month, newest first. */
function eventsForSelection(
  events: unknown[],
  period: Period,
  selected: string | null,
  today: string,
): unknown[] {
  if (!selected) return []
  const out: unknown[] = []
  for (const event of events) {
    // The drawer lists exactly the events the waffle chart counted.
    if (!isChangedCapture(event)) continue
    const at = (event as Record<string, unknown>).timestamp as string | undefined
    if (!at) continue
    const day = localDay(at)
    let match = false
    // A day's selection is an hour key ("00".."23"), not an ISO date prefix.
    if (period === 'day') {
      match =
        day === today &&
        String(new Date(at).getHours()).padStart(2, '0') === selected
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

/** A short label for an event, used as a collapsible title. */
function eventLabel(event: Record<string, unknown>): string {
  const payload = event.payload as Record<string, unknown> | undefined
  const kind = event.event_type as string | undefined
  if (kind === 'capture_run') {
    return `Capture · ${(payload?.status as string | undefined) ?? 'unknown'}`
  }
  if (kind === 'focus_observation') {
    const focus = payload?.focus as Record<string, unknown> | undefined
    const title = (focus?.title as string | undefined) ?? (focus?.class as string | undefined) ?? 'Window'
    return `Focus · ${title}`
  }
  if (kind === 'ocr_result') {
    return `OCR · ${(payload?.language as string | undefined) ?? 'text'}`
  }
  return String(kind ?? 'event')
}

/** A short detail line for an event. */
function eventDetail(event: Record<string, unknown>): string | null {
  const payload = event.payload as Record<string, unknown> | undefined
  const kind = event.event_type as string | undefined
  if (kind === 'capture_run') {
    const status = payload?.status as string | undefined
    const changed = payload?.changed_pixel_count as number | undefined
    return changed !== null && changed !== undefined
      ? `${status} · ${changed}px changed`
      : status ?? null
  }
  if (kind === 'focus_observation') {
    const focus = payload?.focus as Record<string, unknown> | undefined
    const ws = focus?.workspace_name as string | undefined
    return ws ?? null
  }
  return null
}

/** The config for the waffle chart: maps each key to a label. */
function activityConfig(data: ActivityDatum[]): Record<string, { label: string }> {
  const config: Record<string, { label: string }> = {}
  for (const d of data) config[d.key] = { label: d.label }
  return config
}

/** Whether any activity exists for the selected period. */
function hasActivity(data: ActivityDatum[]): boolean {
  return data.some((d) => d.count > 0)
}

/** Timeline: activity by day, week or year, with a right-hand detail sidebar. */
export function TimelinePage() {
  const isActive = useIsActivePage()
  const { raw, error, loading, refresh } = useUiSnapshot(isActive)

  const [period, setPeriod] = useState<Period>('day')
  const [selected, setSelected] = useState<string | null>(null)
  const [sidebarOpen, setSidebarOpen] = useState(false)

  const events = (raw?.events ?? []) as unknown[]
  const today = dateKey(new Date())
  const weekStart = (() => {
    const d = new Date()
    d.setDate(d.getDate() - d.getDay())
    return dateKey(d)
  })()
  const year = new Date().getFullYear()

  const activity = useMemo(() => {
    if (period === 'day') return hourlyActivity(events, today)
    if (period === 'week') return dailyActivity(events, weekStart)
    return monthlyActivity(events, year)
  }, [events, period, today, weekStart, year])

  const selectedDatum = useMemo(
    () => activity.find((d) => d.key === selected) ?? null,
    [activity, selected],
  )

  const selectionEvents = useMemo(
    () => eventsForSelection(events, period, selected, today),
    [events, period, selected, today],
  )

  const config = useMemo(() => activityConfig(activity), [activity])

  const periodInfo = PERIODS[period]

  return (
    <div className='flex min-h-0 flex-col gap-(--surface-gap)'>
      <div className='flex shrink-0 flex-col gap-2'>
        <div className='flex items-center gap-2'>
          <ActivityIcon className='size-4 text-muted-foreground' aria-hidden />
          <span className='text-sm font-medium'>Activity</span>
        </div>
        <SegmentedControl
          aria-label='Time period'
          value={period}
          onValueChange={(next) => {
            setPeriod(next as Period)
            setSelected(null)
            setSidebarOpen(false)
          }}
        >
          {Object.entries(PERIODS).map(([key, info]) => (
            <SegmentedControlItem
              key={key}
              value={key as Period}
              className='min-w-[6rem]'
            >
              <info.icon className='size-4 mr-2' aria-hidden />
              {info.label}
            </SegmentedControlItem>
          ))}
        </SegmentedControl>
      </div>

      <Card className='flex-1 min-h-0'>
        <CardHeader>
          <CardTitle>
            {period === 'day' ? 'Today' : period === 'week' ? 'This week' : String(year)}
          </CardTitle>
          <CardDescription>
            Capture activity by {period === 'day' ? 'hour' : period === 'week' ? 'day' : 'month'}.
            Click a square to open the detail sidebar.
          </CardDescription>
        </CardHeader>
        <CardContent className='flex min-h-0 flex-col gap-(--surface-gap)'>
          {error ? (
            <Empty variant='outline' className='min-h-0 flex-1'>
              <EmptyTitle>Could not load activity</EmptyTitle>
              <EmptyDescription>{error}</EmptyDescription>
              <Button onClick={() => void refresh()}>Retry</Button>
            </Empty>
          ) : loading && !raw ? (
            <Empty variant='outline' className='min-h-0 flex-1'>
              <EmptyTitle>Loading activity…</EmptyTitle>
              <EmptyDescription>Reading the latest capture events.</EmptyDescription>
            </Empty>
          ) : !hasActivity(activity) ? (
            <Empty variant='outline' className='min-h-0 flex-1'>
              <EmptyTitle>No activity recorded yet</EmptyTitle>
              <EmptyDescription>
                Start the daemon to begin capturing windows. Squares appear here
                once there are changed frames to show.
              </EmptyDescription>
            </Empty>
          ) : (
            <div className='min-h-0 flex-1 relative'>
              <WaffleChart
                data={activity as unknown as readonly Record<string, unknown>[]}
                index='key'
                dataKey='count'
                config={config}
                label={periodInfo.label + ' activity'}
                valueLabel='Captures'
                rows={period === 'day' ? 4 : 5}
                columns={period === 'day' ? 6 : 5}
                fill='rows'
                selected={selected}
                onSelectedChange={(key) => {
                  setSelected(key ?? null)
                  setSidebarOpen(key ? true : false)
                }}
              >
                <ChartLegend position='bottom' />
                <ChartTooltip />
              </WaffleChart>
            </div>
          )}
        </CardContent>
      </Card>

      <Drawer
        side='end'
        open={sidebarOpen}
        onOpenChange={setSidebarOpen}
        snapPoints={[0.35, 0.6, 1]}
      >
        <DrawerContent
          className='bg-sidebar w-[min(28rem,90vw)]'
        >
          <DrawerTitle className='text-sm'>
            {selectedDatum ? (
              <>
                <span className='mr-2'>{selectedDatum.label}</span>
                <Badge variant='outline'>
                  {selectedDatum.count} capture{selectedDatum.count === 1 ? '' : 's'}
                </Badge>
              </>
            ) : null}
          </DrawerTitle>
          <div className='p-(--surface-padding-lg) overflow-y-auto'>
            {!selectedDatum ? (
              <div className='text-sm text-muted-foreground text-center py-8'>
                Click a square to see its details.
              </div>
            ) : selectionEvents.length === 0 ? (
              <Empty variant='outline' className='min-h-[12rem]'>
                <EmptyTitle>No events</EmptyTitle>
                <EmptyDescription>
                  No capture events recorded for {selectedDatum.label} yet.
                </EmptyDescription>
              </Empty>
            ) : (
              <div className='flex flex-col gap-2'>
                {period === 'day' ? (
                  <>
                    <p className='text-xs text-muted-foreground mb-2'>
                      Hourly screenshots for {selectedDatum.label}
                    </p>
                    <Collapsible className='w-full'>
                      <CollapsibleTrigger className='w-full'>
                        {selectionEvents.length} screen{selectionEvents.length === 1 ? '' : 's'} captured
                      </CollapsibleTrigger>
                      <CollapsiblePanel className='w-full'>
                        <div className='border border-border rounded-(--surface-radius) bg-card p-(--surface-padding)'>
                          <ScrollEvents events={selectionEvents} />
                        </div>
                      </CollapsiblePanel>
                    </Collapsible>
                  </>
                ) : period === 'week' ? (
                  <>
                    <p className='text-xs text-muted-foreground mb-2'>
                      Daily inferred summary for {selectedDatum.label}
                    </p>
                    <SummaryList events={selectionEvents} />
                  </>
                ) : (
                  <>
                    <p className='text-xs text-muted-foreground mb-2'>
                      Monthly inferred summary for {selectedDatum.label}
                    </p>
                    <SummaryList events={selectionEvents} />
                  </>
                )}
              </div>
            )}
          </div>
        </DrawerContent>
      </Drawer>
    </div>
  )
}

function ScrollEvents({ events }: { events: unknown[] }) {
  return (
    <div className='flex flex-col gap-2 max-h-[24rem] overflow-y-auto scrollbar-thin'>
      {events.map((event, index) => {
        const e = event as Record<string, unknown>
        const at = (e.timestamp as string | undefined) ?? ''
        const time = at ? formatTime(at) : '—'
        return (
          <div
            key={index}
            className='flex items-start gap-2 px-2 py-1.5 text-sm border-b border-border/50 last:border-0'
          >
            <span className='shrink-0 text-muted-foreground w-12'>{time}</span>
            <div className='min-w-0 flex-1'>
              <div className='font-medium text-foreground'>{eventLabel(e)}</div>
              {eventDetail(e) && (
                <div className='text-xs text-muted-foreground'>{eventDetail(e)}</div>
              )}
            </div>
          </div>
        )
      })}
    </div>
  )
}

function SummaryList({ events }: { events: unknown[] }) {
  // Group events into inferred summary entries. Each entry groups consecutive
  // events of the same kind into a "summary" block the user can expand.
  const groups = useMemo(() => {
    const out: { kind: string; title: string; events: unknown[]; span: string }[] = []
    let current: { kind: string; title: string; events: unknown[]; span: string } | null =
      null
    for (const event of events) {
      const e = event as Record<string, unknown>
      const kind = (e.event_type as string | undefined) ?? 'event'
      const title = eventLabel(e)
      const at = (e.timestamp as string | undefined) ?? ''
      if (!current || current.kind !== kind) {
        if (current) out.push(current)
        current = { kind, title, events: [e], span: at }
      } else {
        current.events.push(e)
        if (at < current.span) current.span = at
      }
    }
    if (current) out.push(current)
    return out
  }, [events])

  return (
    <div className='flex flex-col gap-2 max-h-[24rem] overflow-y-auto scrollbar-thin'>
      {groups.map((group, index) => (
        <Collapsible key={index} className='w-full'>
          <CollapsibleTrigger className='w-full'>
            <div className='flex items-center justify-between'>
              <span>{group.title}</span>
              <Badge variant='secondary'>
                {group.events.length}
              </Badge>
            </div>
          </CollapsibleTrigger>
          <CollapsiblePanel className='w-full'>
            <div className='border border-border rounded-(--surface-radius) bg-card p-(--surface-padding) mt-2'>
              <div className='text-xs text-muted-foreground mb-2'>
                {group.span ? formatTime(group.span) : '—'}
              </div>
              <div className='flex flex-col gap-1.5'>
                {group.events.map((e, i) => {
                  const ee = e as Record<string, unknown>
                  const at = (ee.timestamp as string | undefined) ?? ''
                  return (
                    <div key={i} className='flex items-start gap-2 text-sm'>
                      <span className='shrink-0 text-muted-foreground w-12'>{formatTime(at)}</span>
                      <div className='min-w-0 flex-1'>
                        <div className='text-foreground'>{eventLabel(ee)}</div>
                        {eventDetail(ee) && (
                          <div className='text-xs text-muted-foreground'>{eventDetail(ee)}</div>
                        )}
                      </div>
                    </div>
                  )
                })}
              </div>
            </div>
          </CollapsiblePanel>
        </Collapsible>
      ))}
    </div>
  )
}
