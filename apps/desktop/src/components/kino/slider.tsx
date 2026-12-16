'use client'

import { Tooltip } from '@/components/kino/tooltip'
import { numberFormatter, scrubTo, valueAt } from '@/lib/number-format'
import { markResizing } from '@/lib/resize'
import {
  thumbDotClassName,
  trackBoxClassName,
  trackDirClassName,
  trackFillClassName,
  trackHeaderClassName,
  trackLabelClassName,
  trackRootClassName,
  valuePercent,
} from '@/lib/track'
import { isRTL } from '@ui-sdk/core'
import { type PartProps, renderElement } from '@ui-sdk/react/primitive'
import {
  SliderControl as SliderControlPrimitive,
  SliderIndicator as SliderIndicatorPrimitive,
  Slider as SliderPrimitive,
  SliderThumb as SliderThumbPrimitive,
  SliderTrack as SliderTrackPrimitive,
  SliderValue as SliderValuePrimitive,
  type SliderValueChangeReason,
} from '@ui-sdk/react/slider'
import { TooltipContent as TooltipContentPrimitive } from '@ui-sdk/react/tooltip'
import { cva } from 'class-variance-authority'
import {
  type ComponentProps,
  createContext,
  type CSSProperties,
  Fragment,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  use,
  useCallback,
  useId,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
} from 'react'

import { cn } from '@/lib/utils'

/** How many thumbs a value draws: one for a number, one per entry for an array. */
function thumbCount(value: number | readonly number[] | undefined) {
  return Array.isArray(value) ? value.length : 1
}

/**
 * Why each thumb shows its number, by index, -1 for none: the pointer is over
 * it, it is dragged, or the keys moved it last. More than one can be true, on
 * different thumbs.
 */
interface ThumbReveal {
  hovered: number
  dragged: number
  keyed: number
}

type ThumbEvent =
  | { type: 'enter'; thumb: number }
  | { type: 'leave'; thumb: number }
  | { type: 'change'; reason: SliderValueChangeReason; thumb: number }
  | { type: 'commit' }
  | { type: 'press' }
  | { type: 'focus' }
  | { type: 'blur' }

const HIDDEN: ThumbReveal = { hovered: -1, dragged: -1, keyed: -1 }

/**
 * A drag shows the thumb it moves until it is let go, and the keys show the
 * thumb they moved until the pointer presses the track or focus moves.
 */
function revealStep(state: ThumbReveal, event: ThumbEvent): ThumbReveal {
  switch (event.type) {
    case 'enter':
      return { ...state, hovered: event.thumb }
    case 'leave':
      return state.hovered === event.thumb ? { ...state, hovered: -1 } : state
    case 'change':
      return {
        ...state,
        dragged: event.reason === 'drag' ? event.thumb : -1,
        keyed: event.reason === 'step-key' ? event.thumb : -1,
      }
    case 'commit':
      return { ...state, dragged: -1 }
    case 'press':
    case 'focus':
    case 'blur':
      return { ...state, keyed: -1 }
  }
}

/** Whether the thumb at `index` shows its number. */
function thumbShowsValue(state: ThumbReveal, index: number) {
  return state.hovered === index || state.dragged === index || state.keyed === index
}

// In forced colours the fill turns to the system highlight, so a dashed track keeps the invalid state.
const trackInvalidClassName =
  'forced-colors:group-has-aria-invalid/slider:outline-2 forced-colors:group-has-aria-invalid/slider:outline-dashed forced-colors:group-aria-invalid/slider:outline-2 forced-colors:group-aria-invalid/slider:outline-dashed'

/** The control the track sits in: a line's is a thumb tall, a waveform's a field's height, which its bars fill. */
const sliderControlVariants = cva(
  'group/control @container relative flex w-full touch-none items-center select-none data-disabled:pointer-events-none data-disabled:opacity-50',
  {
    variants: {
      variant: { line: 'h-(--control-height-xs)', waveform: 'h-(--control-height)' },
    },
    defaultVariants: { variant: 'line' },
  },
)

/** The track's box: its rail draws its colour, so marks and bars can cut it. */
const sliderTrackVariants = cva(cn(trackBoxClassName, trackInvalidClassName), {
  variants: { variant: { line: '', waveform: 'h-full rounded-none' } },
  defaultVariants: { variant: 'line' },
})

/** The track as the Image cropper draws it, with its colour on the box. */
const sliderTrackClassName = cn('bg-muted', sliderTrackVariants())

