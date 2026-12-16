'use client'

import {
  type FormStatus,
  type FormValues,
  formValues,
  useFormSubmission,
} from '@/components/kino/field'
import { useActionBar } from '@/lib/action-bar'
import { announce } from '@/lib/announce'
import { refuse } from '@/lib/refuse'
import { transitionsQuiet } from '@/lib/resize'
import { sameValue } from '@/lib/same-value'
import { shortcuts } from '@ui-sdk/core/shortcuts'
import { type RefObject, useEffect, useLayoutEffect, useRef, useState } from 'react'

/*
 * What a form has changed since it was last saved, read from what it sends:
 * its FormData, with every named control it holds, so a box that is off
 * still counts. The values the form starts with, and those of each save
 * that works, are the baseline; a control that appears later joins it as it
 * is. The Save bar's. With them, what the form sends, for a part that shows
 * the form live.
 */

type Values = Map<string, unknown>

/**
 * What a form sends, by name, in the order it holds its controls: a named
 * control that sends nothing, such as a box that is off, is blank.
 */
export function formState(form: HTMLFormElement, sent: FormValues): Values {
  const values: Values = new Map()
  for (const control of form.elements) {
    const name = control.getAttribute('name')
    if (name && !values.has(name)) values.set(name, '')
  }
  for (const [name, value] of Object.entries(sent)) {
    values.set(name, value)
  }
  return values
}

/** What a form sends before its first read, and with no form around. */
const noValues: FormValues = {}

/** Where a hook outside a Kino Form reads its form from: nowhere. */
const noForm: RefObject<HTMLFormElement | null> = { current: null }

/**
 * The names whose value differs from the baseline's, in the order the form
 * holds them. A name the baseline doesn't have yet is added to it as it is,
 * so a field that appears later starts unchanged.
 */
export function changedNames(baseline: Values, values: Values): string[] {
  const changed: string[] = []
  for (const [name, value] of values) {
    if (!baseline.has(name)) baseline.set(name, value)
    else if (!sameValue(baseline.get(name), value)) changed.push(name)
  }
  return changed
}

function sameNames(a: readonly string[], b: readonly string[]) {
  return a.length === b.length && a.every((name, index) => name === b[index])
}

/**
 * Whether a click on `link` leaves the page in this tab: a plain press on a
 * link to another page, not a new tab, a download or a jump within the page.
 */
export function leavesPage(
  click: Pick<
    MouseEvent,
    'button' | 'metaKey' | 'ctrlKey' | 'shiftKey' | 'altKey' | 'defaultPrevented'
  >,
  link: { href: string; target: string; hasDownload: boolean },
  here: string,
): boolean {
  if (click.defaultPrevented || click.button !== 0) return false
  if (click.metaKey || click.ctrlKey || click.shiftKey || click.altKey) return false
  if (link.hasDownload || (link.target !== '' && link.target !== '_self')) return false
  const to = new URL(link.href, here)
  const from = new URL(here)
  if (!/^https?:$/.test(to.protocol)) return false
  // Only the hash differs: it scrolls this page.
  return !(
    to.origin === from.origin &&
    to.pathname === from.pathname &&
    to.search === from.search &&
    to.hash !== ''
  )
}

/**
 * The names of the fields whose value differs from the last save, or from
 * where the form started, and whether they have been read since the last save
 * that worked: until then, they are the old ones. With them, what the form
 * sends and what it is compared with, read in the same frame, each a new
 * object only when a value changed.
 * Inside a Kino Form, which moves the baseline on each save that works, and
 * reads again after a reset. A part that reads `values` holds none of the
 * form's fields: a field that re-renders from state its own input set is put
 * back to its old value without the React Compiler.
 */
export function useFormChanges() {
  const submission = useFormSubmission()
  const elementRef = submission?.formRef ?? noForm
  const baseline = useRef<Values>(new Map())
  const [changed, setChanged] = useState<string[]>([])
  const [values, setValues] = useState<FormValues>(noValues)
  const [compared, setCompared] = useState<FormValues>(noValues)
  const read = useRef(() => {})
  // How many saves the baseline holds, and how many the last read had.
  const savesTaken = useRef(0)
  const [savesRead, setSavesRead] = useState(0)

  useEffect(() => {
    const form = elementRef.current
    if (!form) return undefined
    let frame = 0
    const readNow = () => {
      frame = 0
      const sent = formValues(form)
      const next = changedNames(baseline.current, formState(form, sent))
      setChanged((last) => (sameNames(last, next) ? last : next))
      setValues((last) => (sameValue(last, sent) ? last : sent))
      const now = Object.fromEntries(baseline.current) as FormValues
      setCompared((last) => (sameValue(last, now) ? last : now))
      setSavesRead(savesTaken.current)
    }
    // A frame later, so a change that renders has rendered, and many changes are read once.
    const schedule = () => {
      if (!frame) frame = requestAnimationFrame(readNow)
    }
    read.current = schedule
    readNow()
    // Typing changes no markup; every other control's value shows in its attributes or text.
    form.addEventListener('input', schedule, true)
    form.addEventListener('change', schedule, true)
    const observer = new MutationObserver(schedule)
    observer.observe(form, {
      subtree: true,
      childList: true,
      attributes: true,
      characterData: true,
    })
    return () => {
      cancelAnimationFrame(frame)
      form.removeEventListener('input', schedule, true)
      form.removeEventListener('change', schedule, true)
      observer.disconnect()
    }
  }, [elementRef])

  // What a save sent is the new baseline, even if the person typed on meanwhile.
  const saved = submission?.saved
  useEffect(() => {
    if (!saved) return
    // A name the save didn't send, such as a box that is off, was sent blank.
    for (const name of baseline.current.keys()) {
      baseline.current.set(name, saved.values[name] ?? '')
    }
    for (const [name, value] of Object.entries(saved.values)) {
      baseline.current.set(name, value)
    }
    savesTaken.current = saved.count
    read.current()
  }, [saved])

  return {
    changed,
    values,
    /** What each name is compared with: what the last save sent, or what the form started with; blank for a name that sent nothing. */
    baseline: compared,
    current: savesRead === (saved?.count ?? 0),
  }
}

