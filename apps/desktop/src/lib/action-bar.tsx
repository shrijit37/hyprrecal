import { mergeRefs } from '@/lib/refs'
import { revealBehavior } from '@/lib/scroll'
import { isRTL } from '@ui-sdk/core'
import {
  type ComponentProps,
  createContext,
  type FocusEvent as ReactFocusEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
  type RefObject,
  use,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react'
import { createPortal } from 'react-dom'

import { cn } from '@/lib/utils'

/*
 * A bar that floats up from the bottom of the screen, across what it belongs
 * to (a form, a list), while that has something to act on: the Save bar's and
 * the Selection bar's. It renders at the end of the page, so no layer around
 * its owner can cover it, and in place inside a top-layer popup, such as a
 * Dialog. A hidden anchor and a focus guard where it is written keep it in
 * the page's order: Tab reaches it after its owner, and a screen reader reads
 * it there. Bars open at once stack, the first at the bottom, so a bar
 * already showing never moves when another arrives.
 */

/** Where the bars inside an `ActionBarContainer` render, in place of the page's end. */
const ActionBarContainerContext = createContext<HTMLElement | null>(null)

/**
 * Renders the bars inside it into `container`, an element of your own,
 * rather than at the end of the page: for a bar rendered by a part, such as
 * the Settings page's Save bar, whose own `container` you don't pass.
 */
function ActionBarContainer({
  container,
  children,
}: {
  container: HTMLElement | null
  children: ReactNode
}) {
  return (
    <ActionBarContainerContext value={container}>{children}</ActionBarContainerContext>
  )
}

/** Whether focus came by a key, which the browser marks `:focus-visible`. */
function keyedFocus(element: Element) {
  try {
    return element.matches(':focus-visible')
  } catch {
    return false
  }
}

/** What can take focus, for handing focus back by its place, and on around a bar that renders away from its owner. */
const CONTROLS =
  'a[href], input:not([type=hidden]):not([disabled]), textarea:not([disabled]), select:not([disabled]), button:not([disabled]), [tabindex]:not([tabindex="-1"])'

/**
 * The Tab stops in `owner`, outside its bar: a control that takes focus only
 * by pointer or by arrows, such as a grid's row checkbox, is no place to hand
 * focus back to by its place.
 */
function ownerControls(owner: HTMLElement | null, bar: HTMLElement | null) {
  return [...(owner?.querySelectorAll<HTMLElement>(CONTROLS) ?? [])].filter(
    (control) => control.tabIndex >= 0 && !bar?.contains(control),
  )
}

/**
 * The bar's own Tab stops, in order: the controls it took out of the page's
 * order (`stopProps`), and those still in it, such as a Toolbar's one stop.
 */
function barStops(surface: HTMLElement) {
  return [
    ...surface.querySelectorAll<HTMLElement>(`[data-action-bar-stop], ${CONTROLS}`),
  ].filter(
    (element) =>
      (element.hasAttribute('data-action-bar-stop') || element.tabIndex >= 0) &&
      element.getClientRects().length > 0,
  )
}

/**
 * The element Tab reaches before or after `from` in the page's order,
 * outside every element in `skip`: shown, not inert, and not taken out of
 * the Tab order, as a list's unpicked tabs are.
 */
function tabNeighbour(from: Element, after: boolean, skip: (Element | null)[]) {
  const all = [...from.ownerDocument.querySelectorAll<HTMLElement>(CONTROLS)].filter(
    (element) =>
      element !== from &&
      element.tabIndex >= 0 &&
      !skip.some((part) => part?.contains(element)) &&
      element.getClientRects().length > 0 &&
      !element.closest('[inert]'),
  )
  const following = (element: Element) =>
    Boolean(from.compareDocumentPosition(element) & Node.DOCUMENT_POSITION_FOLLOWING)
  return after ? all.find(following) : all.findLast((element) => !following(element))
}

interface Box {
  top: number
  bottom: number
  left: number
  right: number
}

/**
 * How far a control must keep from the screen's edge to clear a fixed bar on
 * that edge, with a little room: the bar's edge and the scroll margin for it,
 * or `null` when the bar doesn't cover the control.
 */
export function clearance(
  control: Box,
  bar: Box,
  screenHeight: number,
  room = 8,
): { side: 'top' | 'bottom'; size: number } | null {
  const across = control.left < bar.right && control.right > bar.left
  const down = control.top < bar.bottom && control.bottom > bar.top
  if (!across || !down) return null
  const onBottom = bar.top + bar.bottom > screenHeight
  return onBottom
    ? { side: 'bottom', size: screenHeight - bar.top + room }
    : { side: 'top', size: bar.bottom + room }
}

/**
 * The frame's `left` that puts it at the owner's `ownerLeft`, both read on
 * screen: its fixed box starts at the screen's edge, or at a box with a
 * transform or `contain: layout` around it, which `frameLeftNow` and the
 * `left` it was given (`setLeft`) say where.
 */
export function frameLeft(ownerLeft: number, frameLeftNow: number, setLeft: number) {
  return ownerLeft - (frameLeftNow - setLeft)
}

/**
 * How far each bar in a stack lifts, in px, in the order they opened: the
 * first sits at the bottom, and each later one clears every bar before it
 * that it overlaps across. A bar placed in the page rather than on the
 * screen (`null`) takes no part.
 */
export function stackLifts(
  bars: readonly ({ left: number; right: number; height: number } | null)[],
  gap: number,
) {
  const lifts: (number | null)[] = []
  bars.forEach((bar, index) => {
    if (bar === null) {
      lifts.push(null)
      return
    }
    let lift = 0
    for (let under = 0; under < index; under++) {
      const below = bars[under]
      const belowLift = lifts[under]
      if (!below || belowLift == null) continue
      if (bar.left < below.right && bar.right > below.left)
        lift = Math.max(lift, belowLift + below.height + gap)
    }
    lifts.push(lift)
  })
  return lifts
}

/** The bars open now, in the order they opened. */
const stacked: { frame: HTMLElement; surface: HTMLElement }[] = []

/** The space between two stacked bars, in px. */
const STACK_GAP = 8

/** Restacks a bar whose height changes, such as when its actions wrap. */
let resizes: ResizeObserver | null = null

/**
 * Restacks the bars open at once in each place they render, the first on the
 * bottom: bars in different places, or side by side, never lift each other.
 * A later bar paints under the earlier ones, so it rises from behind them.
 */
function restack() {
  const places = new Map<Node | null, typeof stacked>()
  for (const entry of stacked) {
    const place = entry.frame.parentNode
    places.set(place, [...(places.get(place) ?? []), entry])
  }
  for (const bars of places.values()) {
    const lifts = stackLifts(
      bars.map(({ frame, surface }) => {
        if (getComputedStyle(frame).position !== 'fixed') return null
        const { left, right } = surface.getBoundingClientRect()
        return { left, right, height: surface.offsetHeight }
      }),
      STACK_GAP,
    )
    bars.forEach(({ frame }, index) => {
      const lift = lifts[index]
      if (lift === null) return
      frame.style.setProperty('--action-bar-stack', `${lift}px`)
      frame.style.setProperty('--action-bar-layer', `${40 + bars.length - 1 - index}`)
    })
  }
}

type ActionBarOptions = {
  /** What the bar belongs to: a form, a list. It lines up with it across the screen, and focus goes back into it. */
  owner: RefObject<HTMLElement | null>
  open: boolean
  /** An element of your own to render into; else the nearest `ActionBarContainer`'s; else the end of the page. */
  container?: HTMLElement | null
}

/**
 * Where a bar renders and how focus goes round it: everything `ActionBar`
 * needs besides what the bar says. Pass the handle to `ActionBar`.
 */
function useActionBar({ owner, open, container: containerProp }: ActionBarOptions) {
  const contextContainer = use(ActionBarContainerContext)
  const container = containerProp ?? contextContainer
  const frame = useRef<HTMLDivElement | null>(null)
  // The surface, which focus leaves as it goes. As state too: it mounts after
  // its owner, away from it, once the page has loaded.
  const surfaceRef = useRef<HTMLDivElement | null>(null)
  const [surface, setSurface] = useState<HTMLDivElement | null>(null)
  const setSurfaceRef = useCallback((node: HTMLDivElement | null) => {
    surfaceRef.current = node
    setSurface(node)
  }, [])

  // Where it renders, known once the page has loaded (it starts hidden, so
  // nothing shows late): in place inside a popup, such as a Dialog, which
  // ui-sdk opens in the top layer and which keeps focus in; otherwise away
  // from its owner, at the end of the page or in `container`.
  const anchor = useRef<HTMLSpanElement | null>(null)
  const guard = useRef<HTMLSpanElement | null>(null)
  const [target, setTarget] = useState<HTMLElement | 'here' | null>(null)
  useLayoutEffect(() => {
    const here = anchor.current
    if (!here) return
    setTarget(here.closest('[popover]') ? 'here' : (container ?? here.ownerDocument.body))
  }, [container])
  const into = target !== null && target !== 'here' ? target : null
  const away = into !== null

  // The control the person last used in the owner, to hand focus back to, and
  // its place among the owner's controls, which a remount keeps.
  const lastControl = useRef<{ element: HTMLElement; index: number } | null>(null)

  // A control the fixed bar covers is scrolled clear of it, as the Tabs reveal
  // a tab, so focus is never hidden under the bar.
  const clear = (control: Element) => {
    const box = frame.current?.getBoundingClientRect()
    if (!box || !(control instanceof HTMLElement)) return
    const margin = clearance(control.getBoundingClientRect(), box, window.innerHeight)
    if (!margin) return
    const property =
      margin.side === 'bottom' ? 'scroll-margin-bottom' : 'scroll-margin-top'
    const before = control.style.getPropertyValue(property)
    control.style.setProperty(property, `${margin.size}px`)
    control.scrollIntoView({ block: 'nearest', behavior: revealBehavior(control) })
    control.style.setProperty(property, before)
  }
  const clearRef = useRef(clear)
  useEffect(() => {
    clearRef.current = clear
  })

  useEffect(() => {
    const element = owner.current
    if (!element) return undefined
    const onFocusIn = (event: FocusEvent) => {
      const focused = event.target
      if (
        !(focused instanceof HTMLElement) ||
        focused === guard.current ||
        surfaceRef.current?.contains(focused)
      )
        return
      lastControl.current = {
        element: focused,
        index: ownerControls(element, surfaceRef.current).indexOf(focused),
      }
      if (surfaceRef.current?.hasAttribute('data-open')) clearRef.current(focused)
    }
    element.addEventListener('focusin', onFocusIn)
    return () => element.removeEventListener('focusin', onFocusIn)
  }, [owner])

  // Arriving under the control in use, it moves that control clear.
  useEffect(() => {
    const active = document.activeElement
    if (open && active && owner.current?.contains(active)) clearRef.current(active)
  }, [open, owner])

  // Leaving with focus inside, it hands focus back to the owner's control
  // last used, or to its remounted self, so focus never falls to the page.
  useLayoutEffect(() => {
    if (open) return
    const element = surfaceRef.current
    if (!element?.contains(document.activeElement)) return
    const last = lastControl.current
    const all = ownerControls(owner.current, element)
    const back =
      (last?.element.isConnected ? last.element : null) ??
      (last && last.index >= 0 ? all[last.index] : undefined) ??
      all[0]
    back?.focus({ preventScroll: true })
  }, [open, owner])

  // Fixed to the screen, or to a box that holds what's fixed inside it (a
  // transform, `contain: layout`), it lines up with its owner across.
  useLayoutEffect(() => {
    const box = frame.current
    const element = owner.current
    if (!element || !box || !surface) return undefined
    const place = () => {
      const { left, width } = element.getBoundingClientRect()
      const set = Number.parseFloat(box.style.getPropertyValue('--action-bar-left')) || 0
      box.style.setProperty(
        '--action-bar-left',
        `${frameLeft(left, box.getBoundingClientRect().left, set)}px`,
      )
      box.style.setProperty('--action-bar-width', `${width}px`)
    }
    place()
    const observer = new ResizeObserver(place)
    observer.observe(element)
    window.addEventListener('resize', place)
    return () => {
      observer.disconnect()
      window.removeEventListener('resize', place)
    }
    // Again as it opens, in case the owner moved across without changing size.
  }, [open, owner, surface])

  // Bars open at once stack, the first on the bottom.
  useLayoutEffect(() => {
    const box = frame.current
    const element = surfaceRef.current
    if (!open || !box || !element) return undefined
    const entry = { frame: box, surface: element }
    stacked.push(entry)
    restack()
    resizes ??= new ResizeObserver(restack)
    resizes.observe(element)
    return () => {
      stacked.splice(stacked.indexOf(entry), 1)
      resizes?.unobserve(element)
      restack()
    }
  }, [open, surface])

  // Rendered out of its owner's tree, it takes the owner's reading direction as it opens.
  useLayoutEffect(() => {
    if (frame.current) frame.current.dir = isRTL(anchor.current) ? 'rtl' : 'ltr'
  }, [open, into])

  // Whether focus came in through the guard or a press, so Tab goes on round
  // it as if it sat in the owner's place, rather than by a script, which the
  // page's own Tab order then follows, so it never traps.
  const handedIn = useRef(false)

  // Away from its owner, the guard in the owner's place sends focus into it:
  // to its first stop from the owner or before it, to its last with
  // Shift+Tab from after.
  const onGuardFocus = (event: ReactFocusEvent<HTMLSpanElement>) => {
    const stops = surfaceRef.current ? barStops(surfaceRef.current) : []
    if (!stops.length) return
    const related = event.relatedTarget instanceof Node ? event.relatedTarget : null
    const fromBefore = Boolean(
      related &&
      (owner.current?.contains(related) ||
        event.currentTarget.compareDocumentPosition(related) &
          Node.DOCUMENT_POSITION_PRECEDING),
    )
    handedIn.current = true
    ;(fromBefore ? stops[0] : stops[stops.length - 1])?.focus()
  }

  const onFocusIn = (event: ReactFocusEvent<HTMLDivElement>) => {
    const related = event.relatedTarget instanceof Node ? event.relatedTarget : null
    if (related && event.currentTarget.contains(related)) return
    if (related === guard.current) return
    const box = frame.current
    // Tab from the stop beside where the bar renders, away from its owner,
    // is the page's own order reaching it a second time, after the guard led
    // into it: focus goes on past the bar. A press, or a script, brings
    // focus in in the owner's place.
    if (
      away &&
      box &&
      related &&
      keyedFocus(event.target) &&
      !owner.current?.contains(related)
    ) {
      const skip = [box, guard.current]
      const forward = Boolean(
        box.compareDocumentPosition(related) & Node.DOCUMENT_POSITION_PRECEDING,
      )
      const next =
        related === tabNeighbour(box, !forward, skip)
          ? tabNeighbour(box, forward, skip)
          : undefined
      if (next) {
        next.focus()
        return
      }
    }
    handedIn.current = !(keyedFocus(event.target) && !related)
  }

  // Its stops are then out of the page's own Tab order, which would reach
  // them again at the end of the page: it moves focus itself, from stop to
  // stop, and from either end back to the owner's side.
  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key !== 'Tab' || !away || !handedIn.current || event.defaultPrevented)
      return
    const surfaceElement = surfaceRef.current
    const from = anchor.current
    if (!surfaceElement || !from || !frame.current) return
    const stops = barStops(surfaceElement)
    const at = stops.findIndex((stop) => stop.contains(document.activeElement))
    const step = event.shiftKey ? -1 : 1
    // Past the bar's own guard, which would send focus straight back in.
    const next =
      stops[at + step] && at >= 0
        ? stops[at + step]
        : tabNeighbour(from, !event.shiftKey, [frame.current, guard.current])
    if (!next) return
    event.preventDefault()
    next.focus()
  }

  return {
    open,
    /** Whether it renders in place, inside a top-layer popup; `false` until the page has loaded. */
    here: target === 'here',
    /** The element it renders into away from its owner, or `null` in place or until the page has loaded. */
    into,
    away,
    /** Its surface, once it is in the page. */
    surface,
    /**
     * For a bar's own controls, such as the Save bar's buttons: away from its
     * owner, they leave the page's Tab order, and the bar moves focus
     * through them in the owner's place.
     */
    stopProps: away ? { tabIndex: -1, 'data-action-bar-stop': '' } : {},
    frameRef: frame,
    surfaceRef: setSurfaceRef,
    anchorRef: anchor,
    guardRef: guard,
    onGuardFocus,
    onFocusIn,
    onKeyDown,
  }
}