/**
 * The rail inside the track, which holds its spans and its fill. Marks and
 * bars cut all three with one mask, so every layer shows the same gaps.
 */
const sliderRailVariants = cva('absolute inset-0 rounded-[inherit]', {
  variants: {
    variant: { line: 'bg-muted', waveform: 'bg-muted-foreground/45' },
    masked: {
      true: '[mask-image:var(--slider-mask)] [mask-size:var(--slider-mask-size)] [mask-position:var(--slider-mask-position)] [mask-repeat:no-repeat] [mask-composite:intersect] forced-colors:bg-[GrayText] rtl:[mask-image:var(--slider-mask-rtl)] rtl:[mask-position:var(--slider-mask-position-rtl)]',
      false: '',
    },
  },
  defaultVariants: { variant: 'line', masked: false },
})

/** A span drawn on the rail, under the fill, such as what has loaded. */
const sliderSpanVariants = cva(
  'absolute inset-y-0 rounded-[inherit] forced-colors:bg-[CanvasText]',
  {
    variants: {
      variant: { line: 'bg-muted-foreground/40', waveform: 'bg-muted-foreground/70' },
    },
    defaultVariants: { variant: 'line' },
  },
)

/** The fill between the thumbs, clipped rather than sized so it moves on the compositor; a waveform's ends square, so it never cuts into a bar. */
const sliderFillVariants = cva(
  cn(
    trackFillClassName,
    'pointer-events-none inset-x-0',
    'transition-[clip-path] duration-(--motion-layout-duration) ease-(--motion-layout-easing) group-data-following/slider:duration-0 motion-reduce:transition-none',
    '[clip-path:inset(0_calc(100%-var(--slider-end)*1%)_0_calc(var(--slider-start)*1%)_round_var(--slider-fill-round,9999px))]',
    'rtl:[clip-path:inset(0_calc(var(--slider-start)*1%)_0_calc(100%-var(--slider-end)*1%)_round_var(--slider-fill-round,9999px))]',
    'group-has-aria-invalid/slider:bg-destructive group-aria-invalid/slider:bg-destructive',
  ),
  {
    variants: {
      variant: { line: '', waveform: 'rounded-none [--slider-fill-round:0px]' },
    },
    defaultVariants: { variant: 'line' },
  },
)

/** A thumb's target, 24px across, or as tall as a waveform's bars. */
const sliderThumbTargetVariants = cva(
  cn(
    'group/thumb absolute start-0 top-1/2 flex [translate:calc(var(--track-dir)*(var(--slider-value)*1cqw-50%))_-50%] items-center justify-center rounded-full data-dragging:z-2 has-focus-visible:z-1',
    // After a press on the track or a key, it glides on `layout`; while dragged, it follows the pointer at once.
    'transition-[translate] duration-(--motion-layout-duration) ease-(--motion-layout-easing) group-data-following/slider:duration-0 group-data-resizing/control:transition-none motion-reduce:transition-none',
  ),
  {
    variants: { variant: { line: 'size-6', waveform: 'h-full w-6' } },
    defaultVariants: { variant: 'line' },
  },
)

// ui-sdk's Field marks a single thumb's input invalid, and a range's group.
const sliderThumbVariants = cva(
  cn(
    thumbDotClassName,
    'border-primary forced-colors:border-[CanvasText]',
    'group-has-aria-invalid/slider:border-destructive group-has-aria-invalid/slider:ring-destructive/20 dark:group-has-aria-invalid/slider:ring-destructive/40',
    'group-aria-invalid/slider:border-destructive group-aria-invalid/slider:ring-destructive/20 dark:group-aria-invalid/slider:ring-destructive/40',
    'group-data-disabled/slider:ring-0',
  ),
  {
    variants: {
      variant: {
        line: 'bg-background size-4 shadow-sm',
        // A line across the bars, past their top and bottom, with a gap of the page's colour around it so it reads against the played bars.
        waveform:
          'bg-primary h-full w-1 shadow-[0_0_0_2px_var(--background)] group-has-aria-invalid/slider:bg-destructive group-aria-invalid/slider:bg-destructive',
      },
    },
    defaultVariants: { variant: 'line' },
  },
)

const sliderThumbClassName = sliderThumbVariants()

/** How wide a mark's gap in the track is, in pixels. */
const MARK_GAP = 3

/**
 * The stops of a mask that cuts a gap in the track at each mark, from the
 * track's start, for a `linear-gradient`; empty with no mark inside the
 * track. A mark at either end cuts nothing, since the track ends there.
 */
