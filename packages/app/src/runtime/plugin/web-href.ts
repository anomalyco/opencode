/** A web address written in a session, never a relative file, fragment, or UNC path. Desktop renderer origins
 * need not be HTTP, so use the session server's web scheme for a network-path reference. */
export function webHref(written: string, server: string) {
  const value = written.trim()

  if (!/^(?:https?:\/\/|\/\/)(?![\/\\])/i.test(value) || !URL.canParse(value, server)) return
  const url = new URL(value, server)

  return /^https?:$/.test(url.protocol) ? url.href : undefined
}

/**
 * The web link a plain or Shift click opens in the session screen (its conversation and side panels), with `alternate`
 * set for Shift. A click with another modifier key, on a download, or outside the screen is left alone.
 */
export function webClick(event: MouseEvent, server: string) {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.altKey) return
  const anchor = event.target instanceof Element ? event.target.closest("a[href]") : null

  // `data-pane-row` holds the conversation and the side panels; dialogs and menus render outside it.
  if (!(anchor instanceof HTMLAnchorElement) || !anchor.closest("[data-pane-row]") || anchor.hasAttribute("download"))
    return
  const href = webHref(anchor.getAttribute("href") ?? "", server)

  return href ? { href, alternate: event.shiftKey } : undefined
}
