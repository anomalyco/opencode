const CENTERED = "[data-session-centered]"
const MIN_WIDTH = 360
const STEP = 16
const LARGE_STEP = STEP * 4

type ListMarginState = {
  width: number
  inset: number
  right: number
  panelWidth: number
}

type MarginSide = "start" | "end"

function length(value: string | undefined, panelWidth: number, fallback: number) {
  const raw = (value ?? "").trim()
  if (!raw) return fallback

  const parsed = Number.parseFloat(raw)
  if (!Number.isFinite(parsed)) return fallback

  return raw.endsWith("%") ? (panelWidth * parsed) / 100 : parsed
}

function percent(value: number, panelWidth: number) {
  if (!panelWidth) return "0%"
  return `${Math.round((value / panelWidth) * 100000) / 1000}%`
}

function clamp(value: number, min: number, max: number) {
  return Math.min(Math.max(value, min), Math.max(min, max))
}

export function readListMargin(panel: HTMLElement | undefined): ListMarginState {
  if (!panel) return { width: 744, inset: 0, right: 280, panelWidth: 1024 }

  const root = document.documentElement
  const panelRect = panel.getBoundingClientRect()
  const target = panel.querySelector(CENTERED)
  const rect = (target ?? panel).getBoundingClientRect()
  const panelWidth = panelRect.width || window.innerWidth || 1024
  const computed = getComputedStyle(root)
  const width =
    rect.width || length(computed.getPropertyValue("--container-session"), panelWidth, 744)
  const inset = target
    ? Math.max(0, rect.left - panelRect.left)
    : length(computed.getPropertyValue("--session-list-inset"), panelWidth, 0)

  return {
    width,
    inset,
    right: Math.max(0, panelWidth - inset - width),
    panelWidth,
  }
}

function sync(handle: HTMLElement, panel: HTMLElement | undefined, side: MarginSide) {
  const state = readListMargin(panel)
  const edge = side === "start" ? state.inset : state.inset + state.width

  handle.style.insetInlineStart = `${Math.round(edge)}px`
  handle.style.top = "50%"
}

export function applyListMargin(panel: HTMLElement | undefined, width: number, inset: number) {
  if (!panel) return
  const { panelWidth } = readListMargin(panel)
  const nextWidth = clamp(width, Math.min(MIN_WIDTH, panelWidth), panelWidth)
  const nextInset = clamp(inset, 0, Math.max(0, panelWidth - nextWidth))
  const root = document.documentElement

  root.dataset.sessionListMargin = "custom"
  root.style.setProperty("--container-session", percent(nextWidth, panelWidth))
  root.style.setProperty("--session-list-inset", percent(nextInset, panelWidth))
  return { width: nextWidth, inset: nextInset, panelWidth }
}

export function applyListMarginRight(panel: HTMLElement | undefined, right: number, inset?: number) {
  if (!panel) return
  const state = readListMargin(panel)
  const left = inset ?? state.inset

  return applyListMargin(panel, state.panelWidth - left - right, left)
}

export function resetListMargin() {
  const root = document.documentElement

  delete root.dataset.sessionListMargin
  root.style.removeProperty("--container-session")
  root.style.removeProperty("--session-list-inset")
}

export function attachSessionListMarginHandle(
  handle: HTMLElement,
  panel: () => HTMLElement | undefined,
  side: MarginSide = "start",
) {
  let active: AbortController | undefined
  const outer = new AbortController()

  const stop = () => {
    active?.abort()
    active = undefined
    handle.removeAttribute("data-dragging")
  }

  const update = () => sync(handle, panel(), side)

  update()
  window.addEventListener("resize", update, { signal: outer.signal })
  const observer = typeof ResizeObserver === "undefined" ? undefined : new ResizeObserver(update)
  observer?.observe(handle.parentElement ?? handle)

  handle.addEventListener(
    "pointerdown",
    (event) => {
      if (event.button !== 0 || active) return
      event.preventDefault()
      event.stopPropagation()

      const element = panel()
      if (!element) return
      const start = readListMargin(element)
      active = new AbortController()
      handle.setAttribute("data-dragging", "true")
      handle.setPointerCapture?.(event.pointerId)

      const onMove = (next: PointerEvent) => {
        const dx = next.clientX - event.clientX

        if (side === "start") {
          if (next.shiftKey) applyListMargin(element, start.width + dx, start.inset)
          else applyListMargin(element, start.width, start.inset + dx)
        } else applyListMarginRight(element, start.right - dx, start.inset)
        update()
      }

      const onEnd = (next: PointerEvent) => {
        if (next.pointerId === event.pointerId) stop()
      }

      window.addEventListener("pointermove", onMove, { signal: active.signal })
      window.addEventListener("pointerup", onEnd, { signal: active.signal })
      window.addEventListener("pointercancel", onEnd, { signal: active.signal })
    },
    { signal: outer.signal },
  )

  handle.addEventListener(
    "dblclick",
    (event) => {
      event.preventDefault()
      resetListMargin()
      update()
    },
    { signal: outer.signal },
  )

  handle.addEventListener(
    "keydown",
    (event) => {
      const element = panel()
      if (!element) return
      const step = event.shiftKey ? LARGE_STEP : STEP
      const state = readListMargin(element)

      if (event.key === "Home") {
        event.preventDefault()
        resetListMargin()
        update()
        return
      }

      if (side === "start") {
        if (event.key === "ArrowLeft") applyListMargin(element, state.width - (event.shiftKey ? step : 0), state.inset - step)
        else if (event.key === "ArrowRight")
          applyListMargin(element, state.width + (event.shiftKey ? step : 0), state.inset + step)
        else if (event.key === "ArrowUp") applyListMargin(element, state.width + step, state.inset)
        else if (event.key === "ArrowDown") applyListMargin(element, state.width - step, state.inset)
        else return
      } else {
        if (event.key === "ArrowLeft") applyListMarginRight(element, state.right + step, state.inset)
        else if (event.key === "ArrowRight") applyListMarginRight(element, state.right - step, state.inset)
        else if (event.key === "ArrowUp") applyListMargin(element, state.width + step, state.inset)
        else if (event.key === "ArrowDown") applyListMargin(element, state.width - step, state.inset)
        else return
      }

      event.preventDefault()
      update()
    },
    { signal: outer.signal },
  )

  return () => {
    outer.abort()
    observer?.disconnect()
    stop()
  }
}
