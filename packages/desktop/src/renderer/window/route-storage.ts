export function getLastActiveUrl(windowID: string) {
  if (typeof localStorage !== "object") return "/"

  try {
    return acceptedLastActiveUrl(localStorage.getItem(windowLastActiveUrlKey(windowID)))
  } catch {
    return "/"
  }
}

/** Whether this window stored where it was, so a reload stays there instead of reopening its first route. */
export function hasLastActiveUrl(windowID: string) {
  try {
    return localStorage.getItem(windowLastActiveUrlKey(windowID)) !== null
  } catch {
    return false
  }
}

export function setLastActiveUrl(windowID: string, value: string) {
  if (typeof localStorage !== "object") return

  try {
    localStorage.setItem(windowLastActiveUrlKey(windowID), value)
  } catch {}
}

export function acceptedLastActiveUrl(value: string | null | undefined) {
  if (value === "/") return value
  const path = value?.split(/[?#]/, 1)[0]

  if (path === "/settings") return value ?? "/"

  if (path === "/new-session") return value ?? "/"

  if (/^\/server\/[^/]+\/session\/[^/]+$/.test(path ?? "")) return value ?? "/"

  return "/"
}

function windowLastActiveUrlKey(windowID: string) {
  return `opencode.desktop.window.${windowID}.last-active-url`
}
