/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { onMount } from "solid-js"
import { ConfigProvider } from "../../../src/config"
import { Keymap } from "../../../src/context/keymap"
import { ThemeProvider } from "../../../src/context/theme"
import { DialogProvider, useDialog } from "../../../src/ui/dialog"
import { ToastProvider } from "../../../src/ui/toast"
import { emptyThemeSource } from "../../fixture/fixture"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"

test("push stacks dialogs and escape pops one level at a time", async () => {
  const closed: string[] = []
  let dialog!: ReturnType<typeof useDialog>

  function Probe() {
    dialog = useDialog()
    onMount(() => {
      dialog.push(() => <text>first dialog</text>, () => closed.push("first"), { size: "large" })
      dialog.push(() => <text>second dialog</text>, () => closed.push("second"), { size: "xlarge" })
    })
    return null
  }

  const app = await testRender(
    () => (
      <TestTuiContexts>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <Keymap.Provider>
            <ThemeProvider mode="dark" source={emptyThemeSource}>
              <ToastProvider>
                <DialogProvider>
                  <Probe />
                </DialogProvider>
              </ToastProvider>
            </ThemeProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 100, height: 30, kittyKeyboard: true },
  )
  app.renderer.start()

  try {
    await app.waitForFrame((frame) => frame.includes("second dialog"))
    expect(dialog.stack).toHaveLength(2)
    expect(dialog.size).toBe("xlarge")

    app.mockInput.pressEscape()
    await app.waitForFrame((frame) => frame.includes("first dialog") && !frame.includes("second dialog"))
    expect(closed).toEqual(["second"])
    // The size the first dialog had is restored when the pushed one closes.
    expect(dialog.size).toBe("large")

    app.mockInput.pressEscape()
    await app.waitForFrame((frame) => !frame.includes("first dialog"))
    expect(closed).toEqual(["second", "first"])
    expect(dialog.stack).toHaveLength(0)
  } finally {
    app.renderer.destroy()
  }
})
