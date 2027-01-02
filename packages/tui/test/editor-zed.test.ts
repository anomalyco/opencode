import { afterEach, expect, test } from "bun:test"
import { mkdir, writeFile } from "node:fs/promises"
import path from "node:path"
import { resolveZedDbPath } from "../src/editor-zed"
import { tmpdir } from "./fixture/fixture"

const originalOverride = process.env.OPENCODE_ZED_DB
const originalLocalAppData = process.env.LOCALAPPDATA

function restoreEnv(name: string, value: string | undefined) {
  if (value === undefined) {
    delete process.env[name]
    return
  }
  process.env[name] = value
}

afterEach(() => {
  restoreEnv("OPENCODE_ZED_DB", originalOverride)
  restoreEnv("LOCALAPPDATA", originalLocalAppData)
})

test.skipIf(process.platform !== "win32")(
  "resolves Zed database from LOCALAPPDATA on Windows when OPENCODE_ZED_DB is unset",
  async () => {
    await using tmp = await tmpdir()
    const dbPath = path.join(tmp.path, "Zed", "db", "0-stable", "db.sqlite")
    await mkdir(path.dirname(dbPath), { recursive: true })
    await writeFile(dbPath, "")
    delete process.env.OPENCODE_ZED_DB
    process.env.LOCALAPPDATA = tmp.path

    expect(resolveZedDbPath()).toBe(dbPath)
  },
)

test.skipIf(process.platform !== "win32")("prefers OPENCODE_ZED_DB over LOCALAPPDATA on Windows", async () => {
  await using tmp = await tmpdir()
  const overridePath = path.join(tmp.path, "override.sqlite")
  const localDbPath = path.join(tmp.path, "Zed", "db", "0-stable", "db.sqlite")
  await mkdir(path.dirname(localDbPath), { recursive: true })
  await writeFile(overridePath, "")
  await writeFile(localDbPath, "")
  process.env.OPENCODE_ZED_DB = overridePath
  process.env.LOCALAPPDATA = tmp.path

  expect(resolveZedDbPath()).toBe(overridePath)
})

test.skipIf(process.platform === "win32")("ignores LOCALAPPDATA outside Windows", async () => {
  await using tmp = await tmpdir()
  const localDbPath = path.join(tmp.path, "Zed", "db", "0-stable", "db.sqlite")
  await mkdir(path.dirname(localDbPath), { recursive: true })
  await writeFile(localDbPath, "")
  delete process.env.OPENCODE_ZED_DB
  process.env.LOCALAPPDATA = tmp.path

  expect(resolveZedDbPath()).not.toBe(localDbPath)
})