function markMask(marks: readonly number[], min: number, max: number) {
  const at = [
    ...new Set(
      marks
        .filter((mark) => mark > min && mark < max)
        .map((mark) => valuePercent(mark, min, max)),
    ),
  ].sort((a, b) => a - b)
  return at
    .map(
      (percent) =>
        `#000 calc(${percent}% - ${MARK_GAP / 2}px), transparent 0 calc(${percent}% + ${MARK_GAP / 2}px), #000 0`,
    )
    .join(', ')
}

/**
 * Spans of the value's scale as percentages of the track, inside it, in
 * order and joined where they overlap or touch, so each is drawn once.
 */
function spanPercents(
  spans: readonly (readonly [number, number])[],
  min: number,
  max: number,
): [number, number][] {
  const sorted = spans
    .map(
      ([from, to]) => [valuePercent(from, min, max), valuePercent(to, min, max)] as const,
    )
    .map(([from, to]) => [Math.min(from, to), Math.max(from, to)] as [number, number])
    .filter(([from, to]) => to > from)
    .sort((a, b) => a[0] - b[0])
  const merged: [number, number][] = []
  for (const [from, to] of sorted) {
    const last = merged.at(-1)
    if (last && from <= last[1]) last[1] = Math.max(last[1], to)
    else merged.push([from, to])
  }
  return merged
}

/**
 * The value under a pointer at `x` across a track that spans `box`, on the
 * slider's steps from `min`, as a press there would set it.
 */
function pointerValue(
  x: number,
  box: { left: number; width: number },
  rtl: boolean,
  min: number,
  max: number,
  step: number,
) {
  if (box.width <= 0 || max <= min) return min
  const along = Math.min(1, Math.max(0, (x - box.left) / box.width))
  return scrubTo(valueAt(rtl ? 1 - along : along, { min, max }), { min, max, step }).value
}

/**
 * `levels` resampled to `count` bars, each the loudest level its share of
 * them covers, so a short peak still shows; with fewer levels than bars,
 * each level spans several. Each is clamped to 0 to 1.
 */
function levelsAt(levels: readonly number[], count: number) {
  if (count <= 0) return []
  if (levels.length === 0) return Array.from({ length: count }, () => 0)
  const clamp = (level: number) =>
    Number.isFinite(level) ? Math.min(1, Math.max(0, level)) : 0
  return Array.from({ length: count }, (_, index) => {
    const from = Math.floor((index * levels.length) / count)
    const to = Math.max(from + 1, Math.floor(((index + 1) * levels.length) / count))
    return Math.max(...levels.slice(from, to).map(clamp))
  })
}

/** How wide one bar of a waveform is, and the space after it, in pixels. */
const BAR = 2
const BAR_GAP = 1
/** The shortest bar, as a share of the track's height, so a quiet moment still shows. */
const QUIET = 0.08
/** How much of the track's height the loudest bar takes, so the thumb's line runs past every bar. */
const LOUDEST = 0.7

/** A mask of bars, one per level, as an SVG image drawn 3px a bar, so each bar sits on whole pixels. */
function waveMask(bars: readonly number[]) {
  const width = bars.length * (BAR + BAR_GAP)
  const path = bars
    .map((level, index) => {
      const height = Math.round(Math.max(QUIET, level) * LOUDEST * 1000) / 10
      return `M${index * (BAR + BAR_GAP)} ${Math.round((100 - height) * 5) / 10}h${BAR}v${height}h-${BAR}z`
    })
    .join('')
  const svg = `<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 ${width} 100' preserveAspectRatio='none'><path d='${path}'/></svg>`
  return `url("data:image/svg+xml,${encodeURIComponent(svg)}")`
}

/** The slider's label's id, for its thumbs or its group, and the text the visible value shows. */
const SliderContext = createContext<{
  labelId: string
  labelled: (on: boolean) => void
  display: (value: number) => string
} | null>(null)

// ui-sdk places a thumb with `inset-inline` and the fill with `width`, which
// motion.md won't let us animate. The thumb is pinned to the start and moved
// with `translate`, against the control's width (`cqw`: the control is a size
// container), and the fill is clipped, so both glide on the compositor.

type SliderVariant = 'line' | 'waveform'

/** How the track is drawn: a line, or bars of sound. */
type SliderLook =
  | { variant?: 'line'; levels?: never }
  | {
      variant: 'waveform'
      /** Bars of sound along the track, each 0 to 1, resampled to its width; the thumb is a line across them. */
      levels: readonly number[]
    }

