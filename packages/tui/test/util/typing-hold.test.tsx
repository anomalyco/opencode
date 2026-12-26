/** @jsxImportSource @opentui/solid */
import { ManualClock } from "@opentui/core/testing"
import { testRender, useKeyboard, useRenderer } from "@opentui/solid"
import { expect, test } from "bun:test"
import { holdTypedInput, markTyped, TYPING_HOLD_MS } from "../../src/util/typing-hold"

async function mount(typed: boolean) {
  const keys: string[] = []
  function Prompt() {
    const renderer = useRenderer()
    if (typed) markTyped(renderer)
    holdTypedInput(renderer)
    useKeyboard((event) => keys.push(event.name))
    return <text>prompt</text>
  }
  const clock = new ManualClock()
  const setup = await testRender(() => <Prompt />, { width: 40, height: 5, kittyKeyboard: true, clock })
  return { keys, setup, clock }
}

test("a prompt that appears while the user types ignores their keys until the keyboard is quiet", async () => {
  const { keys, setup, clock } = await mount(true)
  try {
    setup.mockInput.pressKey("l")
    setup.mockInput.pressEnter()
    expect(keys).toEqual([])
    // Shortcuts are never typed by accident.
    setup.mockInput.pressKey("p", { ctrl: true })
    expect(keys).toEqual(["p"])
    // Each held key starts the quiet period again.
    clock.advance(TYPING_HOLD_MS - 1)
    setup.mockInput.pressKey("o")
    clock.advance(TYPING_HOLD_MS - 1)
    setup.mockInput.pressEnter()
    expect(keys).toEqual(["p"])
    clock.advance(TYPING_HOLD_MS)
    setup.mockInput.pressEnter()
    expect(keys).toEqual(["p", "return"])
  } finally {
    setup.renderer.destroy()
  }
})

test("a prompt takes keys at once when nothing was typed just before it", async () => {
  const { keys, setup } = await mount(false)
  try {
    setup.mockInput.pressEnter()
    expect(keys).toEqual(["return"])
  } finally {
    setup.renderer.destroy()
  }
})
