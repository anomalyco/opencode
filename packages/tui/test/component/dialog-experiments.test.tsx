/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { onMount } from "solid-js"
import { DialogExperiments } from "../../src/component/dialog-experiments"
import { ConfigProvider, useRichMedia, type Interface } from "../../src/config"
import { Keymap } from "../../src/context/keymap"
import { TuiAppProvider } from "../../src/context/runtime"
import { ThemeProvider } from "../../src/context/theme"
import { DialogProvider, useDialog } from "../../src/ui/dialog"
import { ToastProvider } from "../../src/ui/toast"
import { emptyThemeSource } from "../fixture/fixture"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"

// The flag is on by default in local and dev builds, so the Experiments dialog shows its resolved value too.
test.each([
  ["local", {}, true],
  ["latest", {}, false],
  ["latest", { experimental: { rich_media: true } }, true],
] as const)("rich media in a %s build with config %j is %p", async (channel, info, expected) => {
  const service: Interface = { get: async () => info, update: async () => info }
  let richMedia: (() => boolean) | undefined
  const app = await testRender(
    () => (
      <TestTuiContexts>
        <TuiAppProvider value={{ name: "test", version: "test", channel }}>
          <ConfigProvider config={createTuiResolvedConfig(info)} service={service}>
            <ThemeProvider mode="dark" source={emptyThemeSource}>
              <Keymap.Provider>
                <ToastProvider>
                  <DialogProvider>
                    {(() => {
                      richMedia = useRichMedia()
                      const dialog = useDialog()
                      onMount(() => dialog.replace(() => <DialogExperiments />))
                      return null
                    })()}
                  </DialogProvider>
                </ToastProvider>
              </Keymap.Provider>
            </ThemeProvider>
          </ConfigProvider>
        </TuiAppProvider>
      </TestTuiContexts>
    ),
    { width: 100, height: 24 },
  )
  try {
    await app.renderOnce()
    expect(richMedia?.()).toBe(expected)
    expect(app.captureCharFrame()).toMatch(expected ? /Rich media +on *$/m : /Rich media +off *$/m)
  } finally {
    app.renderer.destroy()
  }
})
