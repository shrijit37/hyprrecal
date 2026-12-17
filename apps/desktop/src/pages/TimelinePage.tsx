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
  activityConfig,
  dailyActivity,
  dateKey,
  eventsForSelection,
  hasActivity,
  hourlyActivity,
  localDay,
  monthlyActivity,
  type Period,
} from '@/lib/timeline-activity'

import {
  ActivityIcon,
  CalendarIcon,
  ClockIcon,
  LayoutGridIcon,
} from 'lucide-react'

const PERIODS: Record<Period, { label: string; icon: React.ComponentType<any> }> = {
  day: { label: 'Day', icon: ClockIcon },
  week: { label: 'Week', icon: CalendarIcon },
  year: { label: 'Year', icon: LayoutGridIcon },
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
                    <SummaryList events={selectionEvents} period={period} />
                  </>
                ) : (
                  <>
                    <p className='text-xs text-muted-foreground mb-2'>
                      Monthly inferred summary for {selectedDatum.label}
                    </p>
                    <SummaryList events={selectionEvents} period={period} />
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

function SummaryList({
  events,
  period,
}: {
  events: unknown[]
  period: Exclude<Period, 'day'>
}) {
  // Selection events are all changed capture runs, so group them by the local
  // day (week view) or month (year view) — otherwise every group is identical.
  const groups = useMemo(() => {
    const out: { key: string; title: string; events: unknown[]; span: string }[] = []
    let current: { key: string; title: string; events: unknown[]; span: string } | null =
      null
    for (const event of events) {
      const e = event as Record<string, unknown>
      const at = (e.timestamp as string | undefined) ?? ''
      const key = period === 'week' ? localDay(at) : localDay(at).slice(0, 7)
      const title = new Date(at).toLocaleDateString(
        undefined,
        period === 'week'
          ? { weekday: 'short', month: 'short', day: 'numeric' }
          : { month: 'long', year: 'numeric' },
      )
      if (!current || current.key !== key) {
        if (current) out.push(current)
        current = { key, title, events: [e], span: at }
      } else {
        current.events.push(e)
        if (at < current.span) current.span = at
      }
    }
    if (current) out.push(current)
    return out
  }, [events, period])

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