type SliderProps<Value extends number | number[]> = Omit<
  ComponentProps<typeof SliderPrimitive<Value>>,
  'orientation' | 'format' | 'className' | 'children'
> &
  SliderLook & {
    className?: string
    /**
     * How the value is written, in its thumb's number and in `SliderValue`:
     * number format options, or a function of the value, such as a stop's
     * label on a scale that isn't even (`100+`).
     */
    format?: Intl.NumberFormatOptions | ((value: number) => string)
    /** What a screen reader hears for a value, from its written form; the written form by default. */
    getAriaValueText?: (formatted: string, value: number) => string
    /** Names the thumb at `index` of a range, such as "Lowest price". */
    getAriaLabel?: (index: number) => string
    /** Names a slider that has no `SliderLabel` or Field. */
    'aria-label'?: string
    /** The label and value, in a row above the track. */
    children?: ReactNode
    /** Values that split the track, such as chapter starts: a gap in the track at each. */
    marks?: readonly number[]
    /** Spans drawn on the track under the value, lighter, such as what has loaded: `[from, to]` in the value's scale. */
    spans?: readonly (readonly [number, number])[]
    /**
     * With it, a pill follows the pointer over the track with the value there,
     * written by this, such as "Interrupting 8:16", and moves to the thumb
     * over it, while it is dragged and after a key, in place of its number.
     * Never on a range.
     */
    preview?: (value: number) => string
    /** The value under the pointer while it is over the track, and null once it leaves, such as for a picture of that moment. Never on a range. */
    onPreviewChange?: (value: number | null) => void
    /**
     * A picture over `preview`'s pill, such as a frame of a video at the
     * pointer, which moves with the pill and stays inside the track's ends.
     * It draws itself from `onPreviewChange`, so it alone renders as the
     * pointer moves.
     */
    previewPicture?: ReactNode
  }

/** How many bars of a waveform fit across `control`, as it resizes; 0 without one. */
function useBarCount(control: HTMLElement | null) {
  const [count, setCount] = useState(0)
  useLayoutEffect(() => {
    if (!control) return
    const measure = () =>
      setCount(Math.floor((control.clientWidth + BAR_GAP) / (BAR + BAR_GAP)))
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(control)
    return () => observer.disconnect()
  }, [control])
  return control ? count : 0
}

