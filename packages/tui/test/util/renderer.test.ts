import { expect, test } from "bun:test"
import { NativeError, NativeStatus, RendererControlState } from "@opentui/core"
import { createTestRenderer } from "@opentui/core/testing"
import { destroyRenderer, setTerminalTitle } from "../../src/util/renderer"

test("sets a title that contains control characters", async () => {
  await using setup = await createTestRenderer({ width: 10, height: 2 })
  await setup.renderer.setupTerminal()
  expect(() => setTerminalTitle(setup.renderer, "Fix parser bug\nin tokenizer")).not.toThrow()
})

test("ignores a title rejected by output backpressure", () => {
  const renderer = {
    isDestroyed: false,
    controlState: RendererControlState.IDLE,
    setTerminalTitle() {
      throw new NativeError("ot_session_control", NativeStatus.OutputBackpressure)
    },
  }
  expect(() => setTerminalTitle(renderer, "OpenCode")).not.toThrow()
})

test("clears the title and still destroys when output is backpressured", () => {
  const calls: string[] = []
  destroyRenderer({
    isDestroyed: false,
    controlState: RendererControlState.IDLE,
    setTerminalTitle() {
      calls.push("title")
      throw new NativeError("ot_session_control", NativeStatus.OutputBackpressure)
    },
    destroy() {
      calls.push("destroy")
    },
  })
  expect(calls).toEqual(["title", "destroy"])
})

test("rethrows unexpected title failures", () => {
  const failure = new Error("title failed")
  const renderer = {
    isDestroyed: false,
    controlState: RendererControlState.IDLE,
    setTerminalTitle() {
      throw failure
    },
  }
  expect(() => setTerminalTitle(renderer, "OpenCode")).toThrow(failure)
})

test("clears the terminal title before destroying the renderer", () => {
  const calls: string[] = []
  destroyRenderer({
    isDestroyed: false,
    controlState: RendererControlState.IDLE,
    setTerminalTitle(title) {
      calls.push(`title:${title}`)
    },
    destroy() {
      calls.push("destroy")
    },
  })
  expect(calls).toEqual(["title:", "destroy"])
})

test("skips the title from suspend until resume completes and destroys a suspended renderer", async () => {
  await using setup = await createTestRenderer({ width: 10, height: 2 })
  await setup.renderer.setupTerminal()
  const suspending = setup.renderer.suspend()
  setTerminalTitle(setup.renderer, "suspending")
  await suspending
  const resuming = setup.renderer.resume()
  setTerminalTitle(setup.renderer, "resuming")
  await resuming
  await setup.renderer.suspend()
  destroyRenderer(setup.renderer)
  expect(setup.renderer.isDestroyed).toBe(true)
  expect(() => destroyRenderer(setup.renderer)).not.toThrow()
  await setup.renderer.closed
  expect(() => destroyRenderer(setup.renderer)).not.toThrow()
})
