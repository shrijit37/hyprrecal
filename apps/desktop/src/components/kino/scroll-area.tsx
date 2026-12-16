'use client'

import { Button } from '@/components/kino/button'
import { scrollRegionRingClassName } from '@/lib/scroll'
import {
  ScrollAreaContent as ScrollAreaContentPrimitive,
  ScrollAreaCorner as ScrollAreaCornerPrimitive,
  ScrollArea as ScrollAreaPrimitive,
  ScrollAreaScrollbar as ScrollAreaScrollbarPrimitive,
  ScrollAreaScrollToEnd as ScrollAreaScrollToEndPrimitive,
  ScrollAreaThumb as ScrollAreaThumbPrimitive,
  ScrollAreaViewport as ScrollAreaViewportPrimitive,
} from '@ui-sdk/react/scroll-area'
import type { ComponentProps, ReactNode } from 'react'

import { cn } from '@/lib/utils'

/*
 * A box that scrolls with thin scrollbars of its own, drawn over its content's
 * edge: they fade in while the pointer is over the box or it scrolls, and out
 * once it rests.
 */

function ScrollArea({
  className,
  children,
  end,
  'aria-label': label,
  'aria-labelledby': labelledBy,
  ...props
}: Omit<ComponentProps<typeof ScrollAreaPrimitive>, 'className' | 'children'> & {
  className?: string
  children?: ReactNode
  /** A `ScrollAreaScrollToEnd`, over the foot of the box while the view is away from the end. */
  end?: ReactNode
}) {
  return (
    <ScrollAreaPrimitive
      className={cn(
        'relative flex min-h-0 flex-col',
        scrollRegionRingClassName,
        className,
      )}
      {...props}
    >
      <ScrollAreaViewportPrimitive
        // While it scrolls it is a region, named by the label given, which the
        // keyboard can reach. Content that fits leaves it a plain box, which
        // can't carry a name.
        render={(viewportProps, state) =>
          state.overflowX || state.overflowY ? (
            <div
              {...viewportProps}
              role='region'
              aria-label={label}
              aria-labelledby={labelledBy}
            />
          ) : (
            <div {...viewportProps} />
          )
        }
        className='scrollbar-none min-h-0 flex-auto rounded-[inherit] focus-visible:outline-hidden'
      >
        <ScrollAreaContentPrimitive>{children}</ScrollAreaContentPrimitive>
      </ScrollAreaViewportPrimitive>
      <ScrollBar orientation='vertical' />
      <ScrollBar orientation='horizontal' />
      <ScrollAreaCornerPrimitive />
      {end}
    </ScrollAreaPrimitive>
  )
}

/**
 * A button over the box's foot that scrolls to the end, such as "Jump to
 * end": it fades in on `enter` while the view is away from the end and isn't
 * heading there, and out on `exit`. ui-sdk keeps it out of reach while hidden,
 * and moves focus to the box when it is pressed, so focus never drops to the page.
 */
function ScrollAreaScrollToEnd({
  className,
  ...props
}: Omit<ComponentProps<typeof ScrollAreaScrollToEndPrimitive>, 'className' | 'render'> & {
  className?: string
}) {
  return (
    <ScrollAreaScrollToEndPrimitive
      render={<Button variant='outline' size='xs' />}
      className={cn(
        'absolute start-1/2 bottom-2 z-20 -translate-x-1/2 opacity-0 shadow-xs transition-opacity duration-(--motion-exit-duration) ease-(--motion-exit-easing) data-visible:opacity-100 data-visible:duration-(--motion-enter-duration) data-visible:ease-(--motion-enter-easing) rtl:translate-x-1/2',
        className,
      )}
      {...props}
    />
  )
}

/*
 * ui-sdk shows a bar only while its axis overflows. Hidden, it lets the
 * pointer through to the content under it; it shows on `enter` while the
 * pointer is over the box or it scrolls, and leaves on `exit`. The bar is 10px across, wider than its thumb, so it is easier to
 * catch.
 */
function ScrollBar({
  className,
  orientation = 'vertical',
  ...props
}: Omit<ComponentProps<typeof ScrollAreaScrollbarPrimitive>, 'className'> & {
  className?: string
}) {
  return (
    <ScrollAreaScrollbarPrimitive
      orientation={orientation}
      className={cn(
        'pointer-events-none z-10 flex touch-none p-0.5 opacity-0 transition-opacity duration-(--motion-exit-duration) ease-(--motion-exit-easing) select-none data-hovering:pointer-events-auto data-hovering:opacity-100 data-hovering:duration-(--motion-enter-duration) data-hovering:ease-(--motion-enter-easing) data-scrolling:pointer-events-auto data-scrolling:opacity-100 data-scrolling:duration-(--motion-enter-duration) data-scrolling:ease-(--motion-enter-easing) data-[orientation=horizontal]:h-2.5 data-[orientation=horizontal]:flex-col data-[orientation=vertical]:w-2.5',
        className,
      )}
      {...props}
    >
      <ScrollAreaThumbPrimitive className='bg-foreground/25 hover:bg-foreground/40 active:bg-foreground/50 flex-1 rounded-full transition-colors duration-(--motion-press-duration) ease-(--motion-press-fade-easing) forced-colors:bg-[CanvasText]' />
    </ScrollAreaScrollbarPrimitive>
  )
}

export { ScrollArea, ScrollAreaScrollToEnd }
