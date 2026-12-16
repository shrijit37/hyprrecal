import type { FocusEvent, KeyboardEvent } from 'react'
import { createContext, use, useId, useLayoutEffect, useState } from 'react'

/**
 * What Checkbox, Radio and Switch share, so a choice answers the same way
 * whichever control makes it: the hit area, focus, invalid, disabled and a
 * held press, and the wipe that draws a box's mark.
 */

/**
 * Every choice control: a hit area 4px past its edge, the focus ring, the
 * invalid ring with a dashed outline where forced colours drop it, and the
 * disabled fade.
 */
export const choiceClassName =
  'relative inline-flex shrink-0 items-center outline-offset-2 after:absolute after:-inset-1 focus-visible:ring-3 focus-visible:ring-ring/50 focus-visible:outline-hidden aria-invalid:ring-3 aria-invalid:ring-destructive/20 forced-colors:aria-invalid:outline-2 forced-colors:aria-invalid:outline-dashed dark:aria-invalid:ring-destructive/40 data-disabled:pointer-events-none data-disabled:opacity-50'

/** How a 16px box looks at rest: its border, surface and shadow, in either theme. */
const choiceBoxLookClassName =
  'size-4 shrink-0 justify-center border border-muted-foreground/80 bg-background shadow-xs dark:bg-input/30'

/**
 * The 16px box a Checkbox or Radio is drawn in. While held (by the pointer,
 * by Space, or by its label or its card) it shrinks by three times the feel's
 * press scale, since a press the size of a button's would be lost on a box
 * this small; it eases down quickly and back on the press role. A card's box
 * also takes the card's hover. An invalid box keeps its colour under hover. Read-only and disabled boxes take no hover or
 * press.
 */
const choiceBoxBaseClassName = `${choiceBoxLookClassName} transition-[background-color,border-color,box-shadow,opacity,scale] duration-(--motion-press-duration) ease-[var(--motion-press-fade-easing),var(--motion-press-fade-easing),var(--motion-press-fade-easing),var(--motion-press-fade-easing),var(--motion-press-easing)] not-data-checked:not-data-indeterminate:not-data-disabled:not-data-readonly:not-aria-invalid:hover:border-muted-foreground not-data-checked:not-data-indeterminate:not-data-disabled:not-data-readonly:[[data-choice-card]:hover:not(:has([aria-invalid=true]))_&]:border-muted-foreground aria-invalid:border-destructive active:duration-[calc(var(--motion-press-duration)*0.4)] data-pressing:duration-[calc(var(--motion-press-duration)*0.4)] [label:active_&]:duration-[calc(var(--motion-press-duration)*0.4)] [[data-slot=field]:has(>[data-slot=field-label]:active)_&]:duration-[calc(var(--motion-press-duration)*0.4)] motion-safe:not-data-readonly:active:scale-[calc(1_-_(1_-_var(--motion-press-scale))_*_3)] motion-safe:not-data-readonly:data-pressing:scale-[calc(1_-_(1_-_var(--motion-press-scale))_*_3)] motion-safe:[label:active:not(:has([data-disabled],[data-readonly]))_&]:scale-[calc(1_-_(1_-_var(--motion-press-scale))_*_3)] motion-safe:[[data-slot=field]:has(>[data-slot=field-label]:active):not(:has([data-disabled],[data-readonly]))_&]:scale-[calc(1_-_(1_-_var(--motion-press-scale))_*_3)]`

/** A Checkbox's or Radio's box, whose border takes the focus colour. */
export const choiceBoxClassName = `${choiceBoxBaseClassName} focus-visible:border-ring`

/**
 * The box a choice card's indicator is drawn in: the card draws the focus
 * ring and, in forced colours, the invalid outline, so the box keeps its
 * border and draws neither outline of its own.
 */
export const choiceCardBoxClassName = `${choiceBoxBaseClassName} focus-visible:outline-hidden forced-colors:aria-invalid:outline-0`

