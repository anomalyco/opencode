import { afterEach, describe, expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createModelPaint, modelPaintKey, type ModelPaintKey } from "./paint"

type RowDef = {
  readonly providerID: string
  readonly modelID: string
  readonly name: string
  readonly visible: boolean
}

const originalElementFromPoint = document.elementFromPoint.bind(document)

let cleanups: Array<() => void> = []

afterEach(() => {
  document.elementFromPoint = originalElementFromPoint

  for (const cleanup of cleanups.reverse()) cleanup()
  cleanups = []
})

function mountList(layout: "settings" | "manage", rows: readonly RowDef[]) {
  const state = new Map<string, boolean>(rows.map((row) => [modelPaintKey(row), row.visible]))
  const calls: Array<{ key: ModelPaintKey; visible: boolean }> = []
  const visible = (key: ModelPaintKey) => state.get(modelPaintKey(key)) ?? false

  const setVisibility = (key: ModelPaintKey, next: boolean) => {
    calls.push({ key, visible: next })
    state.set(modelPaintKey(key), next)
  }

  const container = document.createElement("div")
  document.body.append(container)

  for (const row of rows) {
    const key = { providerID: row.providerID, modelID: row.modelID }
    const input = document.createElement("input")
    input.type = "checkbox"
    input.setAttribute("role", "switch")
    input.setAttribute("data-slot", "switch-input")
    input.checked = row.visible
    input.addEventListener("change", () => setVisibility(key, input.checked))

    const control = document.createElement("div")
    control.setAttribute("data-slot", "switch-control")
    control.addEventListener("click", () => setVisibility(key, !visible(key)))

    if (layout === "settings") {
      const settingsRow = document.createElement("div")
      settingsRow.setAttribute("data-component", "settings-row")

      const title = document.createElement("div")
      title.setAttribute("data-slot", "settings-row-title")
      title.textContent = row.name

      const marker = document.createElement("div")
      marker.dataset.modelPaintKey = modelPaintKey(key)
      marker.append(input, control)

      settingsRow.append(title, marker)
      container.append(settingsRow)
      continue
    }

    const manageRow = document.createElement("div")
    manageRow.className = "search-list-row"
    manageRow.dataset.modelPaintKey = modelPaintKey(key)
    manageRow.addEventListener("click", () => setVisibility(key, !visible(key)))

    const title = document.createElement("span")
    title.className = "search-list-title"
    title.textContent = row.name

    const trailing = document.createElement("div")
    trailing.className = "search-list-trailing"
    trailing.addEventListener("click", (event) => event.stopPropagation())
    trailing.append(input, control)

    manageRow.append(title, trailing)
    container.append(manageRow)
  }

  const root = createRoot((dispose) => {
    const paint = createModelPaint({ visible, setVisibility })
    paint.ref(container)

    return { dispose, paint }
  })

  cleanups.push(() => {
    root.dispose()
    container.remove()
  })

  const rowElement = (key: ModelPaintKey) => {
    const marker = container.querySelector<HTMLElement>(`[data-model-paint-key="${modelPaintKey(key)}"]`)!

    return layout === "settings" ? marker.closest<HTMLElement>('[data-component="settings-row"]')! : marker
  }

  return { container, state, calls, rowElement, paint: root.paint, dispose: root.dispose }
}

function pointAt(element: Element | null) {
  document.elementFromPoint = () => element
}

function pointer(type: string, init: PointerEventInit = {}) {
  return new PointerEvent(type, { bubbles: true, cancelable: true, pointerId: 1, button: 0, buttons: 1, ...init })
}

const SAMPLE: readonly RowDef[] = [
  { providerID: "ollama", modelID: "llama3:8b", name: "Llama 3 8B", visible: true },
  { providerID: "ollama", modelID: "qwen2.5:14b", name: "Qwen 2.5 14B", visible: false },
  { providerID: "openai", modelID: "gpt-5", name: "GPT-5", visible: true },
]

