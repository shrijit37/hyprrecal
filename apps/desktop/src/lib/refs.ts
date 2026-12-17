import type { Ref, RefCallback } from 'react'
import { useEffect, useState } from 'react'

/**
 * Whether an element has come into view, so its entrance plays then and not on
 * a page that loads with it out of sight, as a chart's bars rise. `skip` is
 * there at once.
 */
export function useEntered(ref: { current: Element | null }, skip: boolean) {
  const [entered, setEntered] = useState(skip)
  // `skip` can flip after mount (e.g. an entrance setting arriving with data);
  // honour it without re-running the observer or restarting an entrance.
  useEffect(() => {
    if (skip) setEntered(true)
  }, [skip])
  useEffect(() => {
    if (skip || entered) return
    let observer: IntersectionObserver | undefined
    let frame = 0
    let attempts = 0
    // The element can mount after this effect (a chart that waits for data);
    // retry for a short while instead of giving up on the first empty ref.
    const attach = () => {
      const element = ref.current
      if (!element) {
        if (attempts++ < 60) frame = requestAnimationFrame(attach)
        return
      }
      observer = new IntersectionObserver(
        (entries) => {
          if (entries.some((entry) => entry.isIntersecting)) {
            requestAnimationFrame(() => setEntered(true))
            observer?.disconnect()
          }
        },
        { threshold: 0.3 },
      )
      observer.observe(element)
    }
    attach()
    return () => {
      cancelAnimationFrame(frame)
      observer?.disconnect()
    }
  }, [entered, ref, skip])
  return entered
}

/**
 * One ref callback that sets every ref given, so a part can measure its own
 * element and still pass it to a ref of the caller's. Each ref's cleanup, a
 * callback's own or the null an object ref is set back to, runs when the
 * element goes.
 */
export function mergeRefs<T>(...refs: (Ref<T> | undefined)[]): RefCallback<T> {
  return (node) => {
    const cleanups = refs.map((ref) => {
      if (typeof ref === 'function') {
        const cleanup = ref(node)
        return typeof cleanup === 'function' ? cleanup : () => ref(null)
      }
      if (ref) {
        ref.current = node
        return () => {
          ref.current = null
        }
      }
      return undefined
    })
    return () => {
      for (const cleanup of cleanups) cleanup?.()
    }
  }
}

const marked = new WeakSet<HTMLElement>()
let hiding: ResizeObserver | undefined

/**
 * Marks an element as mounted a frame after it first paints, so `data-mounted:`
 * can hold back entrances that would otherwise play on page load. The mark is
 * off while the element is under `display: none` and back once it is drawn
 * again, since an element shown again takes its starting style anew: a Text
 * diff in a tab faded in every word each time the tab opened.
 */
export function markMounted(node: HTMLElement | null) {
  if (!node) return undefined
  hiding ??= new ResizeObserver((entries) => {
    for (const { target } of entries) {
      if (!(target instanceof HTMLElement) || !marked.has(target)) continue
      // Written only when it changes: a write of the same value is still a mutation, which a flow reads as a change inside its row.
      const shown = target.checkVisibility()
      if (shown === 'mounted' in target.dataset) continue
      if (shown) target.dataset.mounted = ''
      else delete target.dataset.mounted
    }
  })
  const observer = hiding
  observer.observe(node)
  const frame = requestAnimationFrame(() => {
    marked.add(node)
    if (node.checkVisibility()) node.dataset.mounted = ''
  })
  return () => {
    cancelAnimationFrame(frame)
    observer.unobserve(node)
    marked.delete(node)
  }
}

/**
 * Styles the document now, so what was just set is where a transition starts
 * from, or the look an element is painted with before it moves. Returns the
 * style it read, which no caller needs.
 */
export function commitStyles(el: Element) {
  return getComputedStyle(el).transitionProperty
}

/** Whether a picture has loaded and can be drawn, as one from the cache already has when it mounts. */
export function imageLoaded(image: HTMLImageElement) {
  return image.complete && image.naturalWidth > 0
}