/** Presses on a link a guard has stopped, which the other guards answer too. */
const answered = new WeakSet<Event>()

/**
 * While `active`, a try to leave the page calls `onBlocked` instead: a link
 * pressed, or Back and Forward where the browser lets a page stop them.
 * Closing or reloading the tab asks the browser's own question.
 */
export function useLeaveGuard(active: boolean, onBlocked: () => void) {
  const blocked = useRef(onBlocked)
  useEffect(() => {
    blocked.current = onBlocked
  })
  useEffect(() => {
    if (!active) return undefined
    const onBeforeUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault()
      // Older browsers ask only when it's set; they show their own words.
      event.returnValue = ''
    }
    // Before the router's own handler, which listens on the root it renders into.
    const onClick = (event: MouseEvent) => {
      const link = (event.target as Element | null)?.closest?.('a[href]')
      if (!(link instanceof HTMLAnchorElement)) return
      // Another form's guard may have stopped it first: each one with changes says no.
      const stopped = answered.has(event)
      const leaves = leavesPage(
        {
          button: event.button,
          metaKey: event.metaKey,
          ctrlKey: event.ctrlKey,
          shiftKey: event.shiftKey,
          altKey: event.altKey,
          defaultPrevented: event.defaultPrevented && !stopped,
        },
        {
          href: link.href,
          target: link.target,
          hasDownload: link.hasAttribute('download'),
        },
        window.location.href,
      )
      if (!leaves) return
      answered.add(event)
      event.preventDefault()
      event.stopPropagation()
      blocked.current()
    }
    const navigation = (window as { navigation?: EventTarget }).navigation
    const onNavigate = (event: Event) => {
      const navigate = event as Event & {
        navigationType?: string
        hashChange?: boolean
      }
      if (navigate.navigationType !== 'traverse' || navigate.hashChange) return
      if (!navigate.cancelable) return
      event.preventDefault()
      blocked.current()
    }
    window.addEventListener('beforeunload', onBeforeUnload)
    document.addEventListener('click', onClick, true)
    navigation?.addEventListener('navigate', onNavigate)
    return () => {
      window.removeEventListener('beforeunload', onBeforeUnload)
      document.removeEventListener('click', onClick, true)
      navigation?.removeEventListener('navigate', onNavigate)
    }
  }, [active])
}

/** Where a save bar is: what it says, and whether it shows. */
type SaveBarView = 'changed' | 'saving' | 'saved' | 'failed' | 'blocked'

/**
 * Whether ⌘S pressed at a place is this form's to save: pressed in the form
 * or in its own bar, which sits outside it, or anywhere outside every form
 * and bar.
 */
export function ownsSaveShortcut(press: {
  inForm: boolean
  inBar: boolean
  inOtherForm: boolean
  inOtherBar: boolean
}) {
  if (press.inForm || press.inBar) return true
  return !(press.inOtherForm || press.inOtherBar)
}

/** What a save bar says in each view, for the screen reader and on the bar. */
const SAVE_BAR_TEXT: Record<SaveBarView, string> = {
  changed: 'Unsaved changes',
  saving: 'Saving changes',
  saved: 'Changes saved',
  failed: 'Couldn’t save',
  blocked: 'Save or discard first',
}

/**
 * Everything a save bar does besides how it looks, for the Save bar inside a
 * Kino Form: whether it shows, what it says, Discard and Save, ⌘S, the leave
 * guard with its swell and the announcements. Where it renders and how focus
 * goes round it are the action bar's, in `bar`, for `ActionBar`.
 */
