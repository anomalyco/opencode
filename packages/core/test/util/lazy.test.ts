import { expect, test } from "bun:test"
import path from "node:path"
import { pathToFileURL } from "node:url"
import { lazy } from "@opencode/core/util/lazy"
import { tmpdir } from "../fixture/tmpdir"

test("retries a rejected import", async () => {
  await using directory = await tmpdir()
  const entrypoint = path.join(directory.path, "module.mjs")
  const load = lazy(() => import(pathToFileURL(entrypoint).href))

  const cause = await load().catch((error) => error)
  expect(cause).toBeInstanceOf(Error)

  await Bun.write(entrypoint, `export const value = "ready"\n`)
  expect((await load()).value).toBe("ready")
})

test("retries after a throw instead of destructuring undefined", () => {
  const cause = new Error("import failed")
  let attempts = 0
  const load = lazy(() => {
    attempts++
    if (attempts === 1) throw cause
    return { spawn: () => "ready" }
  })

  expect(load).toThrow(cause)
  const { spawn } = load()
  expect(spawn()).toBe("ready")
  expect(attempts).toBe(2)
})

test("shares concurrent successful imports", async () => {
  await using directory = await tmpdir()
  const entrypoint = path.join(directory.path, "module.mjs")
  await Bun.write(entrypoint, `export const value = "ready"\n`)
  let attempts = 0
  const load = lazy(() => {
    attempts++
    return import(pathToFileURL(entrypoint).href)
  })

  const [first, second] = await Promise.all([load(), load()])
  expect(first).toBe(second)
  expect(await load()).toBe(first)
  expect(attempts).toBe(1)
})
