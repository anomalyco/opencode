/** @jsxImportSource @opentui/solid */
import { InputRenderable } from "@opentui/core"
import { testRender } from "@opentui/solid"
import { onCleanup } from "solid-js"
import { expect, test } from "bun:test"
import { DialogExperiments } from "../../src/component/dialog-experiments"
import { ConfigProvider, type Info } from "../../src/config"
import { flagEnabled } from "../../src/config/flag"
import { Keymap } from "../../src/context/keymap"
import { TuiAppProvider } from "../../src/context/runtime"
import { ThemeProvider } from "../../src/context/theme"
import { DialogProvider } from "../../src/ui/dialog"
import { Toast, ToastProvider } from "../../src/ui/toast"
import { emptyThemeSource } from "../fixture/fixture"
import { TestTuiContexts } from "../fixture/tui-environment"
import { createTuiResolvedConfig } from "../fixture/tui-runtime"

// Each row is a rule: on in local and dev builds, then all_flags, the config, OPENCODE_FLAGS, a later entry winning.
// Toggling writes the opposite of the shown value, unless OPENCODE_FLAGS decides it, which no setting overrides.
test.each([
  ["local", {}, "", true, false],
  ["dev", {}, "todo", true, false],
  ["latest", {}, "", false, false],
  ["latest", { all_flags: true }, "", true, false],
  ["local", { all_flags: true, rich_media: false }, "", false, false],
  ["latest", { rich_media: true }, "-all", true, false],
  ["local", { rich_media: true }, " -rich_media ", false, true],
  ["latest", { rich_media: false }, "all", true, true],
  ["latest", { rich_media: true }, "rich_media,-rich_media", false, true],
  ["latest", {}, "all,-rich_media", false, true],
] as const)(
  "rich media in a %s build, config %j, OPENCODE_FLAGS=%p: %p",
  async (channel, experimental, flags, on, env) => {
    const info: Info = { experimental: { ...experimental } }
    const service = {
      get: async () => info,
      update: async (update: (draft: Info) => void) => {
        update(info)
        return info
      },
    }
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
                      <Modal />
                    </DialogProvider>
                    <Toast />
                  </ToastProvider>
                </Keymap.Provider>
              </ThemeProvider>
            </ConfigProvider>
          </TuiAppProvider>
        </TestTuiContexts>
      ),
      { width: 100, height: 24, kittyKeyboard: true },
    )
    try {
      await app.renderOnce()
      expect(flagEnabled("rich_media", experimental, channel)).toBe(on)
      expect(app.captureCharFrame()).toMatch(on ? /Rich media +on *$/m : /Rich media +off *$/m)

      // The filter takes focus on a timer, and leaves the entry as the one selected.
      await app.waitFor(() => app.renderer.currentFocusedRenderable instanceof InputRenderable)
      await app.mockInput.typeText("Rich media")
      await app.waitForFrame((frame) => !frame.includes("TUI tools"))
      app.mockInput.pressArrow("right")
      await app.waitForFrame((frame) =>
        env
          ? frame.includes("OPENCODE_FLAGS sets Rich media")
          : (on ? /Rich media +off *$/m : /Rich media +on *$/m).test(frame),
      )
      expect(info.experimental?.rich_media).toBe(env ? (experimental as Info["experimental"])?.rich_media : !on)
    } finally {
      app.renderer.destroy()
      if (previous === undefined) delete process.env.OPENCODE_FLAGS
      else process.env.OPENCODE_FLAGS = previous
    }
  },
)

// The dialog's keys apply in the keymap's modal mode, which an open dialog pushes.
function Modal() {
  onCleanup(Keymap.use().mode.push("modal"))
  return <DialogExperiments />
}
