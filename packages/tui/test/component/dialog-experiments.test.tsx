/** @jsxImportSource @opentui/solid */
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { DialogExperiments } from "../../src/component/dialog-experiments"
import { ConfigProvider, type Info } from "../../src/config"
import { flagEnabled } from "../../src/config/flag"
import { Keymap } from "../../src/context/keymap"
import { TuiAppProvider } from "../../src/context/runtime"
import { ThemeProvider } from "../../src/context/theme"
import { DialogProvider } from "../../src/ui/dialog"
import { ToastProvider } from "../../src/ui/toast"
import { emptyThemeSource } from "../fixture/fixture"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"

// Each row is a rule: on in local and dev builds, then all_flags, the config, OPENCODE_FLAGS, a later entry winning.
test.each([
  ["local", {}, "", true],
  ["dev", {}, "todo", true],
  ["latest", {}, "", false],
  ["latest", { all_flags: true }, "", true],
  ["local", { all_flags: true, rich_media: false }, "", false],
  ["latest", { rich_media: true }, "-all", true],
  ["local", { rich_media: true }, " -rich_media ", false],
  ["latest", { rich_media: false }, "all", true],
  ["latest", { rich_media: true }, "rich_media,-rich_media", false],
  ["latest", {}, "all,-rich_media", false],
] as const)("rich media in a %s build, config %j, OPENCODE_FLAGS=%p: %p", async (channel, experimental, flags, on) => {
  const info: Info = { experimental }
  const service = { get: async () => info, update: async () => info }
  const previous = process.env.OPENCODE_FLAGS
  process.env.OPENCODE_FLAGS = flags
  const app = await testRender(
    () => (
      <TestTuiContexts>
        <TuiAppProvider value={{ name: "test", version: "test", channel }}>
          <ConfigProvider config={createTuiResolvedConfig(info)} service={service}>
            <ThemeProvider mode="dark" source={emptyThemeSource}>
              <Keymap.Provider>
                <ToastProvider>
                  <DialogProvider>
                    <DialogExperiments />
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
    expect(flagEnabled("rich_media", experimental, channel)).toBe(on)
    expect(app.captureCharFrame()).toMatch(on ? /Rich media +on *$/m : /Rich media +off *$/m)
  } finally {
    app.renderer.destroy()
    if (previous === undefined) delete process.env.OPENCODE_FLAGS
    else process.env.OPENCODE_FLAGS = previous
  }
})