type ActionBarHandle = ReturnType<typeof useActionBar>

/**
 * Draws a bar from `useActionBar`: the frame across its owner, the surface
 * and the motion, with the anchor, the guard and the portal in the owner's
 * place. Write it after the owner. Its other props go to the surface.
 */
function ActionBar({
  bar,
  warning = false,
  className,
  ref,
  onFocus,
  onKeyDown,
  children,
  ...props
}: ComponentProps<'div'> & {
  bar: ActionBarHandle
  /** Rings it in the warning colour, such as a save that failed. */
  warning?: boolean
}) {
  const id = useId()
  const surfaceRefs = useMemo(() => mergeRefs(ref, bar.surfaceRef), [ref, bar.surfaceRef])
  const { open, here, into, away, frameRef, anchorRef, guardRef, onGuardFocus } = bar

  const frame = (
    <div
      ref={frameRef}
      data-action-bar-frame=''
      // Across the owner's width, so the bar sits centred under it however the page lays it out; above another bar open before it.
      className='@container pointer-events-none fixed bottom-0 left-(--action-bar-left,0px) z-(--action-bar-layer,40) flex w-(--action-bar-width,100%) -translate-y-(--action-bar-stack,0px) justify-center px-4 transition-[translate] duration-(--motion-layout-duration) ease-(--motion-layout-easing) motion-reduce:transition-none'
    >
      {/* oxlint-disable-next-line jsx-a11y/no-static-element-interactions -- the bar's own Tab handling and focus tracking, for what's inside it; its role is its caller's (the Save bar's region, the Selection bar's toolbar inside). */}
      <div
        ref={surfaceRefs}
        id={id}
        data-open={open ? '' : undefined}
        data-warning={warning ? '' : undefined}
        onFocus={(event) => {
          bar.onFocusIn(event)
          onFocus?.(event)
        }}
        onKeyDown={(event) => {
          onKeyDown?.(event)
          bar.onKeyDown(event)
        }}
        className={cn(
          // What it says starts as far in as a small button's label ends: the gap, the buttons' padding and their 1px border.
          'pointer-events-auto mb-(--action-bar-inset,1rem) flex flex-wrap max-w-full min-w-0 items-center gap-x-(--action-bar-gap) [--action-bar-gap:calc(var(--surface-padding)/2)] p-(--action-bar-gap) ps-[calc(var(--action-bar-gap)+var(--control-padding)+1px)]',
          // The bar's corner is its small buttons' corner and the padding round them, so the curves run alike.
          'bg-popover text-popover-foreground ring-foreground/10 rounded-[calc(var(--control-radius-sm)+var(--action-bar-gap))] shadow-lg ring-1 forced-colors:outline',
          // Rises from under the screen's edge as it arrives, and drops back as it goes; hidden once gone.
          // Under reduced motion it only fades, from where it rests.
          '[transition:translate_var(--motion-enter-duration)_var(--motion-enter-easing),opacity_var(--motion-enter-duration)_var(--motion-enter-fade-easing),scale_var(--motion-press-duration)_var(--motion-press-easing),box-shadow_var(--motion-press-duration)_var(--motion-press-fade-easing)] not-data-open:invisible not-data-open:translate-y-[calc(100%+var(--action-bar-inset,1rem))] not-data-open:opacity-0 not-data-open:[transition:translate_var(--motion-exit-duration)_var(--motion-exit-easing),opacity_var(--motion-exit-duration)_var(--motion-exit-fade-easing),visibility_0s_var(--motion-exit-easing)_var(--motion-exit-duration)] motion-reduce:not-data-open:translate-y-0 motion-reduce:[transition-property:opacity] motion-reduce:not-data-open:[transition-property:opacity,visibility]',
          // Saying no, as `refuse` marks it, it swells as the Alert dialog does.
          'data-refused:scale-[calc(1+(1-var(--motion-press-scale))*0.6)] data-refused:duration-[calc(var(--motion-press-duration)*0.4)] motion-reduce:data-refused:scale-100',
          'data-warning:ring-destructive/60 forced-colors:data-warning:outline-2 forced-colors:data-warning:outline-dashed',
          className,
        )}
        {...props}
      >
        {children}
      </div>
    </div>
  )

  return (
    <>
      <span ref={anchorRef} hidden />
      {away ? (
        <>
          {/* While it shows, Tab from the owner's last control goes on into it. It has no name: it hands focus on the moment it has it. */}
          {open ? (
            <span
              ref={guardRef}
              // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a focus guard: it hands focus on into the bar the moment it has it, as a focus trap's guards do.
              tabIndex={0}
              data-action-bar-guard=''
              onFocus={onGuardFocus}
              className='sr-only'
            />
          ) : null}
          {/* A screen reader reads it here, after its owner. */}
          <span aria-owns={id} />
          {into ? createPortal(frame, into) : null}
        </>
      ) : here ? (
        frame
      ) : null}
    </>
  )
}

export { ActionBar, ActionBarContainer, useActionBar }
export type { ActionBarHandle, ActionBarOptions }
