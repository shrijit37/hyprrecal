'use client'

import {
  ChartTooltipContent,
  ChartTooltipRow,
  ChartTooltipSeries,
  ChartTooltipTotal,
} from '@/lib/chart-base'
import {
  ChartLegendToggles,
  ChartTooltipBox,
  type ChartItem,
  type ChartPoint,
  useChartFocus,
  useChartRootValue,
} from '@/lib/chart-root'
import { type ChartTarget, sameTarget } from '@/lib/chart-state'
import { GlideGroupMemory } from '@/lib/glide'
import { Tooltip as TooltipPrimitive } from '@ui-sdk/react/tooltip'
import { type ComponentProps, type ReactNode, useMemo, useState } from 'react'

import { cn } from '@/lib/utils'


/**
 * One toggle for each series, which shows and hides it: its colour fills the
 * swatch while it shows, and only its outline is left once hidden. Pointing
 * at one, or focusing it, brings its series forward. Above the plot, or with
 * `position='bottom'` under it.
 */
function ChartLegend({
  position = 'top',
  className,
  ...props
}: Omit<ComponentProps<'div'>, 'children'> & { position?: 'top' | 'bottom' }) {
  const {
    series,
    config,
    hidden,
    setHidden,
    setEmphasis,
    patternOf,
    messages,
    markerOf,
  } = useChartRootValue()
  return (
    <div
      data-slot='chart-legend'
      role='group'
      aria-label={messages.series}
      className={cn(
        'flex flex-wrap items-center gap-x-1 gap-y-0.5',
        position === 'top' ? 'pb-3 [grid-area:top]' : 'pt-3 [grid-area:bottom]',
        className,
      )}
      {...props}
    >
      <ChartLegendToggles
        series={series}
        labelOf={(key) => config[key]?.label ?? key}
        patternOf={patternOf}
        markerOf={(key) => markerOf(key) ?? undefined}
        hidden={hidden}
        onHiddenChange={setHidden}
        onEmphasisChange={setEmphasis}
      />
    </div>
  )
}

/** What a tooltip of your own gets for what it shows. */
interface ChartTooltipItem {
  /** Its place in the data. */
  index: number
  /** What it shows: its key, its value under the chart's `index`, and its row, which is null for what isn't a row of the data. */
  category: ChartItem
}

type ChartTooltipProps = Omit<
  ComponentProps<typeof ChartTooltipBox>,
  'children' | 'anchor'
> & {
  /** Adds a row with the total of the shown values; on by default when the series stack. */
  total?: boolean
  /** What the tooltip shows for a category; `ChartTooltipContent` by default, which yours can wrap. */
  children?: (item: ChartTooltipItem) => ReactNode
}

/**
 * The tooltip of the category under the pointer, the focus or the keys: its
 * name and each shown series' value, by default above the category's
 * marks. It opens at once, since it follows the pointer like a crosshair
 * rather than opening on a rest, slides from category to category, and goes
 * to where the marks are going when they move.
 */
function ChartTooltip({
  side,
  align = 'center',
  total,
  className,
  children,
  ...props
}: ChartTooltipProps) {
  const { reader, tooltip, status, plot } = useChartRootValue()
  const { focus, setFocus } = useChartFocus()
  const { browse } = reader
  const open = browse !== null && focus !== null && status === 'ready'
  // What it last showed, which it keeps showing while it closes.
  const [shown, setShown] = useState<ChartTarget | null>(null)
  if (focus !== null && !sameTarget(focus, shown)) setShown(focus)
  if (!browse) return null
  const target = focus ?? shown
  const item = target === null ? null : reader.item(target)
  const content =
    target === null
      ? null
      : children && item
        ? children({ index: item.index, category: item })
        : browse.tooltip(target)
  const point = target === null ? null : browse.anchor(target)
  const showing = target !== null && (item !== null || content != null)
  return (
    <GlideGroupMemory>
      <TooltipPrimitive
        controller={tooltip}
        open={open && showing}
        onOpenChange={(next, details) => {
          if (next) return
          // The plot clears it when the pointer leaves or focus goes, so only Escape and a press
          // away from the chart close it here. A press on the chart, or on another chart in its
          // group, leaves the values showing.
          if (details.reason === 'escape-key') {
            setFocus(null)
            return
          }
          if (details.reason !== 'outside-press') return
          const pressed = details.event?.target
          const figure = plot.current?.closest('figure')
          if (
            pressed instanceof Element &&
            (figure?.contains(pressed) || pressed.closest("[data-slot='chart-columns']"))
          )
            return
          setFocus(null)
        }}
      >
        {/* Always in the page, since the plot's trigger points at it from the start. An agent reads
            the values from the chart's table, so the bridge leaves the tooltip out. */}
        <ChartTooltipPopup
          data-agent-hidden
          // A new side starts the popup afresh there, rather than sliding it across the marks.
          key={point?.side}
          point={point}
          side={
            side ??
            (point?.side === 'inline-start'
              ? 'start'
              : point?.side === 'inline-end'
                ? 'end'
                : point?.side)
          }
          align={align}
          className={className}
          {...props}
        >
          {showing ? (
            <ChartTooltipTotal value={total}>{content}</ChartTooltipTotal>
          ) : null}
        </ChartTooltipPopup>
      </TooltipPrimitive>
    </GlideGroupMemory>
  )
}

/**
 * The tooltip's popup, on `point`, where the marks it shows are going, so it
 * never waits behind them. The point is a new anchor only when it moves, as
 * the popup sets its positioning up again for each new anchor.
 */
function ChartTooltipPopup({
  point,
  className,
  ...props
}: ComponentProps<typeof ChartTooltipBox> & { point: ChartPoint | null }) {
  const { plot } = useChartRootValue()
  const x = point?.x ?? 0
  const y = point?.y ?? 0
  const anchor = useMemo(
    () => ({
      getBoundingClientRect: () => {
        const box = plot.current?.getBoundingClientRect()
        if (!box) return new DOMRect()
        return new DOMRect(box.left + x * box.width, box.top + y * box.height, 0, 0)
      },
    }),
    [plot, x, y],
  )
  return (
    <ChartTooltipBox
      sideOffset={8}
      anchor={anchor}
      className={cn('max-w-72 px-2.5 py-2', className)}
      {...props}
    />
  )
}

export {
  ChartLegend,
  ChartTooltip,
  ChartTooltipContent,
  type ChartTooltipItem,
  ChartTooltipRow,
  ChartTooltipSeries,
}
