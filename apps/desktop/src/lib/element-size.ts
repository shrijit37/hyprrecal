import { useLayoutEffect, useState } from 'react'
import type { RefObject } from 'react'

/** An element's size in px, kept up to date. 0 by 0 until it is laid out. */
export function useSize(ref: RefObject<HTMLElement | null>) {
  const [size, setSize] = useState({ width: 0, height: 0 })
  useLayoutEffect(() => {
    let observer: ResizeObserver | undefined
    let frame = 0
    let attempts = 0
    // A placeholder can hand over the element after the first layout pass;
    // keep looking briefly so the observer is not lost with the first ref.
    const attach = () => {
      const element = ref.current
      if (!element) {
        if (attempts++ < 60) frame = requestAnimationFrame(attach)
        return
      }
      const { width, height } = element.getBoundingClientRect()
      setSize({ width, height })
      observer = new ResizeObserver(([entry]) => {
        if (!entry) return
        const { width, height } = entry.contentRect
        setSize((was) =>
          was.width === width && was.height === height ? was : { width, height },
        )
      })
      observer.observe(element)
    }
    attach()
    return () => {
      cancelAnimationFrame(frame)
      observer?.disconnect()
    }
  }, [ref])
  return size
}
