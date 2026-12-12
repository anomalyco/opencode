import { expect, jest, mock, test } from "bun:test"
import { RendererControlState } from "@opentui/core"
import { createTestRenderer } from "@opentui/core/testing"
import { destroyRenderer, setTerminalTitle, watchTerminalSize } from "../../src/util/renderer"

test("sets a title that contains control characters", async () => {
  await using setup = await createTestRenderer({ width: 10, height: 2 })
  await setup.renderer.setupTerminal()
  expect(() => setTerminalTitle(setup.renderer, "Fix parser bug\nin tokenizer")).not.toThrow()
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

test("recovers a terminal size change without a signal and stops polling when disposed", () => {
  jest.useFakeTimers()
  const renderer = {
    isDestroyed: false,
    controlState: RendererControlState.IDLE,
    terminalWidth: 80,
    terminalHeight: 24,
    width: 80,
    height: 6,
    resize: mock((width: number, height: number) => {
      renderer.terminalWidth = width
      renderer.terminalHeight = height
    }),
  }
  let size: [number, number] = [80, 24]
  let cachedSize = size
  const output = {
    isTTY: true,
    getWindowSize: mock(() => cachedSize),
    _refreshSize() {
      cachedSize = size
    },
  }
  const stop = watchTerminalSize(renderer, output)
  try {
    jest.advanceTimersByTime(1000)
    expect(renderer.resize).not.toHaveBeenCalled()
    size = [100, 0]
    jest.advanceTimersByTime(1000)
    expect(renderer.resize).not.toHaveBeenCalled()
    size = [100, 40]
    jest.advanceTimersByTime(2000)
    expect(renderer.resize).toHaveBeenCalledTimes(1)
    expect(renderer.resize).toHaveBeenCalledWith(100, 40)
    stop()
    jest.advanceTimersByTime(1000)
    expect(output.getWindowSize).toHaveBeenCalledTimes(4)
  } finally {
    stop()
    jest.useRealTimers()
  }
})

test("does not read terminal size while the renderer is suspended or destroyed", () => {
  jest.useFakeTimers()
  const renderer = {
    isDestroyed: false,
    controlState: RendererControlState.EXPLICIT_SUSPENDED,
    terminalWidth: 80,
    terminalHeight: 24,
    resize: mock(() => {}),
  }
  const output = { isTTY: true, getWindowSize: mock((): [number, number] => [100, 40]) }
  const stop = watchTerminalSize(renderer, output)
  try {
    jest.advanceTimersByTime(1000)
    expect(output.getWindowSize).not.toHaveBeenCalled()
    renderer.controlState = RendererControlState.IDLE
    jest.advanceTimersByTime(1000)
    expect(renderer.resize).toHaveBeenCalledWith(100, 40)
    renderer.isDestroyed = true
    jest.advanceTimersByTime(1000)
    expect(output.getWindowSize).toHaveBeenCalledTimes(1)
  } finally {
    stop()
    jest.useRealTimers()
  }
})

test("does not poll redirected output", () => {
  jest.useFakeTimers()
  const getWindowSize = mock((): [number, number] => [100, 40])
  const stop = watchTerminalSize(
    {
      isDestroyed: false,
      controlState: RendererControlState.IDLE,
      terminalWidth: 80,
      terminalHeight: 24,
      resize: mock(() => {}),
    },
    { getWindowSize },
  )
  try {
    jest.advanceTimersByTime(1000)
    expect(getWindowSize).not.toHaveBeenCalled()
  } finally {
    stop()
    jest.useRealTimers()
  }
})
