import { expect, test } from "bun:test"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { runElectronFixture } from "../electron-run"

// The profile's session keeps Electron's own user agent. Sign-in pages such as Google's refuse an agent that claims
// to be Chrome while the Client Hints still name Chromium as the only brand, and take Electron's embedded-browser
// flow instead. This runs the real profile in the pinned Electron.
test("the browser profile keeps Electron's user agent", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "opencode-profile-ua-"))

  try {
    const result = JSON.parse(
      await runElectronFixture({
        fixture: path.join(import.meta.dir, "electron-profile-ua.fixture.ts"),
        env: { ELECTRON_PROFILE_UA_ROOT: root },
      }),
    )

    expect(result.agent).toBe(result.electron)
    expect(result.agent).toContain(" Electron/")
  } finally {
    await rm(root, { recursive: true, force: true }).catch(() => undefined)
  }
}, 60_000) // Starting Electron takes seconds on a loaded runner.
