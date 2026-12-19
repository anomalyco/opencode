import { expect, test } from "bun:test"
import fs from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { Effect } from "effect"
import { Provider } from "@opencode/core/provider"

test("a failed package load does not poison later loads of the same entrypoint", async () => {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), "opencode-provider-retry-"))
  const entrypoint = path.join(directory, "package.ts")
  const specifier = `file://${entrypoint}`

  const first = await Effect.runPromise(Effect.result(Provider.loadPackage(specifier)))
  expect(first._tag).toBe("Failure")

  await fs.writeFile(entrypoint, `export const model = () => ({})\n`)
  const second = await Effect.runPromise(Provider.loadPackage(specifier))
  expect(second.model).toBeFunction()

  await fs.rm(directory, { recursive: true, force: true })
})