describe("createModelPaint", () => {
  test.each(["settings", "manage"] as const)(
    "mouse press-and-drag paints crossed rows in %s layout without redundant writes",
    (layout) => {
      const view = mountList(layout, SAMPLE)
      const first = view.rowElement(SAMPLE[0])
      const second = view.rowElement(SAMPLE[1])
      const third = view.rowElement(SAMPLE[2])

      first
        .querySelector('[data-slot="settings-row-title"], .search-list-title')!
        .dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))

      expect(view.paint.painting()).toBe(true)
      expect(view.state.get("ollama:llama3:8b")).toBe(false)

      // Second row is already false, so crossing it does not issue a redundant setVisibility call.
      pointAt(second)
      window.dispatchEvent(pointer("pointermove", { pointerType: "mouse", clientX: 10, clientY: 20 }))
      pointAt(third)
      window.dispatchEvent(pointer("pointermove", { pointerType: "mouse", clientX: 10, clientY: 40 }))
      window.dispatchEvent(pointer("pointerup", { pointerType: "mouse", buttons: 0 }))

      expect(view.paint.painting()).toBe(false)
      expect(view.state.get("ollama:llama3:8b")).toBe(false)
      expect(view.state.get("ollama:qwen2.5:14b")).toBe(false)
      expect(view.state.get("openai:gpt-5")).toBe(false)
      expect(view.calls).toEqual([
        { key: { providerID: "ollama", modelID: "llama3:8b" }, visible: false },
        { key: { providerID: "openai", modelID: "gpt-5" }, visible: false },
      ])
    },
  )

  test("pen press-and-drag paints rows the same way as mouse", () => {
    const view = mountList("manage", SAMPLE)
    const second = view.rowElement(SAMPLE[1])
    const third = view.rowElement(SAMPLE[2])

    second.dispatchEvent(pointer("pointerdown", { pointerType: "pen" }))
    pointAt(third)
    window.dispatchEvent(pointer("pointermove", { pointerType: "pen", clientX: 10, clientY: 40 }))
    window.dispatchEvent(pointer("pointerup", { pointerType: "pen", buttons: 0 }))

    expect(view.state.get("ollama:qwen2.5:14b")).toBe(true)
    expect(view.state.get("openai:gpt-5")).toBe(true)
    expect(view.calls).toEqual([{ key: { providerID: "ollama", modelID: "qwen2.5:14b" }, visible: true }])
  })

  test.each(["settings", "manage"] as const)(
    "single mouse click on the switch control toggles once without double-toggling in %s layout",
    (layout) => {
      const view = mountList(layout, SAMPLE)
      const control = view.rowElement(SAMPLE[0]).querySelector<HTMLElement>('[data-slot="switch-control"]')!

      control.dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))
      window.dispatchEvent(pointer("pointerup", { pointerType: "mouse", buttons: 0 }))
      control.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))

      expect(view.state.get("ollama:llama3:8b")).toBe(false)
      expect(view.calls).toHaveLength(1)
    },
  )

  test("single mouse click on a manage-models row toggles once without double-toggling", () => {
    const view = mountList("manage", SAMPLE)
    const row = view.rowElement(SAMPLE[0])

    row.dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))
    window.dispatchEvent(pointer("pointerup", { pointerType: "mouse", buttons: 0 }))
    row.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))

    expect(view.state.get("ollama:llama3:8b")).toBe(false)
    expect(view.calls).toHaveLength(1)
  })

  test.each(["settings", "manage"] as const)(
    "keyboard activation (detail 0) on the switch still toggles in %s layout",
    (layout) => {
      const view = mountList(layout, SAMPLE)
      const row = view.rowElement(SAMPLE[0])
      const input = row.querySelector<HTMLInputElement>('[data-slot="switch-input"]')!

      // Even right after a mouse press that released outside without firing click, keyboard Space (detail 0) works.
      row.dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))
      window.dispatchEvent(pointer("pointerup", { pointerType: "mouse", buttons: 0 }))
      expect(view.state.get("ollama:llama3:8b")).toBe(false)

      const clickEvent = new MouseEvent("click", { bubbles: true, cancelable: true, detail: 0 })
      input.dispatchEvent(clickEvent)
      expect(clickEvent.defaultPrevented).toBe(false)

      input.checked = true
      input.dispatchEvent(new Event("change", { bubbles: true }))
      expect(view.state.get("ollama:llama3:8b")).toBe(true)
    },
  )

  test("touch drag does not paint, and a touch tap still toggles even when click is a plain MouseEvent", () => {
    const view = mountList("manage", SAMPLE)
    const first = view.rowElement(SAMPLE[0])
    const second = view.rowElement(SAMPLE[1])
    const control = first.querySelector<HTMLElement>('[data-slot="switch-control"]')!

    // Leave click suppression pending from a prior mouse release that fired no click.
    second.dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))
    window.dispatchEvent(pointer("pointerup", { pointerType: "mouse", buttons: 0 }))
    expect(view.state.get("ollama:qwen2.5:14b")).toBe(true)

    // Touch drag across rows does not paint.
    first.dispatchEvent(pointer("pointerdown", { pointerType: "touch" }))
    expect(view.paint.painting()).toBe(false)
    pointAt(second)
    window.dispatchEvent(pointer("pointermove", { pointerType: "touch", clientX: 10, clientY: 20 }))
    window.dispatchEvent(pointer("pointerup", { pointerType: "touch", buttons: 0 }))
    expect(view.state.get("ollama:llama3:8b")).toBe(true)

    // Touch tap fires a plain MouseEvent click (like Safari < 18.2); switch toggles once.
    control.dispatchEvent(pointer("pointerdown", { pointerType: "touch" }))
    window.dispatchEvent(pointer("pointerup", { pointerType: "touch", buttons: 0 }))
    control.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, detail: 1 }))

    expect(view.state.get("ollama:llama3:8b")).toBe(false)
  })

  test("pointercancel, window blur, lost button state, non-primary buttons, and unmount stop painting cleanly", () => {
    const view = mountList("settings", SAMPLE)
    const first = view.rowElement(SAMPLE[0])
    const third = view.rowElement(SAMPLE[2])

    // Right-click does not paint.
    first.dispatchEvent(pointer("pointerdown", { pointerType: "mouse", button: 2, buttons: 2 }))
    expect(view.paint.painting()).toBe(false)
    expect(view.calls).toHaveLength(0)

    // pointercancel stops painting.
    first.dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))
    expect(view.paint.painting()).toBe(true)
    window.dispatchEvent(pointer("pointercancel", { pointerType: "mouse", buttons: 0 }))
    expect(view.paint.painting()).toBe(false)
    pointAt(third)
    window.dispatchEvent(pointer("pointermove", { pointerType: "mouse", clientX: 10, clientY: 40 }))
    expect(view.state.get("openai:gpt-5")).toBe(true)

    // window blur stops painting.
    first.dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))
    expect(view.paint.painting()).toBe(true)
    window.dispatchEvent(new Event("blur"))
    expect(view.paint.painting()).toBe(false)

    // pointermove with primary button released (buttons: 0) stops painting.
    first.dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))
    expect(view.paint.painting()).toBe(true)
    pointAt(third)
    window.dispatchEvent(pointer("pointermove", { pointerType: "mouse", buttons: 0, clientX: 10, clientY: 40 }))
    expect(view.paint.painting()).toBe(false)
    expect(view.state.get("openai:gpt-5")).toBe(true)

    // Unmount detaches listeners.
    const countBeforeDispose = view.calls.length
    view.dispose()
    first.dispatchEvent(pointer("pointerdown", { pointerType: "mouse" }))
    expect(view.calls).toHaveLength(countBeforeDispose)
  })
})