export function useSaveBar({
  onDiscard,
  container,
  description,
}: {
  onDiscard?: () => void
  /** What saving does, such as who a change reaches, on the row under the message. */
  description?: string
  /** Where the bar renders, in place of the end of the page. */
  container?: HTMLElement | null
}) {
  const submission = useFormSubmission()
  const elementRef = submission?.formRef ?? noForm
  const status: FormStatus = submission?.status ?? 'idle'
  const { changed: changes, current } = useFormChanges()
  const changed = changes.length > 0
  // A save that worked is still saving until the changes are read against it.
  const saving = status === 'saving' || (status === 'saved' && !current)
  // Once a save has worked, the bar stays to say so until its words have
  // changed, then leaves: never with the old words still on it.
  const savedCount = submission?.saved?.count ?? 0
  const [released, setReleased] = useState(0)
  const holding = status === 'saved' && current && !changed && released !== savedCount
  const open = changed || saving || holding
  const bar = useActionBar({ owner: elementRef, open, container })
  const { surface } = bar

  // The warning holds until a new change, a save or a discard answers it.
  const moment = [
    status,
    submission?.revision ?? 0,
    submission?.saved?.count ?? 0,
    ...changes,
  ].join('\u0000')
  const [blockedAt, setBlockedAt] = useState<string | null>(null)
  const blocked = blockedAt === moment

  const view: SaveBarView = saving
    ? 'saving'
    : blocked
      ? 'blocked'
      : status === 'failed' || submission?.problem
        ? 'failed'
        : status === 'saved' && !changed
          ? 'saved'
          : 'changed'

  // Why it failed, under what it says: a field turned down, while one still is.
  const problem = view === 'failed' ? (submission?.problem ?? null) : null
  // What saving does, while the changes wait or save: a failure shows only why.
  const describing = view === 'saved' || view === 'failed' ? null : description || null
  const note = problem ?? describing

  useEffect(() => {
    if (!holding || !surface) return undefined
    let cancelled = false
    void transitionsQuiet(surface, { subtree: true }).then(() => {
      if (!cancelled) setReleased(savedCount)
    })
    return () => {
      cancelled = true
    }
  }, [holding, savedCount, surface])

  // Said once each time it changes: the bar showing, a save starting, a
  // failure, and the save done.
  const said = useRef<{
    open: boolean
    status: FormStatus
    view: SaveBarView
    heard: string | null
  }>({ open: false, status, view, heard: null })
  useEffect(() => {
    const last = said.current
    let heard = open ? last.heard : null
    if (status !== last.status && status === 'saving') announce(SAVE_BAR_TEXT.saving)
    else if (view === 'failed' && last.view !== 'failed')
      announce(problem ? `${SAVE_BAR_TEXT.failed}. ${problem}` : SAVE_BAR_TEXT.failed)
    else if (view === 'saved' && last.view !== 'saved' && open)
      announce(SAVE_BAR_TEXT.saved)
    else if (open && !last.open) announce(SAVE_BAR_TEXT.changed)
    // Said after the message as the bar shows, then once each time its words change.
    if (open && describing && describing !== heard) {
      announce(describing)
      heard = describing
    }
    said.current = { open, status, view, heard }
  }, [open, status, view, problem, describing])

  const surfaceRef = useRef(surface)
  useEffect(() => {
    surfaceRef.current = surface
  })
  const block = () => {
    setBlockedAt(moment)
    announce(SAVE_BAR_TEXT.blocked)
    if (!surfaceRef.current) return
    // The swell the Alert dialog answers a press outside with.
    refuse(surfaceRef.current)
  }
  useLeaveGuard(changed, block)

  // ⌘S or Ctrl+S saves this form when pressed in it, or outside every form;
  // pressed in another form, it is that form's. Behind a dialog, it is the dialog's.
  useEffect(() => {
    const form = elementRef.current
    if (!changed || saving || !form) return undefined
    return shortcuts.register('mod+s', () => form.requestSubmit(), {
      layer: form,
      when: () => {
        const focused = document.activeElement
        return ownsSaveShortcut({
          inForm: focused !== null && form.contains(focused),
          inBar: focused !== null && !!surfaceRef.current?.contains(focused),
          inOtherForm: !!focused?.closest('form'),
          inOtherBar: !!focused?.closest('[data-slot=save-bar]'),
        })
      },
    })
  }, [changed, saving, elementRef])

  // Named after its form, so two bars on a page tell themselves apart.
  useLayoutEffect(() => {
    const form = elementRef.current
    if (!form || !surface) return
    const name =
      form.getAttribute('aria-label') ??
      document.getElementById(form.getAttribute('aria-labelledby') ?? '')?.textContent ??
      null
    surface.setAttribute(
      'aria-label',
      name ? `${name}: ${SAVE_BAR_TEXT.changed.toLowerCase()}` : SAVE_BAR_TEXT.changed,
    )
  }, [surface, elementRef])

  const discard = () => {
    submission?.reset()
    onDiscard?.()
    announce('Changes discarded')
  }

  return {
    /** Where it renders and how focus goes round it, for `ActionBar`. */
    bar,
    open,
    view,
    text: SAVE_BAR_TEXT[view],
    /** What it says on the row under the message: why the save failed, such as the first field the server turned down, or else the description, while the changes wait or save. */
    note,
    /** Every text it can say, so the bar can keep room for the longest and never change width. */
    texts: SAVE_BAR_TEXT,
    saving,
    /** Whether Discard and Save are off: while it saves, and as it leaves once saved. */
    locked: saving || view === 'saved',
    discard,
    /** The form's id, for Save's `form`, which submits it from away. */
    formId: submission?.formId,
  }
}

export type { SaveBarView }
