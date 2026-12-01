const MIN_WIDTH = 240
const MIN_HEIGHT = 96
const STEP = 16
const LARGE_STEP = STEP * 4

type DragState = {
  pointerId: number
  x: number
  y: number
  width: number
  height: number
}

export type CodeResizeHandle = {
  host: HTMLElement
  dispose: () => void
}

function pixels(value: string | undefined) {
  const number = Number.parseFloat(value ?? "")

  return Number.isFinite(number) ? number : 0
}

function bounds(wrapper: HTMLElement) {
  const rect = wrapper.getBoundingClientRect()
  const view = wrapper.ownerDocument.defaultView
  const parent = wrapper.parentElement
  const parentWidth = parent?.clientWidth || view?.innerWidth || 1024
  const parentHeight = parent?.clientHeight || view?.innerHeight || 768

  return {
    width: pixels(wrapper.style.width) || rect.width || parentWidth,
    height: pixels(wrapper.style.height) || rect.height || 160,
    maxWidth: Math.max(MIN_WIDTH, (view?.innerWidth ?? parentWidth) - rect.left - 8, parentWidth),
    maxHeight: Math.max(MIN_HEIGHT, (view?.innerHeight ?? parentHeight) - rect.top - 8, parentHeight * 0.75),
  }
}

function clamp(value: number, min: number, max: number) {
  return Math.min(Math.max(value, min), Math.max(min, max))
}

function applySize(wrapper: HTMLElement, width: number, height: number) {
  const { maxWidth, maxHeight } = bounds(wrapper)

  wrapper.style.maxWidth = "none"
  wrapper.style.width = `${Math.round(clamp(width, MIN_WIDTH, maxWidth))}px`
  wrapper.style.height = `${Math.round(clamp(height, MIN_HEIGHT, maxHeight))}px`
  wrapper.toggleAttribute("data-resized", true)
}

function reset(wrapper: HTMLElement) {
  wrapper.removeAttribute("data-resized")
  wrapper.style.removeProperty("max-width")
  wrapper.style.removeProperty("width")
  wrapper.style.removeProperty("height")
}

export function createCodeResizeHandle(
  wrapper: HTMLElement,
  label = "Resize code block",
  slot = "markdown-code-resize-handle",
): CodeResizeHandle {
  const host = document.createElement("div")

  host.setAttribute("data-slot", slot)
  host.setAttribute("aria-label", label)
  host.setAttribute("role", "button")
  host.setAttribute("tabindex", "0")

  let active: AbortController | undefined
  const outer = new AbortController()

  const stop = () => {
    active?.abort()
    active = undefined
    host.removeAttribute("data-dragging")
  }

  host.addEventListener(
    "pointerdown",
    (event) => {
      if (event.button !== 0 || active) return
      event.preventDefault()
      event.stopPropagation()

      const size = bounds(wrapper)
      applySize(wrapper, size.width, size.height)
      const drag: DragState = {
        pointerId: event.pointerId,
        x: event.clientX,
        y: event.clientY,
        width: size.width,
        height: size.height,
      }

      active = new AbortController()
      host.setAttribute("data-dragging", "true")
      host.setPointerCapture?.(event.pointerId)

      const prev = document.body.style.userSelect
      const cursor = document.body.style.cursor
      document.body.style.userSelect = "none"
      document.body.style.cursor = "nwse-resize"

      const release = () => {
        document.body.style.userSelect = prev
        document.body.style.cursor = cursor
      }

      const onMove = (next: PointerEvent) => {
        if (next.pointerId !== drag.pointerId) return
        applySize(wrapper, drag.width + next.clientX - drag.x, drag.height + next.clientY - drag.y)
      }

      const onEnd = (next: PointerEvent) => {
        if (next.pointerId !== drag.pointerId) return
        release()
        stop()
      }

      active.signal.addEventListener("abort", release, { once: true })
      window.addEventListener("pointermove", onMove, { signal: active.signal })
      window.addEventListener("pointerup", onEnd, { signal: active.signal })
      window.addEventListener("pointercancel", onEnd, { signal: active.signal })
    },
    { signal: outer.signal },
  )

  host.addEventListener(
    "dblclick",
    (event) => {
      event.preventDefault()
      reset(wrapper)
    },
    { signal: outer.signal },
  )

  host.addEventListener(
    "keydown",
    (event) => {
      const step = event.shiftKey ? LARGE_STEP : STEP
      const { width, height } = bounds(wrapper)

      if (event.key === "Home") {
        event.preventDefault()
        reset(wrapper)

        return
      }

      if (event.key === "ArrowLeft") applySize(wrapper, width - step, height)
      else if (event.key === "ArrowRight") applySize(wrapper, width + step, height)
      else if (event.key === "ArrowUp") applySize(wrapper, width, height - step)
      else if (event.key === "ArrowDown") applySize(wrapper, width, height + step)
      else return

      event.preventDefault()
    },
    { signal: outer.signal },
  )

  return {
    host,
    dispose: () => {
      outer.abort()
      stop()
    },
  }
}
