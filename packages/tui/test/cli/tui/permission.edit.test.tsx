/** @jsxImportSource @opentui/solid */
import type { PermissionRequest } from "@opencode/client"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { ConfigProvider } from "../../../src/config"
import { ClientProvider } from "../../../src/context/client"
import { DataProvider } from "../../../src/context/data"
import { Keymap } from "../../../src/context/keymap"
import { InteractivityProvider } from "../../../src/context/interactivity"
import { LocationProvider } from "../../../src/context/location"
import { ThemeProvider } from "../../../src/context/theme"
import { PermissionPrompt } from "../../../src/routes/session/permission"
import { ToastProvider } from "../../../src/ui/toast"
import { emptyThemeSource, tmpdir } from "../../fixture/fixture"
import { createApi, createEventStream, createFetch } from "../../fixture/tui-client"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"

const file = (name: string, patch: string) => ({ file: name, patch, additions: 1, deletions: 1, status: "modified" })

test("multi-file edit prompt shows every file's diff under its path", async () => {
  await using tmp = await tmpdir()
  const request = {
    id: "per_edit",
    sessionID: "ses_edit",
    action: "edit",
    resources: ["src/a.ts", "src/b.ts"],
    metadata: {
      files: [
        file("src/a.ts", "@@ -1 +1 @@\n-one\n+FIRST_DIFF\n"),
        file("src/b.ts", "@@ -1 +1 @@\n-two\n+SECOND_DIFF\n"),
      ],
    },
  } satisfies PermissionRequest
  const transport = createFetch(() => undefined, createEventStream())
  const app = await testRender(
    () => (
      <TestTuiContexts directory={tmp.path} paths={{ home: tmp.path, state: tmp.path, worktree: tmp.path }}>
        <ConfigProvider config={createTuiResolvedConfig({ animations: false })}>
          <Keymap.Provider>
            <ClientProvider api={createApi(transport.fetch)}>
              <DataProvider directory={tmp.path}>
                <LocationProvider>
                  <ThemeProvider mode="dark" source={emptyThemeSource}>
                    <ToastProvider>
                      <InteractivityProvider enabled>
                        <PermissionPrompt request={request} />
                      </InteractivityProvider>
                    </ToastProvider>
                  </ThemeProvider>
                </LocationProvider>
              </DataProvider>
            </ClientProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 100, height: 40, kittyKeyboard: true },
  )
  try {
    app.renderer.start()
    await app.renderOnce()
    await app.renderOnce()
    const frame = app.captureCharFrame()
    for (const text of ["Edit 2 files", "src/a.ts", "FIRST_DIFF", "src/b.ts", "SECOND_DIFF"])
      expect(frame).toContain(text)
  } finally {
    app.renderer.destroy()
  }
})
