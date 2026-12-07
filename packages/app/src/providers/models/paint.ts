import { makeEventListener } from "@solid-primitives/event-listener"
import { createSignal, onCleanup, untrack } from "solid-js"
import {
  createModelPaintState,
  painting,
  suppressesClick,
  transitionModelPaint,
  type ModelPaintEvent,
} from "./paint-machine"

export type ModelPaintKey = { readonly providerID: string; readonly modelID: string }

export const modelPaintKey = (key: ModelPaintKey) => `${key.providerID}:${key.modelID}`

// Provider IDs have no colon; model IDs may (`llama3:8b`).
function fromPaintKey(key: string): ModelPaintKey {
  const index = key.indexOf(":")

  return { providerID: key.slice(0, index), modelID: key.slice(index + 1) }
}

function rowPaintKey(target: EventTarget | null, container: HTMLElement | undefined) {
  if (!(target instanceof Element)) return

  if (container && !container.contains(target)) return

  const direct = target.closest<HTMLElement>("[data-model-paint-key]")

  if (direct && (!container || container.contains(direct))) return direct.dataset.modelPaintKey

  const row = target.closest('[data-component="settings-row"]')

  if (!row || (container && !container.contains(row))) return

  return row.querySelector<HTMLElement>("[data-model-paint-key]")?.dataset.modelPaintKey
}

/**
 * Wires press-and-drag visibility painting onto a model list container. Pressing a row with a mouse or pen toggles it
 * and paints that value onto every row crossed until release; touch and keyboard stay on their native click paths.
 */
export function createModelPaint(options: {
  visible: (key: ModelPaintKey) => boolean
  setVisibility: (key: ModelPaintKey, visible: boolean) => void
}) {
  const [state, setState] = createSignal(createModelPaintState())
  let container: HTMLElement | undefined
  const clickOptions = { capture: true } as const

  const dispatch = (event: ModelPaintEvent) =>
    untrack(() => {
      const result = transitionModelPaint(state(), event)

      setState(result.state)
      result.effects.forEach((effect) => {
        const key = fromPaintKey(effect.key)

        if (options.visible(key) !== effect.visible) options.setVisibility(key, effect.visible)
      })
    })

  // Touch drags scroll the list, so only a mouse or pen paints; a tap still toggles through the switch or row click.
  const onPointerDown = (event: PointerEvent) => {
    if (event.button !== 0 || event.pointerType === "touch") {
      dispatch({ type: "pointer.ignored" })

      return
    }

    const key = rowPaintKey(event.target, container)

    if (!key) {
      dispatch({ type: "pointer.ignored" })

      return
    }

    dispatch({ type: "row.pressed", pointerId: event.pointerId, key, visible: options.visible(fromPaintKey(key)) })
  }

  // The press already toggled the row, so controls inside it must not toggle again on the click that follows.
  // Keyboard activation (`detail` 0) and touch taps (which did not start a paint) pass through untouched.
  const onClick = (event: MouseEvent) => {
    if (event.detail === 0 || !suppressesClick(state())) return
    const key = rowPaintKey(event.target, container)

    dispatch({ type: "click.consumed" })

    if (!key) return
    event.preventDefault()
    event.stopPropagation()
  }

  const detach = () => {
    if (!container) return
    container.removeEventListener("pointerdown", onPointerDown)
    container.removeEventListener("click", onClick, clickOptions)
    container = undefined
  }

  const ref = (element: HTMLElement) => {
    if (container === element) return
    detach()
    container = element
    element.addEventListener("pointerdown", onPointerDown)
    element.addEventListener("click", onClick, clickOptions)
  }

  makeEventListener(window, "pointermove", (event) => {
    if (!painting(state())) return

    // If the primary button was released outside the window without delivering pointerup, stop painting.
    if ((event.buttons & 1) === 0) {
      dispatch({ type: "pointer.cancelled", pointerId: event.pointerId })

      return
    }

    const key = rowPaintKey(document.elementFromPoint(event.clientX, event.clientY), container)

    if (key) dispatch({ type: "row.entered", pointerId: event.pointerId, key })
  })
  makeEventListener(window, "pointerup", (event) => dispatch({ type: "pointer.released", pointerId: event.pointerId }))
  makeEventListener(window, "pointercancel", (event) =>
    dispatch({ type: "pointer.cancelled", pointerId: event.pointerId }),
  )
  makeEventListener(window, "blur", () => dispatch({ type: "disposed" }))
  onCleanup(() => {
    detach()
    dispatch({ type: "disposed" })
  })

  return {
    painting: () => painting(state()),
    ref,
  }
}
