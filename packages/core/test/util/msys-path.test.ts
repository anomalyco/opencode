import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import { existsSync } from "fs"
import fs from "fs/promises"
import { msysPath } from "@opencode/core/util/msys-path"

const system = process.env.MSYSTEM

describe.skipIf(process.platform !== "win32" || !Bun.which("cygpath"))("util.msysPath", () => {
  beforeAll(() => {
    process.env.MSYSTEM = "MINGW64"
  })

  afterAll(() => {
    if (system === undefined) delete process.env.MSYSTEM
    else process.env.MSYSTEM = system
  })

  test("finds a file the shell created under /tmp", async () => {
    const mktemp = Bun.which("mktemp")
    if (!mktemp) throw new Error("mktemp is not on PATH")
    const file = Bun.spawnSync([mktemp, "/tmp/opencode-XXXXXX"]).stdout.toString().trim()
    expect(file).toStartWith("/tmp/opencode-")
    const mapped = msysPath(file)
    try {
      expect(existsSync(mapped)).toBe(true)
      expect(existsSync(msysPath(file.replace("/tmp/", "/tmp\\")))).toBe(true)
    } finally {
      await fs.rm(mapped, { force: true })
    }
    expect(msysPath("/tmp\\opencode-new.txt")).toBe(msysPath("/tmp") + "\\opencode-new.txt")
  })

  test("leaves paths the shell has no folder for", () => {
    for (const input of ["/opencode-missing/x", "//server/share/x", "C:/Users/x", "src/x.ts", "~/x", "/", "/.", "/../x"])
      expect(msysPath(input)).toBe(input)
  })

  test("changes nothing outside Git Bash and MSYS2", () => {
    delete process.env.MSYSTEM
    try {
      expect(msysPath("/tmp/x")).toBe("/tmp/x")
    } finally {
      process.env.MSYSTEM = "MINGW64"
    }
  })
})
