'use client'

import { mergeProps, type PartProps, renderElement } from '@ui-sdk/react/primitive'
import { cva, type VariantProps } from 'class-variance-authority'
import type { CSSProperties, ReactNode } from 'react'

import { cn } from '@/lib/utils'

/*
 * An icon, a number or a short glyph on a square of colour: a step on a rail,
 * a feature, a row's kind, an empty state, a status. It never has an outline:
 * weight comes from the background alone. Every weight is worked out from one
 * colour, `--icon-tile-color`, which a tone sets and `color` overrides, so a
 * brand's own colour takes the same tint and fill as the tones do. The corner
 * is a share of its side, `--mark-radius-share`, so a tile keeps its shape at
 * every size and turns round with the Round shape.
 */

/**
 * A tile's size and corner, for a part that only takes its shape, such as a
 * logo's card: the corner is a share of the side, `--mark-radius-share`, and
 * never rounder than a control's, so it follows the Shape and the Radius.
 */
const iconTileShapeClassName =
  'size-(--icon-tile-size) rounded-[min(calc(var(--icon-tile-size)*var(--mark-radius-share)),var(--control-radius))]'

const iconTileVariants = cva(
  // Colours fade on `morph`, so a step that changes status changes colour in place, and nothing changes size.
  `relative inline-flex [--icon-tile-tint:12%] dark:[--icon-tile-tint:18%] shrink-0 items-center justify-center overflow-hidden text-xs leading-none font-medium tabular-nums transition-[color,background-color] duration-(--motion-morph-duration) ease-(--motion-morph-fade-easing) select-none forced-colors:bg-[Canvas]! forced-colors:text-[CanvasText]! [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-(--icon-tile-icon) ${iconTileShapeClassName}`,
  {
    variants: {
      tone: {
        // The text colour at a lighter share, so its tint sits as the muted surfaces do.
        neutral:
          '[--icon-tile-color:var(--foreground)] [--icon-tile-tint:6%] dark:[--icon-tile-tint:10%]',
        primary:
          '[--icon-tile-color:var(--primary)] [--icon-tile-on:var(--primary-foreground)]',
        success:
          '[--icon-tile-color:var(--success)] [--icon-tile-ink:var(--success-foreground)]',
        warning:
          '[--icon-tile-color:var(--warning)] [--icon-tile-ink:var(--warning-foreground)]',
        destructive: '[--icon-tile-color:var(--destructive)]',
        // `color` sets the variables itself.
        custom: '',
      },
      weight: {
        // The lightest tint and a quieter icon: what hasn't happened yet, or doesn't count.
        subtle:
          'bg-[color-mix(in_oklab,var(--icon-tile-color)_calc(var(--icon-tile-tint,12%)*0.5),transparent)] text-foreground/70',
        // The colour's tint, with the icon in its ink: the colour itself, kept dark enough in
        // light mode and light enough in dark to read on its tint, so any colour holds 3:1.
        soft: 'bg-[color-mix(in_oklab,var(--icon-tile-color)_var(--icon-tile-tint,12%),transparent)] text-(--icon-tile-ink,oklch(from_var(--icon-tile-color)_min(l,0.55)_c_h)) dark:text-(--icon-tile-ink,oklch(from_var(--icon-tile-color)_max(l,0.75)_c_h))',
        // The colour itself, for the one tile that matters now. A colour with no `--icon-tile-on`
        // takes white or near black, whichever its lightness can carry.
        solid:
          'bg-(--icon-tile-color) text-(--icon-tile-on,oklch(from_var(--icon-tile-color)_clamp(0.18,(0.68-l)*1000,1)_0_0)) forced-colors:bg-[Highlight]! forced-colors:text-[HighlightText]!',
      },
      size: {
        xs: '[--icon-tile-icon:0.875rem] [--icon-tile-size:var(--control-height-xs)]',
        sm: '[--icon-tile-icon:1rem] [--icon-tile-size:var(--control-height-sm)]',
        md: '[--icon-tile-icon:1.125rem] [--icon-tile-size:var(--control-height)] text-sm',
        lg: '[--icon-tile-icon:1.25rem] [--icon-tile-size:var(--control-height-lg)] text-sm',
        xl: '[--icon-tile-icon:1.5rem] [--icon-tile-size:calc(var(--control-height-lg)+0.5rem)] text-base',
      },
    },
    compoundVariants: [
      // Neutral's fill is the text colour, so its tile is as dark as a primary button.
      {
        tone: 'neutral',
        weight: 'solid',
        className: '[--icon-tile-on:var(--background)]',
      },
    ],
    defaultVariants: { tone: 'neutral', weight: 'soft', size: 'sm' },
  },
)

/** Decorative unless it has a `label`: the words beside it say what it shows. */
function IconTile({
  className,
  tone,
  weight,
  size,
  color,
  label,
  style,
  render,
  children,
  ...props
}: Omit<PartProps<'span'>, 'className' | 'children' | 'color' | 'style'> & {
  className?: string
  children?: ReactNode
  /** Any CSS colour, in place of the tone's. A soft tile keeps its icon dark enough, or light enough in dark mode, to read on the tint. */
  color?: string
  /** What it means, where nothing beside it says so, such as a status alone in a row. */
  label?: string
  style?: CSSProperties
} & Omit<VariantProps<typeof iconTileVariants>, 'tone'> & {
    tone?: Exclude<VariantProps<typeof iconTileVariants>['tone'], 'custom'>
  }) {
  return renderElement(
    'span',
    mergeProps(
      {
        'data-slot': 'icon-tile',
        'data-tone': color ? 'custom' : (tone ?? 'neutral'),
        'data-weight': weight ?? 'soft',
        className: cn(
          iconTileVariants({ tone: color ? 'custom' : tone, weight, size }),
          className,
        ),
        style: color
          ? ({
              '--icon-tile-color': color,
              ...style,
            } as CSSProperties)
          : style,
        ...(label ? { role: 'img', 'aria-label': label } : { 'aria-hidden': true }),
        children,
      },
      props,
    ),
    render,
  )
}

export { IconTile, iconTileShapeClassName, iconTileVariants }