function Slider<Value extends number | number[]>({
  className,
  children,
  value,
  defaultValue,
  min = 0,
  max = 100,
  step = 1,
  format,
  locale,
  disabled,
  onValueChange,
  onValueCommit,
  onFocus,
  onBlur,
  getAriaLabel,
  getAriaValueText,
  'aria-label': ariaLabel,
  'aria-describedby': ariaDescribedBy,
  style,
  variant = 'line',
  levels,
  marks,
  spans,
  preview,
  onPreviewChange,
  previewPicture,
  ...props
}: SliderProps<Value>) {
  const count = thumbCount(value ?? defaultValue)
  const labelId = useId()
  const [hasLabel, setHasLabel] = useState(false)
  const [reveal, send] = useReducer(revealStep, HIDDEN)
  const formatter = numberFormatter(locale, typeof format === 'function' ? {} : format)
  const display = useCallback(
    (next: number) =>
      typeof format === 'function' ? format(next) : formatter.format(next),
    [format, formatter],
  )
  const context = useMemo(
    () => ({ labelId, labelled: setHasLabel, display }),
    [labelId, display],
  )
  const [control, setControl] = useState<HTMLDivElement | null>(null)
  const controlRef = useCallback((element: HTMLDivElement | null) => {
    setControl(element)
    // Thumbs sit in `cqw`, so while the slider resizes they move at once.
    return markResizing(element)
  }, [])
  const range = count > 1
  const waveform = variant === 'waveform'
  const bars = useBarCount(waveform ? control : null)
  const loaded = useMemo(() => spanPercents(spans ?? [], min, max), [spans, min, max])
  const mask = useMemo(() => {
    const stops = markMask(marks ?? [], min, max)
    const wave = waveform ? levelsAt(levels ?? [], bars) : []
    if (!stops && wave.length === 0) return null
    // The mask's layers: the marks' gaps across the whole track, and the bars from its start, each on whole pixels.
    const layer = <T,>(cut: T, bars: T) => [
      ...(stops ? [cut] : []),
      ...(wave.length > 0 ? [bars] : []),
    ]
    const layers = (rtl: boolean) =>
      layer(
        `linear-gradient(to ${rtl ? 'left' : 'right'}, ${stops})`,
        waveMask(rtl ? [...wave].reverse() : wave),
      )
    const sizes = layer('100% 100%', `${wave.length * (BAR + BAR_GAP)}px 100%`)
    const places = (rtl: boolean) => layer('0 0', rtl ? '100% 0' : '0 0')
    return {
      '--slider-mask': layers(false).join(', '),
      '--slider-mask-rtl': layers(true).join(', '),
      '--slider-mask-size': sizes.join(', '),
      '--slider-mask-position': places(false).join(', '),
      '--slider-mask-position-rtl': places(true).join(', '),
    } as CSSProperties
  }, [marks, min, max, waveform, levels, bars])
  const readout = preview !== undefined && !range
  const previewing = usePreview({
    control,
    off: range,
    min,
    max,
    step,
    preview,
    onPreviewChange,
  })

  return (
    <SliderContext value={context}>
      <SliderPrimitive<Value>
        value={value}
        defaultValue={defaultValue}
        min={min}
        max={max}
        step={step}
        locale={locale}
        disabled={disabled}
        format={(next) => {
          if (next === null) return ''
          return getAriaValueText ? getAriaValueText(display(next), next) : display(next)
        }}
        onValueChange={(next, details) => {
          send({
            type: 'change',
            reason: details.reason,
            thumb: details.thumb ?? -1,
          })
          onValueChange?.(next, details)
        }}
        onValueCommit={(next, details) => {
          send({ type: 'commit' })
          onValueCommit?.(next, details)
        }}
        onFocus={(event) => {
          send({ type: 'focus' })
          onFocus?.(event)
        }}
        onBlur={(event) => {
          send({ type: 'blur' })
          onBlur?.(event)
        }}
        aria-label={range ? ariaLabel : undefined}
        aria-labelledby={range && hasLabel && !ariaLabel ? labelId : undefined}
        style={(state) =>
          ({
            ...(typeof style === 'function' ? style(state) : style),
            '--slider-start': range
              ? valuePercent([state.value].flat()[0] ?? min, min, max)
              : 0,
            '--slider-end': valuePercent([state.value].flat().at(-1) ?? min, min, max),
          }) as CSSProperties
        }
        // ui-sdk marks a press on the track as dragging too, which still glides; only a drag follows at once.
        data-following={reveal.dragged >= 0 || undefined}
        className={cn(trackRootClassName, 'group/slider', className)}
        {...props}
      >
        {(state) => {
          const values = [state.value].flat()
          return (
            <>
              {children ? (
                <div data-slider-header='' className={trackHeaderClassName}>
                  {children}
                </div>
              ) : null}
              <SliderControlPrimitive
                ref={controlRef}
                onPointerDown={() => send({ type: 'press' })}
                onPointerMove={previewing.move}
                onPointerLeave={previewing.leave}
                className={sliderControlVariants({ variant })}
              >
                <SliderTrackPrimitive className={sliderTrackVariants({ variant })}>
                  <span
                    aria-hidden
                    data-slider-rail=''
                    style={mask ?? undefined}
                    className={cn(
                      sliderRailVariants({ variant, masked: mask !== null }),
                      // Bars are measured once the control is on the page: until then a waveform draws no rail, never a solid block.
                      waveform && bars === 0 && 'invisible',
                    )}
                  >
                    {loaded.map(([from, to]) => (
                      <span
                        key={`${from}-${to}`}
                        data-slider-span=''
                        style={{
                          insetInlineStart: `${from}%`,
                          insetInlineEnd: `${100 - to}%`,
                        }}
                        className={sliderSpanVariants({ variant })}
                      />
                    ))}
                    <SliderIndicatorPrimitive
                      // ui-sdk sizes the fill with `width`, which moves on the main thread: it stays the track's width and is clipped instead.
                      render={(fill) => <span {...fill} style={undefined} />}
                      className={sliderFillVariants({ variant })}
                    />
                  </span>
                  {Array.from({ length: count }, (_, index) => (
                    // oxlint-disable-next-line react/no-array-index-key -- a thumb is its index in the value
                    <Fragment key={index}>
                      <SliderThumbPrimitive
                        index={index}
                        // A range's thumbs take the slider's name too, unless `getAriaLabel` names each.
                        aria-label={getAriaLabel?.(index) ?? ariaLabel}
                        aria-labelledby={
                          getAriaLabel || ariaLabel || !hasLabel ? undefined : labelId
                        }
                        aria-describedby={ariaDescribedBy}
                        // ui-sdk places a thumb with `inset-inline`, which moves on the main thread, so the thumb takes our place instead.
                        render={(thumb, { percent }) => (
                          <div
                            {...thumb}
                            style={{ '--slider-value': percent } as CSSProperties}
                          />
                        )}
                        onPointerEnter={() => send({ type: 'enter', thumb: index })}
                        onPointerLeave={() => send({ type: 'leave', thumb: index })}
                        className={sliderThumbTargetVariants({ variant })}
                      >
                        <span aria-hidden className={sliderThumbVariants({ variant })} />
                      </SliderThumbPrimitive>
                      {readout ? null : (
                        <SliderThumbValue
                          control={control}
                          variant={variant}
                          open={!state.disabled && thumbShowsValue(reveal, index)}
                          following={reveal.dragged >= 0}
                          percent={valuePercent(values[index] ?? min, min, max)}
                        >
                          {display(values[index] ?? min)}
                        </SliderThumbValue>
                      )}
                    </Fragment>
                  ))}
                  {readout ? (
                    // One pill, at the pointer or at the thumb, so it moves between them rather than closing.
                    <SliderPreview
                      control={control}
                      variant={variant}
                      open={
                        !state.disabled &&
                        (previewing.shown || thumbShowsValue(reveal, 0))
                      }
                      held={thumbShowsValue(reveal, 0) ? (values[0] ?? min) : null}
                      following={reveal.dragged >= 0}
                      hold={previewing.hold}
                      slideRef={previewing.slideRef}
                      textRef={previewing.textRef}
                      picture={previewPicture}
                    />
                  ) : null}
                </SliderTrackPrimitive>
              </SliderControlPrimitive>
            </>
          )
        }}
      </SliderPrimitive>
    </SliderContext>
  )
}

