import { expect, test } from "bun:test"
import { ServerProcess } from "../src/server-process"

test("file watching is enabled by default", () => {
  expect(ServerProcess.filewatcherDisabled({})).toBe(false)
})

test.each([
  "OPENCODE_FILEWATCHER_DISABLE",
  "OPENCODE_DISABLE_FILEWATCHER",
  "OPENCODE_EXPERIMENTAL_DISABLE_FILEWATCHER",
])("%s disables file watching", (name) => {
  expect(ServerProcess.filewatcherDisabled({ [name]: "true" })).toBe(true)
})
