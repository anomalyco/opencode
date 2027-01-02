import { expect, test } from "bun:test"
import fs from "fs/promises"
import os from "os"
import path from "path"

test("keeps running without file logging when the log cannot be opened", async () => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-observability-test-"))
  await using _ = {
    async [Symbol.asyncDispose]() {
      await fs.rm(dir, { recursive: true, force: true })
    },
  }
  // A directory at the log path fails to open on every platform, even as root.
  await fs.mkdir(path.join(dir, "data", "opencode", "log", "opencode-local.log"), { recursive: true })
  const child = Bun.spawn(
    [
      process.execPath,
      "--eval",
      `
        import { Effect } from "effect"
        import { Observability } from "@opencode/util/observability"
        await Effect.logInfo("still logged").pipe(
          Effect.andThen(Effect.sync(() => process.stdout.write("ran"))),
          Effect.provide(Observability.layer({})),
          Effect.scoped,
          Effect.runPromise,
        )
      `,
    ],
    {
      cwd: path.join(import.meta.dir, ".."),
      env: {
        ...process.env,
        OPENCODE_PRINT_LOGS: "1",
        XDG_CACHE_HOME: path.join(dir, "cache"),
        XDG_CONFIG_HOME: path.join(dir, "config"),
        XDG_DATA_HOME: path.join(dir, "data"),
        XDG_STATE_HOME: path.join(dir, "state"),
      },
      stdout: "pipe",
      stderr: "pipe",
    },
  )
  const [exitCode, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ])

  expect({ exitCode, stdout }).toEqual({ exitCode: 0, stdout: "ran" })
  expect(stderr.match(/file logging is disabled/g)).toHaveLength(1)
  expect(stderr).toContain('message="still logged"')
})