/** A thumb's place and whether its number shows, with where the thumb was the render before. */
interface ValueTrail {
  percent: number
  open: boolean
  from: number
}

/**
 * Where a thumb's number appears: where the thumb was the render before, so
 * it glides with a thumb that the same change moves, such as a key that both
 * moves it and shows its number. Unchanged, it returns the same trail.
 */
function trailStep(trail: ValueTrail, percent: number, open: boolean): ValueTrail {
  if (trail.percent === percent && trail.open === open) return trail
  return { percent, open, from: trail.percent }
}

/**
 * The line a value's pill is placed above, as wide as the control: through
 * its middle, or along its top for a waveform, whose bars fill it. The pill
 * then slides along it in CSS, in step with the thumb, rather than being
 * placed again on every frame.
 */
function pillLine(control: HTMLElement, variant: SliderVariant) {
  const above = variant === 'waveform'
  return {
    getBoundingClientRect() {
      const box = control.getBoundingClientRect()
      return new DOMRect(box.left, box.top + (above ? 0 : box.height / 2), box.width, 0)
    },
  }
}

/**
 * Where a pill sits along the control (a size container): centred on
 * `--slider-value` (from 0 to 100), but never past either end, so it stays
 * over the track at the ends and on a narrow slider.
 */
const pillPlaceClassName =
  'absolute start-0 bottom-0 w-max max-w-full [translate:calc(var(--track-dir)*clamp(0px,var(--slider-value)*1cqw_-_50%,100cqw_-_100%))_0]'

/** How the pill, and a picture over it, rise out of the track and sink back into it, from a little below and a little smaller. */
const pillMotionClassName = cn(
  'origin-bottom group-data-ending-style/value:[transform:translateY(var(--slider-value-rise,6px))_scale(0.95)] group-data-ending-style/value:opacity-0 group-data-starting-style/value:[transform:translateY(var(--slider-value-rise,6px))_scale(0.95)] group-data-starting-style/value:opacity-0',
  '[transition:transform_var(--motion-enter-duration)_var(--motion-enter-easing),opacity_var(--motion-enter-duration)_var(--motion-enter-easing)] group-data-ending-style/value:[transition:transform_var(--motion-exit-duration)_var(--motion-exit-easing),opacity_var(--motion-exit-duration)_var(--motion-exit-easing)] motion-reduce:[transition-property:opacity] motion-reduce:group-data-ending-style/value:[transform:none] motion-reduce:group-data-starting-style/value:[transform:none]',
)