/** The primary fill of a box that is ticked or mixed, kept in forced colours, and the ink of the mark on it. */
const choiceFilledClassName =
  'text-primary-foreground forced-colors:text-[HighlightText] data-checked:border-primary data-checked:bg-primary data-indeterminate:border-primary data-indeterminate:bg-primary dark:data-checked:bg-primary dark:data-indeterminate:bg-primary forced-colors:data-checked:bg-[Highlight]! forced-colors:data-indeterminate:bg-[Highlight]!'

/** A Checkbox's corner, small whatever the shape. */
export const choiceCheckboxCornerClassName =
  'rounded-[min(calc(var(--control-radius-xs)/2),6px)]'

/**
 * A read-only box fills grey, ticked or not, with its mark in the text
 * colour, so it reads as a state no one can change here. An unticked one
 * keeps its border at rest strength, so the box still stands out at 3:1. Forced colours keep
 * the fill they give every ticked box.
 */
const choiceReadOnlyClassName =
  'data-readonly:bg-muted data-readonly:data-checked:border-muted-foreground/30 data-readonly:data-checked:bg-muted data-readonly:data-indeterminate:border-muted-foreground/30 data-readonly:data-indeterminate:bg-muted not-forced-colors:data-readonly:data-checked:text-foreground not-forced-colors:data-readonly:data-indeterminate:text-foreground'

/**
 * A Checkbox's box: its corner, filled with the primary colour while ticked
 * or mixed, and grey when it is read-only.
 */
export const choiceCheckboxClassName = `${choiceCheckboxCornerClassName} ${choiceFilledClassName} ${choiceReadOnlyClassName}`

/**
 * A mark that shows a state but takes no press, such as a rule a password has
 * met: a Checkbox's box at rest and its fill, round so it never reads as a box
 * to tick. Mark it `group/checkbox` and `data-checked` for a `CheckboxMark`
 * inside.
 */
export const choiceMarkBoxClassName = `inline-flex shrink-0 items-center rounded-full ${choiceBoxLookClassName} ${choiceFilledClassName} transition-[background-color,border-color] duration-(--motion-press-duration) ease-(--motion-press-fade-easing)`

type PressHandlers<K, F> = {
  onKeyDown?: (event: K) => void
  onKeyUp?: (event: K) => void
  onBlur?: (event: F) => void
}

/**
 * Marks a choice `data-pressing` while Space is held on it, which CSS can't
 * see, so a key press shows the same way a pointer's does. Each handler also
 * calls the one passed in.
 */
export function choicePressHandlers<
  K extends KeyboardEvent<Element>,
  F extends FocusEvent<Element>,
>({ onKeyDown, onKeyUp, onBlur }: PressHandlers<K, F>): Required<PressHandlers<K, F>> {
  return {
    onKeyDown: (event) => {
      if (event.key === ' ') event.currentTarget.setAttribute('data-pressing', '')
      onKeyDown?.(event)
    },
    onKeyUp: (event) => {
      event.currentTarget.removeAttribute('data-pressing')
      onKeyUp?.(event)
    },
    onBlur: (event) => {
      event.currentTarget.removeAttribute('data-pressing')
      onBlur?.(event)
    },
  }
}

/** A mark that wipes in along the reading direction on the draw role, and is simply there under reduced motion. */
export const choiceWipeClassName =
  'transition-[clip-path] duration-(--motion-draw-duration) ease-(--motion-draw-easing) [clip-path:inset(0_100%_0_0)] motion-reduce:transition-none rtl:[clip-path:inset(0_0_0_100%)]'

/**
 * A part marked `data-pressing` while held, such as a Rating's star, which
 * holds no box of its own: it shrinks as a held box does, by three times the
 * feel's press scale, quickly on the way down and back on the press role.
 */
export const choicePressingClassName =
  'transition-[scale] duration-(--motion-press-duration) ease-(--motion-press-easing) data-pressing:duration-[calc(var(--motion-press-duration)*0.4)] motion-safe:data-pressing:scale-[calc(1_-_(1_-_var(--motion-press-scale))_*_3)]'

