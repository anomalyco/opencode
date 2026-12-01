import { afterAll, expect, test } from "bun:test"
import {
  applyListMargin,
  applyListMarginRight,
  attachSessionListMarginHandle,
  readListMargin,
  resetListMargin,
} from "../src/session/timeline/list-margin"

afterAll(() => resetListMargin())

function cssPx(value: string, panelWidth: number, fallback: number) {
  const raw = value.trim()
  const parsed = Number.parseFloat(raw)

  if (!Number.isFinite(parsed)) return fallback
  return raw.endsWith("%") ? (panelWidth * parsed) / 100 : parsed
}

function fixture(initialWidth = 1200) {
  const panel = document.createElement("div")
  const target = document.createElement("div")
  target.setAttribute("data-session-centered", "")
  panel.append(target)
  document.body.replaceChildren(panel)

  let panelWidth = initialWidth
  panel.getBoundingClientRect = () => ({ left: 0, top: 0, width: panelWidth, height: 800 }) as DOMRect
  target.getBoundingClientRect = () => {
    const root = document.documentElement.style
    const inset = cssPx(root.getPropertyValue("--session-list-inset"), panelWidth, 228)
    const width = cssPx(root.getPropertyValue("--container-session"), panelWidth, 744)
    return { left: inset, top: 0, width, height: 400 } as DOMRect
  }

  return {
    panel,
    target,
    resize(next: number) {
      panelWidth = next
      window.dispatchEvent(new Event("resize"))
    },
  }
}

function pointer(type: string, x: number, y: number, shiftKey = false) {
  if (typeof PointerEvent !== "undefined") {
    return new PointerEvent(type, { bubbles: true, cancelable: true, button: 0, pointerId: 1, clientX: x, clientY: y, shiftKey })
  }

  const event = new Event(type, { bubbles: true, cancelable: true }) as PointerEvent
  Object.defineProperties(event, {
    button: { value: 0 },
    pointerId: { value: 1 },
    clientX: { value: x },
    clientY: { value: y },
    shiftKey: { value: shiftKey },
  })

  return event
}

test("reads the centered list's width and inset", () => {
  resetListMargin()
  const { panel } = fixture()

  expect(readListMargin(panel)).toEqual({ width: 744, inset: 228, right: 228, panelWidth: 1200 })
})

test("drag moves the list margin without changing its width", () => {
  resetListMargin()
  const { panel } = fixture()
  const handle = document.createElement("div")
  const detach = attachSessionListMarginHandle(handle, () => panel)
  document.body.append(handle)

  expect(handle.style.insetInlineStart).toBe("228px")

  handle.dispatchEvent(pointer("pointerdown", 100, 10))
  window.dispatchEvent(pointer("pointermove", 150, 10))
  window.dispatchEvent(pointer("pointerup", 150, 10))

  expect(document.documentElement.dataset.sessionListMargin).toBe("custom")
  expect(document.documentElement.style.getPropertyValue("--session-list-inset")).toBe("23.167%")
  expect(document.documentElement.style.getPropertyValue("--container-session")).toBe("62%")
  expect(handle.style.insetInlineStart).toBe("278px")

  handle.dispatchEvent(new MouseEvent("dblclick", { bubbles: true, cancelable: true }))
  expect(document.documentElement.dataset.sessionListMargin).toBeUndefined()

  detach()
})

test("shift drag resizes the list and clamps the inset", () => {
  resetListMargin()
  const { panel } = fixture()
  applyListMargin(panel, 744, 500)

  expect(document.documentElement.style.getPropertyValue("--container-session")).toBe("62%")
  expect(document.documentElement.style.getPropertyValue("--session-list-inset")).toBe("38%")

  resetListMargin()
})

test("right handle drags the right edge without moving the left margin", () => {
  resetListMargin()
  const { panel } = fixture()
  const handle = document.createElement("div")
  const detach = attachSessionListMarginHandle(handle, () => panel, "end")
  document.body.append(handle)

  expect(handle.style.insetInlineStart).toBe("972px")

  handle.dispatchEvent(pointer("pointerdown", 1000, 10))
  window.dispatchEvent(pointer("pointermove", 950, 10))
  window.dispatchEvent(pointer("pointerup", 950, 10))

  expect(document.documentElement.style.getPropertyValue("--container-session")).toBe("57.833%")
  expect(document.documentElement.style.getPropertyValue("--session-list-inset")).toBe("19%")
  expect(handle.style.insetInlineStart).toBe("922px")

  applyListMarginRight(panel, 50)
  expect(document.documentElement.style.getPropertyValue("--container-session")).toBe("76.833%")
  expect(document.documentElement.style.getPropertyValue("--session-list-inset")).toBe("19%")

  resetListMargin()
  detach()
})

test("custom margins scale with the panel when it narrows", () => {
  resetListMargin()
  const { panel, resize } = fixture()
  const start = document.createElement("div")
  const end = document.createElement("div")
  const detachStart = attachSessionListMarginHandle(start, () => panel, "start")
  const detachEnd = attachSessionListMarginHandle(end, () => panel, "end")
  document.body.append(start, end)

  applyListMargin(panel, 744, 228)
  expect(start.style.insetInlineStart).toBe("228px")
  expect(end.style.insetInlineStart).toBe("972px")

  resize(800)

  expect(document.documentElement.style.getPropertyValue("--container-session")).toBe("62%")
  expect(document.documentElement.style.getPropertyValue("--session-list-inset")).toBe("19%")
  expect(readListMargin(panel)).toEqual({ width: 496, inset: 152, right: 152, panelWidth: 800 })
  expect(start.style.insetInlineStart).toBe("152px")
  expect(end.style.insetInlineStart).toBe("648px")

  resetListMargin()
  detachStart()
  detachEnd()
})
