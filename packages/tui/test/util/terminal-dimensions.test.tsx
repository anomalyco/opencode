/** @jsxImportSource @opentui/solid */
import { expect, test } from "bun:test"
import { testRender } from "@opentui/solid"
import { createSignal, Index } from "solid-js"
import { useTerminalDimensions } from "../../src/util/terminal-dimensions"

function Size(props: { label: number }) {
  const dimensions = useTerminalDimensions()
  return (
    <text>
      {props.label}:{dimensions().width}x{dimensions().height}
    </text>
  )
}

test("every caller shares one renderer resize listener and sees the new size", async () => {
  const [count, setCount] = createSignal(1)
  const app = await testRender(
    () => (
      <box>
        <Index each={Array.from({ length: count() }, (_, index) => index)}>{(label) => <Size label={label()} />}</Index>
      </box>
    ),
    { width: 40, height: 10 },
  )
  try {
    await app.renderOnce()
    const listeners = app.renderer.listenerCount("resize")
    setCount(4)
    await app.renderOnce()
    expect(app.captureCharFrame()).toContain("3:40x10")
    expect(app.renderer.listenerCount("resize")).toBe(listeners)

    app.resize(60, 12)
    await app.renderOnce()
    expect(app.captureCharFrame().match(/\d:60x12/g)).toHaveLength(4)
  } finally {
    app.renderer.destroy()
  }
})
