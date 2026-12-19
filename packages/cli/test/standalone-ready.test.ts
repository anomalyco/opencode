import { expect, test } from "bun:test"
import { mkdtemp } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { Effect } from "effect"
import { Standalone } from "../src/services/standalone"

test("standalone start fails instead of hanging when the server never reports readiness", async () => {
  const pidFile = path.join(await mkdtemp(path.join(tmpdir(), "opencode-standalone-")), "pid")
  const started = Date.now()
  const error = await Effect.runPromise(
    Effect.scoped(
      Standalone.start({
        command: [
          process.execPath,
          "-e",
          `require("fs").writeFileSync(${JSON.stringify(pidFile)}, String(process.pid)); setInterval(() => {}, 1000)`,
        ],
        readyTimeoutMs: 300,
      }),
    ).pipe(Effect.flip),
  )
  expect(String(error)).toContain("did not report readiness within 0.3s")
  expect(Date.now() - started).toBeLessThan(10_000)
  // the stalled child must not be left behind once the scope closes
  const pid = Number(await Bun.file(pidFile).text())
  expect(await exited(pid)).toBe(true)
})

async function exited(pid: number, attempts = 100): Promise<boolean> {
  for (let i = 0; i < attempts; i++) {
    try {
      process.kill(pid, 0)
    } catch {
      return true
    }
    await Bun.sleep(50)
  }
  return false
}
