import { afterEach, expect, test } from "bun:test"
import { openGesture, releaseOpenGesture, retainOpenGesture } from "./overlay-focus"

const setWindow = (value: Pick<Window, "addEventListener" | "removeEventListener"> | undefined) =>
  Object.defineProperty(globalThis, "window", { value, configurable: true })

afterEach(() => setWindow(undefined))

// Server rendering mounts selects and menus with no window, as the Console's site prerender does.
test("an overlay mounts and unmounts on the server without a window", () => {
  expect(globalThis.window).toBeUndefined()
  expect(() => {
    retainOpenGesture()
    releaseOpenGesture()
  }).not.toThrow()
  expect(openGesture()).toBe("none")
})

test("the first overlay to mount adds the gesture listeners and the last to unmount removes them", () => {
  const added: string[] = []

  const removed: string[] = []

  setWindow({
    addEventListener: (type: string) => added.push(type),
    removeEventListener: (type: string) => removed.push(type),
  })

  retainOpenGesture()
  retainOpenGesture()
  expect(added).toEqual(["pointerdown", "click", "keydown"])

  releaseOpenGesture()
  expect(removed).toEqual([])

  releaseOpenGesture()
  expect(removed).toEqual(["pointerdown", "click", "keydown"])
})
