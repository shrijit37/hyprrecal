export function reachable(element: Element) {
  return (
    element.isConnected &&
    element.checkVisibility({ visibilityProperty: true }) &&
    element.closest('[inert]') === null &&
    !element.matches(':disabled')
  )
}

/**
 * Whether focus was lost from `from`: it is still there, or has fallen to the
 * page, and `from` can no longer be reached, such as a control the change
 * removed, hid or turned off. The caller then hands it to what replaced it.
 */
export function focusLost(from: Element) {
  const active = document.activeElement
  if (active && active !== document.body && active !== from) return false
  return !reachable(from)
}
