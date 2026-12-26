import { describe, expect, test } from "bun:test"
import path from "node:path"
import { pagerCommand } from "../src/commands/handlers/session/list"

describe("session list pager", () => {
  test("uses the system more.com by absolute path on Windows", () => {
    const pager = pagerCommand("win32", "D:\\Win")
    expect(pager.command).toBe("D:\\Win\\System32\\more.com")
    expect(path.win32.isAbsolute(pager.command)).toBe(true)
    expect(pager.args).toEqual([])
  })

  test("falls back to C:\\Windows when SystemRoot is unset", () => {
    const pager = pagerCommand("win32", undefined)
    expect(pager.command).toBe("C:\\Windows\\System32\\more.com")
    expect(pager.args).toEqual([])
  })

  test("uses less on non-Windows platforms", () => {
    expect(pagerCommand("linux", undefined)).toEqual({ command: "less", args: ["-R", "-S"] })
  })
})
