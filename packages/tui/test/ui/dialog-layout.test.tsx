/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { onMount } from "solid-js"
import { ConfigProvider } from "../../src/config"
import { Keymap } from "../../src/context/keymap"
import { ThemeProvider } from "../../src/context/theme"
import {
  DialogBleed,
  DialogHeader,
  DialogLayout,
  DialogProvider,
  useDialog,
  type DialogContext,
} from "../../src/ui/dialog"
import { ToastProvider } from "../../src/ui/toast"
import { emptyThemeSource, tmpdir } from "../fixture/fixture"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"

test.each([
  [undefined, 1],
  [0, 0],
  [2, 2],
])("footerGap %p leaves %p blank rows between the body and the footer", async (footerGap, blank) => {
  await using temporary = await tmpdir()
  const app = await testRender(
    () => (
      <TestTuiContexts directory={temporary.path} paths={{ state: temporary.path }}>
        <ConfigProvider config={createTuiResolvedConfig({ experimental: { "new-designs": true } })}>
          <ThemeProvider mode="dark" source={emptyThemeSource}>
            <Keymap.Provider>
              <ToastProvider>
                <DialogProvider>
                  <DialogLayout
                    header={<DialogHeader title="Title" />}
                    footer={{ actions: { primary: [{ title: "copy", key: "c" }] } }}
                    footerGap={footerGap}
                  >
                    <DialogBleed>
                      <text>BODY</text>
                    </DialogBleed>
                  </DialogLayout>
                </DialogProvider>
              </ToastProvider>
            </Keymap.Provider>
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 60, height: 16 },
  )
  try {
    app.renderer.start()
    await app.waitForFrame((frame) => frame.includes("BODY") && frame.includes("copy c"))
    const lines = app.captureCharFrame().split("\n")
    const body = lines.findIndex((line) => line.includes("BODY"))
    const footer = lines.findIndex((line) => line.includes("copy c"))
    // The footer band has one row of top padding.
    expect(footer - body - 2).toBe(blank)
  } finally {
    app.renderer.destroy()
  }
})

test("tightens a dialog that sets fit after replacing one of the same height", async () => {
  await using temporary = await tmpdir()
  const state: { dialog?: DialogContext } = {}
  function Probe() {
    state.dialog = useDialog()
    return null
  }
  function Tall(props: { label: string; fit?: boolean }) {
    const dialog = useDialog()
    onMount(() => {
      if (props.fit) dialog.setFit(true)
    })
    return (
      <box height={20}>
        <text>{props.label}</text>
      </box>
    )
  }
  const app = await testRender(
    () => (
      <TestTuiContexts directory={temporary.path} paths={{ state: temporary.path }}>
        <ConfigProvider config={createTuiResolvedConfig()}>
          <ThemeProvider mode="dark" source={emptyThemeSource}>
            <Keymap.Provider>
              <ToastProvider>
                <DialogProvider>
                  <Probe />
                </DialogProvider>
              </ToastProvider>
            </Keymap.Provider>
          </ThemeProvider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 60, height: 12 },
  )
  try {
    app.renderer.start()
    await app.waitFor(() => state.dialog !== undefined)
    state.dialog?.replace(() => <Tall label="FIRST" />)
    await app.waitForFrame((frame) => frame.includes("FIRST"))
    await app.waitForVisualIdle()

    // The content box keeps its height, so the swap alone emits no size change.
    state.dialog?.replace(() => <Tall label="SECOND" fit />)
    await app.waitForFrame((frame) => frame.includes("SECOND"))
    await app.waitForVisualIdle()
    const lines = app.captureCharFrame().split("\n")
    // Tight spacing drops the top padding row, so the content starts on the first row.
    expect(lines.findIndex((line) => line.includes("SECOND"))).toBe(0)
  } finally {
    app.renderer.destroy()
  }
})
