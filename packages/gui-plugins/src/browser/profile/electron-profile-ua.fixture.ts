import electron from "electron"
import type { BuiltinMainStorage } from "@opencode/plugin/gui/builtin"
import type { Log } from "@opencode/plugin/gui/main"
import type { HandlePath } from "../disk"

// The Electron main process of `electron-profile-ua.test.ts`: the real browser profile, with storage, log and file
// verifier stubbed, so the test can read the user agent its session gives pages.
electron.app.setPath("userData", process.env.ELECTRON_PROFILE_UA_ROOT ?? electron.app.getPath("temp"))

void electron.app.whenReady().then(async () => {
  const { createBrowserProfile } = await import("./index")
  const values = new Map<string, unknown>()
  const lifetime = new AbortController()

  // SAFETY: the profile reads only `store` and its `value` and `set`, and writes through `write`; it asks the verifier
  // nothing while no page opens a preview.
  // oxlint-disable-next-line anti-slop/no-chained-type-assertions -- see SAFETY above
  const storage = {
    store: (key: string, options: { initial: unknown }) => ({
      get value() {
        return values.has(key) ? values.get(key) : options.initial
      },
      // oxlint-disable-next-line anti-slop/no-unknown-parameters -- see SAFETY above
      set: (next: unknown) => values.set(key, next),
    }),
  } as unknown as BuiltinMainStorage

  const profile = await createBrowserProfile({
    notificationTitle: (name) => name,
    signal: lifetime.signal,
    storage,
    // SAFETY: the profile logs only through `write`, which discards the message.
    // oxlint-disable-next-line anti-slop/no-chained-type-assertions -- see SAFETY above
    log: { write: () => undefined } as unknown as Log,
    changed: () => undefined,
    cookiesChanged: () => undefined,
    // SAFETY: no page opens a preview, so the profile never asks the verifier for a file.
    // oxlint-disable-next-line anti-slop/no-chained-type-assertions -- see SAFETY above
    verifier: (async () => {
      throw new Error("unused")
    }) as unknown as HandlePath,
  })

  process.stdout.write(
    `${JSON.stringify({ agent: profile.session.getUserAgent(), electron: electron.session.defaultSession.getUserAgent() })}\n`,
  )
  lifetime.abort()
  electron.app.quit()
})
