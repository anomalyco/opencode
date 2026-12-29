import { describe, expect, test } from "bun:test"
import { homedir } from "node:os"
import path from "node:path"
import { absolutePath, toLocations } from "../../src/acp/tool"

describe("ACP tool locations", () => {
  test("expands leading tilde paths against home", () => {
    const home = process.platform === "win32" ? "C:\\Users\\Alice" : "/home/alice"
    const cwd = process.platform === "win32" ? "C:\\work" : "/work"
    expect(absolutePath("~", cwd, home)).toBe(home)
    expect(absolutePath("~/opencode-acp-tilde-probe.txt", cwd, home)).toBe(
      path.join(home, "opencode-acp-tilde-probe.txt"),
    )
    expect(absolutePath("~bob/probe.txt", cwd, home)).toBe(path.resolve(cwd, "~bob/probe.txt"))
    expect(absolutePath("~/probe.txt", cwd, "")).toBe(path.resolve(cwd, "~/probe.txt"))
  })

  test("reports ~/ write tool locations under the user home directory", () => {
    expect(toLocations("write", { path: "~/opencode-acp-tilde-probe.txt" }, "/workspace")).toEqual([
      { path: path.join(homedir(), "opencode-acp-tilde-probe.txt") },
    ])
  })
})
