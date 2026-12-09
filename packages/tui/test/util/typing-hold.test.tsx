/** @jsxImportSource @opentui/solid */
import { testRender, useKeyboard, useRenderer } from "@opentui/solid"
import { expect, test } from "bun:test"
import { holdTypedInput, markTyped } from "../../src/util/typing-hold"

const ms = 40

async function mount(typed: boolean) {
  const keys: string[] = []
  function Prompt() {
    const renderer = useRenderer()
    if (typed) markTyped(renderer)
    holdTypedInput(renderer, ms)
    useKeyboard((event) => keys.push(event.name))
    return <text>prompt</text>
  }
  const setup = await testRender(() => <Prompt />, { width: 40, height: 5, kittyKeyboard: true })
  return { keys, setup }
}

test("a prompt that appears while the user types ignores their keys until the keyboard is quiet", async () => {
  const { keys, setup } = await mount(true)
  try {
    setup.mockInput.pressKey("l")
    setup.mockInput.pressEnter()
    expect(keys).toEqual([])
    // Shortcuts are never typed by accident.
    setup.mockInput.pressKey("p", { ctrl: true })
    expect(keys).toEqual(["p"])
    // Each held key starts the quiet period again.
    await Bun.sleep(ms / 2)
    setup.mockInput.pressKey("o")
    await Bun.sleep(ms / 2)
    setup.mockInput.pressEnter()
    expect(keys).toEqual(["p"])
    await Bun.sleep(ms * 2)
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
