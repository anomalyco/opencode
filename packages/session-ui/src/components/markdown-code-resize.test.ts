import { GlobalRegistrator } from "@happy-dom/global-registrator"
import { afterAll, beforeAll, expect, test } from "bun:test"
import { createCodeResizeHandle } from "./markdown-code-resize"

beforeAll(() => GlobalRegistrator.register())
afterAll(() => GlobalRegistrator.unregister())

function fixture() {
  const parent = document.createElement("div")
  Object.defineProperty(parent, "clientWidth", { value: 1000 })
  Object.defineProperty(parent, "clientHeight", { value: 800 })

  const wrapper = document.createElement("div")
  wrapper.style.width = "600px"
  wrapper.style.height = "200px"
  parent.append(wrapper)
  document.body.replaceChildren(parent)

  const handle = createCodeResizeHandle(wrapper)
  wrapper.append(handle.host)

  return { wrapper, handle }
}

function pointer(type: string, x: number, y: number) {
  if (typeof PointerEvent !== "undefined") {
    return new PointerEvent(type, { bubbles: true, cancelable: true, button: 0, pointerId: 1, clientX: x, clientY: y })
  }

  const event = new Event(type, { bubbles: true, cancelable: true }) as PointerEvent
  Object.defineProperties(event, {
    button: { value: 0 },
    pointerId: { value: 1 },
    clientX: { value: x },
    clientY: { value: y },
  })

  return event
}

test("drag resizes the code block and keeps it inside its parent", () => {
  const { wrapper, handle } = fixture()

  handle.host.dispatchEvent(pointer("pointerdown", 100, 100))
  window.dispatchEvent(pointer("pointermove", 150, 130))
  window.dispatchEvent(pointer("pointerup", 150, 130))

  expect(wrapper.style.width).toBe("650px")
  expect(wrapper.style.height).toBe("230px")
  expect(wrapper.hasAttribute("data-resized")).toBe(true)
  expect(handle.host.hasAttribute("data-dragging")).toBe(false)
})

test("multiple pointer moves follow the pointer instead of accumulating", () => {
  const { wrapper, handle } = fixture()

  handle.host.dispatchEvent(pointer("pointerdown", 100, 100))
  window.dispatchEvent(pointer("pointermove", 150, 130))
  window.dispatchEvent(pointer("pointermove", 170, 140))
  window.dispatchEvent(pointer("pointerup", 170, 140))

  expect(wrapper.style.width).toBe("670px")
  expect(wrapper.style.height).toBe("240px")
})

test("keyboard resizes and Home resets the code block", () => {
  const { wrapper, handle } = fixture()

  handle.host.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", shiftKey: true, bubbles: true }))
  expect(wrapper.style.width).toBe("664px")

  handle.host.dispatchEvent(new KeyboardEvent("keydown", { key: "Home", bubbles: true }))
  expect(wrapper.style.width).toBe("")
  expect(wrapper.style.height).toBe("")
  expect(wrapper.hasAttribute("data-resized")).toBe(false)
})

test("dispose stops listening for drags", () => {
  const { wrapper, handle } = fixture()

  handle.dispose()
  handle.host.dispatchEvent(pointer("pointerdown", 100, 100))
  window.dispatchEvent(pointer("pointermove", 200, 200))

  expect(wrapper.style.width).toBe("600px")
  expect(wrapper.style.height).toBe("200px")
})
