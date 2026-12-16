import {
  type FieldFont,
  fieldFontVariants,
  focusControl,
  InputInvalidIcon,
  fieldTextClassName,
  inputBoxVariants,
  type InputBoxSize,
} from '@/components/kino/input'
import { InputGroup as InputGroupPrimitive } from '@ui-sdk/react/input'
import { Textarea as TextareaPrimitive } from '@ui-sdk/react/textarea'
import type { ComponentProps } from 'react'

import { cn } from '@/lib/utils'

/** A textarea's corner: the control's, but never a pill. */
const textareaRadiusClassName = 'rounded-(--control-radius-capped)'

/** A multiline control's size in its box, which the Token input shares: it grows to a height, then scrolls. */
const textareaSizeClassName = cn(
  'max-h-64 min-h-20 w-full px-(--control-padding) scrollbar-thin focus-visible:outline-hidden forced-colors:focus-visible:-outline-offset-2 group-has-aria-invalid/input:pe-9',
  fieldTextClassName,
)

/** A field's placeholder, which ui-sdk gives as `aria-placeholder`, drawn where the text would start. */
const fieldPlaceholderClassName =
  'data-empty:before:text-muted-foreground data-empty:before:pointer-events-none data-empty:before:absolute data-empty:before:content-[attr(aria-placeholder)]'

/**
 * A field's lines as a Textarea's: one line stands as tall as an Input, at
 * every density, then it grows and scrolls, with its placeholder on one line.
 */
const fieldLinesClassName = cn(
  textareaSizeClassName,
  'scrollbar-thin overflow-y-auto py-[calc((var(--field-height)-1lh)/2)]',
  fieldPlaceholderClassName,
  'data-empty:before:inset-x-(--control-padding) data-empty:before:truncate',
)

/** The textarea inside a box: it grows with its text, then scrolls. */
const textareaControlClassName = cn(
  textareaSizeClassName,
  'resize-none bg-transparent py-2 placeholder:text-muted-foreground read-only:text-muted-foreground',
)

type TextareaProps = Omit<ComponentProps<typeof TextareaPrimitive>, 'className'> & {
  className?: string
  font?: FieldFont
}

/** ui-sdk's textarea alone, growing with its text up to its height, for a box of your own. */
function TextareaControl({
  className,
  autoResize = true,
  font,
  ...props
}: TextareaProps) {
  return (
    <TextareaPrimitive
      autoResize={autoResize}
      // CSS sizes it on first paint, before ui-sdk's autoResize runs, so nothing below it moves on load.
      className={cn(
        textareaControlClassName,
        fieldFontVariants({ font }),
        autoResize && 'field-sizing-content',
        // One row is a one-line field that grows as its text wraps, such as a title.
        props.rows === 1 && 'min-h-0',
        className,
      )}
      {...props}
    />
  )
}

/** The box the textarea sits in, with its invalid mark; the props go to the textarea, `className` and `size` to the box: its text follows the size, and its height its lines. */
function Textarea({
  className,
  size,
  ...props
}: TextareaProps & { size?: InputBoxSize }) {
  return (
    <InputGroupPrimitive
      onPointerDown={focusControl}
      className={cn(
        inputBoxVariants({ size }),
        textareaRadiusClassName,
        'cursor-text items-stretch',
        className,
      )}
    >
      <TextareaControl {...props} />
      <InputInvalidIcon className='absolute end-0 top-2.5' />
    </InputGroupPrimitive>
  )
}

export {
  fieldLinesClassName,
  fieldPlaceholderClassName,
  Textarea,
  TextareaControl,
  textareaRadiusClassName,
  textareaSizeClassName,
}
