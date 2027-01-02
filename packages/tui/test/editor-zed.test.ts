import { afterEach, expect, test } from "bun:test"
import path from "node:path"
import { resolveZedDbPath } from "../src/editor-zed"
import { tmpdir } from "./fixture/fixture"

const zedDb = process.env.OPENCODE_ZED_DB
const localAppData = process.env.LOCALAPPDATA

afterEach(() => {
  restore("OPENCODE_ZED_DB", zedDb)
  restore("LOCALAPPDATA", localAppData)
})

// Zed keeps its database under LOCALAPPDATA only on Windows.
test.skipIf(process.platform !== "win32")("finds the Zed database in LOCALAPPDATA", async () => {
  await using directory = await tmpdir()
  const database = path.join(directory.path, "Zed", "db", "0-stable", "db.sqlite")
  await Bun.write(database, "")
  delete process.env.OPENCODE_ZED_DB
  process.env.LOCALAPPDATA = directory.path

  expect(resolveZedDbPath()).toBe(database)
})

test("prefers OPENCODE_ZED_DB over the default locations", async () => {
  await using directory = await tmpdir()
  const database = path.join(directory.path, "custom.sqlite")
  await Bun.write(database, "")
  await Bun.write(path.join(directory.path, "Zed", "db", "0-stable", "db.sqlite"), "")
  process.env.OPENCODE_ZED_DB = database
  process.env.LOCALAPPDATA = directory.path

  expect(resolveZedDbPath()).toBe(database)
})

function restore(name: string, value: string | undefined) {
  if (value === undefined) {
    delete process.env[name]
    return
  }
  process.env[name] = value
}