const sliderPillClassName = cn(
  'bg-primary text-primary-foreground block h-6 max-w-full truncate rounded-full px-2 text-xs leading-6 font-medium tabular-nums shadow-md forced-colors:border',
  pillMotionClassName,
)

/**
 * A pill over the track, in Kino's Tooltip: in the top layer, so no box that
 * clips, such as a Card, cuts it off. The tooltip is as wide as the control,
 * and what it holds slides along it.
 */
function SliderPill({
  control,
  variant,
  open,
  children,
}: {
  control: HTMLElement | null
  variant: SliderVariant
  open: boolean
  children: ReactNode
}) {
  const anchor = useMemo(
    () => (control ? pillLine(control, variant) : null),
    [control, variant],
  )
  return (
    <Tooltip open={open && anchor !== null}>
      <TooltipContentPrimitive
        anchor={anchor}
        side='top'
        align='start'
        // Over a line, the thumb's 8px radius and a 6px gap above the track's middle; over bars, the gap above them.
        sideOffset={variant === 'waveform' ? 6 : 14}
        aria-hidden
        // The pill repeats a value the thumb says itself.
        data-agent-hidden
        className={cn(
          trackDirClassName,
          'group/value @container pointer-events-none isolate h-0 w-(--anchor-width) overflow-visible',
        )}
      >
        {children}
      </TooltipContentPrimitive>
    </Tooltip>
  )
}

/** A thumb's number, above it. */
function SliderThumbValue({
  control,
  variant,
  open,
  following,
  percent,
  children,
}: {
  control: HTMLElement | null
  variant: SliderVariant
  open: boolean
  /** A thumb is dragged, so the number trails it a little. */
  following: boolean
  /** Where the thumb is along the track, from 0 to 100. */
  percent: number
  children: ReactNode
}) {
  const [trail, setTrail] = useState<ValueTrail>({
    percent,
    open,
    from: percent,
  })
  const next = trailStep(trail, percent, open)
  if (next !== trail) setTrail(next)
  return (
    <SliderPill control={control} variant={variant} open={open}>
      <div
        data-following={following || undefined}
        style={
          {
            '--slider-value': percent,
            '--slider-from': next.from,
          } as CSSProperties
        }
        className={cn(
          pillPlaceClassName,
          // It appears where the thumb was, so it glides beside a thumb that the keys moved.
          'starting:[translate:calc(var(--track-dir)*clamp(0px,var(--slider-from)*1cqw_-_50%,100cqw_-_100%))_0]',
          // Glides with the thumb after a press or a key, trails it a little while dragged, and moves at once while the slider resizes.
          'transition-[translate] duration-(--motion-layout-duration) ease-(--motion-layout-easing) group-data-resizing/control:transition-none data-following:duration-(--motion-press-duration) data-following:ease-(--motion-press-easing) motion-reduce:transition-none',
        )}
      >
        <span data-slider-thumb-value='' className={sliderPillClassName}>
          {children}
        </span>
      </div>
    </SliderPill>
  )
}

/**
 * With `preview`, the slider's one pill: at the pointer while it is over the
 * track, with the value there, and at the thumb while the thumb is hovered,
 * dragged or moved by a key, with its value, in the same words. It moves
 * between the two on `layout` rather than closing. The pointer sets its place
 * and words straight on the page as it moves (`usePreview`), so following it
 * renders nothing.
 */
function SliderPreview({
  control,
  variant,
  open,
  held,
  following,
  hold,
  slideRef,
  textRef,
  picture,
}: {
  control: HTMLElement | null
  variant: SliderVariant
  open: boolean
  picture?: ReactNode
  /** The thumb's value while the pill is at the thumb, null while it is at the pointer. */
  held: number | null
  /** The thumb is dragged, so the pill follows it at once. */
  following: boolean
  hold: (value: number | null, following: boolean) => void
  slideRef: (element: HTMLDivElement | null) => void
  textRef: (element: HTMLSpanElement | null) => void
}) {
  useLayoutEffect(() => hold(held, following), [hold, held, following])
  return (
    <SliderPill control={control} variant={variant} open={open}>
      <div
        ref={slideRef}
        className={cn(
          pillPlaceClassName,
          'transition-[translate] duration-(--motion-layout-duration) ease-(--motion-layout-easing) group-data-resizing/control:transition-none data-following:duration-0 motion-reduce:transition-none',
        )}
      >
        {picture ? (
          <div className='flex flex-col items-center gap-1.5'>
            <div className={pillMotionClassName}>{picture}</div>
            <span ref={textRef} data-slider-preview='' className={sliderPillClassName} />
          </div>
        ) : (
          <span ref={textRef} data-slider-preview='' className={sliderPillClassName} />
        )}
      </div>
    </SliderPill>
  )
}