/**
 * A card that is the choice itself, as in Radio cards and Checkbox cards: the
 * whole card takes the press, the focus ring and the invalid ring. Picked, its
 * surface fades to grey on the press role and its border and shadow go, so
 * the grey and the indicator's check carry the pick (in forced colours, the
 * border takes the system highlight). Muted text darkens on a picked card to
 * keep 4.5:1 on the grey. Disabled, its content fades and it takes no press.
 */
export const choiceCardClassName =
  'relative flex min-w-0 flex-col gap-1 rounded-(--surface-radius) border bg-card p-(--surface-padding) text-start text-sm shadow-xs outline-offset-2 transition-[background-color,border-color,box-shadow] duration-(--motion-press-duration) ease-(--motion-press-fade-easing) select-none not-has-data-checked:not-has-data-disabled:not-has-data-readonly:not-has-aria-invalid:hover:border-muted-foreground/50 has-focus-visible:ring-3 has-focus-visible:ring-ring/50 has-focus-visible:outline-hidden has-data-checked:border-transparent has-data-checked:bg-muted has-data-checked:shadow-none has-data-checked:[--muted-foreground:color-mix(in_oklab,var(--foreground)_70%,var(--background))] forced-colors:has-data-checked:border-[Highlight] has-aria-invalid:border-destructive has-aria-invalid:ring-3 has-aria-invalid:ring-destructive/20 forced-colors:has-aria-invalid:outline-2 forced-colors:has-aria-invalid:outline-dashed dark:has-aria-invalid:ring-destructive/40 has-data-disabled:cursor-not-allowed has-data-disabled:shadow-none has-data-disabled:*:opacity-50 has-data-readonly:cursor-default'

/**
 * A card's indicator: the box at rest, and once picked no box at all, only
 * its check, in the text colour, which wipes in on the draw role
 * (`CheckboxMark`). Mark it `group/checkbox`.
 */
export const choiceCardCheckedClassName =
  'text-foreground forced-colors:text-[CanvasText] data-checked:border-transparent data-checked:bg-transparent data-checked:shadow-none dark:data-checked:bg-transparent data-indeterminate:border-transparent data-indeterminate:bg-transparent data-indeterminate:shadow-none dark:data-indeterminate:bg-transparent'

/** Where the check sits in a card's indicator, which gives it its ink. */
export const choiceCardMarkClassName = 'absolute inset-0 m-auto'

/** A card's title: the choice's name. */
export const choiceCardTitleClassName = 'font-medium text-pretty'

/** A card's description, under its title. */
export const choiceCardDescriptionClassName = 'text-muted-foreground text-pretty'

type ChoiceCard = {
  title: string
  /** The description's id, or undefined while the card has no description. */
  description: string | undefined
  descriptionId: string
  describe: (described: boolean) => void
  control: Record<string, unknown>
}

/**
 * What a card hands its indicator, which is the choice's control: the ids of
 * the title and description that name and describe it, and the props the
 * card was given. A card is described only while its description is there.
 */
export const ChoiceCardContext = createContext<ChoiceCard>({
  title: '',
  description: undefined,
  descriptionId: '',
  describe: () => {},
  control: {},
})

/** A card's context, for the card to hand down. */
export function useChoiceCard(control: Record<string, unknown>): ChoiceCard {
  const id = useId()
  const [described, describe] = useState(false)
  return {
    title: `${id}-title`,
    description: described ? `${id}-description` : undefined,
    descriptionId: `${id}-description`,
    describe,
    control,
  }
}

/** The description's id, telling the card it is described while it is there. */
export function useChoiceCardDescription() {
  const { descriptionId, describe } = use(ChoiceCardContext)
  useLayoutEffect(() => {
    describe(true)
    return () => describe(false)
  }, [describe])
  return descriptionId
}
