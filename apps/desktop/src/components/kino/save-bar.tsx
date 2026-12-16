import { Button } from '@/components/kino/button'
import { Spinner, useSpinner } from '@/components/kino/spinner'
import { ActionBar } from '@/lib/action-bar'
import { useSaveBar } from '@/lib/form-changes'
import { useAriaKeyshortcuts } from '@/lib/keys'
import { Swap, SwapText, swapIconClassName } from '@/lib/swap'
import { type ComponentProps, type MouseEvent, useId } from 'react'

import { cn } from '@/lib/utils'

/*
 * The Save bar is portaled outside its form, so it relies on the button's
 * `form` attribute to submit it. WebKitGTK (Tauri on Linux) does not carry out
 * that implicit submission for an associated submit button, so the click has
 * to dispatch the submit itself. Constraint validation still runs first: a
 * synthetic SubmitEvent alone would skip `required`, `min`/`max` and the
 * custom validity Kino's Field installs, unlike the native submit or ⌘S.
 */
function submitPortaled(event: MouseEvent<HTMLElement>) {
  const button = event.currentTarget
  if (!(button instanceof HTMLButtonElement)) return
  const formId = button.getAttribute('form')
  const form = formId ? button.ownerDocument.getElementById(formId) : button.form
  if (!(form instanceof HTMLFormElement)) return
  if (!form.reportValidity()) return
  event.preventDefault()
  form.dispatchEvent(
    new SubmitEvent('submit', { bubbles: true, cancelable: true, submitter: button }),
  )
}

/*
 * A bar that floats up from the bottom of the screen, centred on its form,
 * while the form has changes it hasn't saved. It goes in a Kino Form, after
 * the fields, and renders at the end of the page, so no layer around the
 * form can cover it; inside a dialog it stays in the dialog. Tab still
 * reaches it after the form's last field, a screen reader reads it there,
 * and Save submits the form. It keeps one width whatever it says, so its
 * edges and buttons never move: the message keeps room for its longest
 * text, and the spinner shows beside the message rather than in Save.
 */
function SaveBar({
  className,
  onDiscard,
  container,
  description,
  ...props
}: Omit<ComponentProps<'div'>, 'children'> & {
  /** Runs after Discard has put every Field back, for state the form doesn't hold. */
  onDiscard?: () => void
  /** An element of your own to render into, in place of the end of the page. */
  container?: HTMLElement | null
  /** What saving does, such as who a change reaches, on a row under the message while the changes wait or save. */
  description?: string
}) {
  const { bar, view, text, note, texts, saving, locked, discard, formId } = useSaveBar({
    onDiscard,
    container,
    description,
  })
  const saveKeys = useAriaKeyshortcuts('mod+s')
  const spinning = useSpinner(saving)
  const noteId = useId()

  return (
    <ActionBar
      bar={bar}
      role='region'
      data-slot='save-bar'
      data-view={view}
      aria-busy={saving || undefined}
      warning={view === 'blocked' || view === 'failed'}
      className={className}
      {...props}
    >
      {/* Every text sits in one cell, hidden but the one it says, so the cell is as wide as the longest. */}
      <span
        className={cn(
          // In a narrow form, the message takes a line of its own over the buttons.
          'grid min-w-0 text-sm font-medium @max-sm:basis-full',
          (view === 'blocked' || view === 'failed') && 'text-destructive',
        )}
      >
        {Object.entries(texts).map(([key, room]) => (
          <span
            key={key}
            aria-hidden
            className='invisible flex min-w-0 items-center gap-1.5 [grid-area:1/1]'
          >
            {key === 'saving' ? <span className='size-4 shrink-0' /> : null}
            <span className='truncate'>{room}</span>
          </span>
        ))}
        <span className='flex min-w-0 items-center [grid-area:1/1]'>
          <Swap align='start' roll className={swapIconClassName}>
            {spinning ? (
              <span className='flex pe-1.5'>
                <Spinner aria-hidden />
              </span>
            ) : null}
          </Swap>
          <SwapText text={text} className='min-w-0' />
        </span>
      </span>
      <div className='ms-auto flex shrink-0 items-center gap-(--action-bar-gap) @max-sm:order-last @max-sm:pt-(--action-bar-gap)'>
        <Button
          type='button'
          variant='ghost'
          size='sm'
          disabled={locked}
          focusableWhenDisabled
          onClick={discard}
          {...bar.stopProps}
        >
          Discard
        </Button>
        <Button
          type='submit'
          onClick={submitPortaled}
          // Away from its form, it still submits it.
          form={formId}
          size='sm'
          disabled={locked}
          focusableWhenDisabled
          ref={saveKeys}
          aria-describedby={note ? noteId : undefined}
          {...bar.stopProps}
        >
          Save
        </Button>
      </div>
      {/* What saving does, or why it failed, on a row of its own under the message and the buttons, wrapping across the bar without widening it. */}
      <span className='flex min-w-0 basis-full [contain:inline-size]'>
        <Swap block fill id={note ?? 'none'}>
          {note ? (
            <span
              id={noteId}
              className='text-muted-foreground text-xs font-normal break-words'
            >
              {note}
            </span>
          ) : null}
        </Swap>
      </span>
    </ActionBar>
  )
}

export { SaveBar }