/**
 * The value under a mouse or pen over the control, for `preview` and
 * `onPreviewChange`: whether the pointer is over the track, and the refs its
 * pill's place and words are written to as the pointer moves, or at the thumb
 * while `hold` holds it there. A touch has no hover, so it shows nothing; nor
 * does a range, or a slider with neither prop.
 */
function usePreview({
  control,
  off,
  min,
  max,
  step,
  preview,
  onPreviewChange,
}: {
  control: HTMLElement | null
  off: boolean
  min: number
  max: number
  step: number
  preview?: (value: number) => string
  onPreviewChange?: (value: number | null) => void
}) {
  const [shown, setShown] = useState(false)
  const at = useRef<number | null>(null)
  const held = useRef<{ value: number | null; following: boolean }>({
    value: null,
    following: false,
  })
  const slide = useRef<HTMLDivElement | null>(null)
  const text = useRef<HTMLSpanElement | null>(null)
  const latest = useRef({ min, max, preview })
  const paint = useCallback(() => {
    const value = held.current.value ?? at.current
    if (value === null) return
    const { min: low, max: high, preview: write } = latest.current
    const place = slide.current
    if (place) {
      // At the pointer, or on a dragged thumb, it follows at once; between the two, and after a key, it glides.
      place.toggleAttribute(
        'data-following',
        held.current.value === null || held.current.following,
      )
      place.style.setProperty('--slider-value', String(valuePercent(value, low, high)))
    }
    if (text.current && write) text.current.textContent = write(value)
  }, [])
  useLayoutEffect(() => {
    latest.current = { min, max, preview }
    paint()
  })
  const slideRef = useCallback(
    (element: HTMLDivElement | null) => {
      slide.current = element
      paint()
    },
    [paint],
  )
  const textRef = useCallback(
    (element: HTMLSpanElement | null) => {
      text.current = element
      paint()
    },
    [paint],
  )
  const hold = useCallback(
    (value: number | null, following: boolean) => {
      held.current = { value, following }
      paint()
    },
    [paint],
  )
  const live = !off && (preview !== undefined || onPreviewChange !== undefined)
  return {
    shown: live && shown,
    slideRef,
    textRef,
    hold,
    move: (event: ReactPointerEvent) => {
      if (!live || !control || event.pointerType === 'touch') return
      const value = pointerValue(
        event.clientX,
        control.getBoundingClientRect(),
        isRTL(control),
        min,
        max,
        step,
      )
      if (!shown) setShown(true)
      if (value === at.current) return
      at.current = value
      paint()
      onPreviewChange?.(value)
    },
    leave: () => {
      if (!shown) return
      at.current = null
      setShown(false)
      onPreviewChange?.(null)
    },
  }
}

/** The slider's name, in the row above the track: it names its thumb, or a range's group. */
function SliderLabel({
  className,
  render,
  ...props
}: Omit<PartProps<'div'>, 'className'> & { className?: string }) {
  const slider = use(SliderContext)
  const labelled = slider?.labelled
  useLayoutEffect(() => {
    labelled?.(true)
    return () => labelled?.(false)
  }, [labelled])
  return renderElement(
    'div',
    {
      id: slider?.labelId,
      'data-slider-label': '',
      className: cn(
        trackLabelClassName,
        'group-data-disabled/slider:text-muted-foreground',
        className,
      ),
      ...props,
    },
    render,
  )
}

/** The value, written as the slider's `format` says, a range's two joined with an en dash. Children replace it. */
function SliderValue({
  className,
  children,
  ...props
}: Omit<ComponentProps<typeof SliderValuePrimitive>, 'className'> & {
  className?: string
}) {
  const display = use(SliderContext)?.display
  return (
    <SliderValuePrimitive
      className={cn('text-muted-foreground ms-auto shrink-0 tabular-nums', className)}
      {...props}
    >
      {children ??
        (({ value, text }) => (display ? [value].flat().map(display).join(' – ') : text))}
    </SliderValuePrimitive>
  )
}

export {
  levelsAt,
  markMask,
  pointerValue,
  revealStep,
  Slider,
  SliderLabel,
  SliderValue,
  sliderThumbClassName,
  sliderTrackClassName,
  spanPercents,
  thumbCount,
  thumbShowsValue,
  trailStep,
}
