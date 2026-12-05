import { expect, test } from "bun:test"
import { Effect } from "effect"
import { Standalone } from "../src/services/standalone"

test("standalone start fails instead of hanging when the server never reports readiness", async () => {
  const started = Date.now()
  const error = await Effect.runPromise(
    Effect.scoped(
      Standalone.start({ command: [process.execPath, "-e", "setTimeout(() => {}, 60_000)"], readyTimeoutMs: 300 }),
    ).pipe(Effect.flip),
  )
  expect(String(error)).toContain("did not report readiness within 0.3s")
  expect(Date.now() - started).toBeLessThan(10_000)
})
