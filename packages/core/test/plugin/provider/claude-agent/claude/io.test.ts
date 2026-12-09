import { afterEach, describe, expect, test } from "bun:test"
import { chmod, mkdir, writeFile } from "node:fs/promises"
import path from "node:path"
import { ClaudeIO } from "@opencode/core/plugin/provider/claude-agent/claude/io"
import { tmpdir } from "../../../../fixture/tmpdir"

// `which` only reports what it can execute, so every candidate directory holds a real file.
const binary = process.platform === "win32" ? "claude.exe" : "claude"

async function install(dir: string) {
  await mkdir(dir, { recursive: true })
  const file = path.join(dir, binary)
  await writeFile(file, "#!/bin/sh\nexit 0\n")
  await chmod(file, 0o755)
  return file
}

const overridden = process.env.OPENCODE_CLAUDE_PATH

afterEach(() => {
  if (overridden === undefined) delete process.env.OPENCODE_CLAUDE_PATH
  else process.env.OPENCODE_CLAUDE_PATH = overridden
})

describe("resolveClaudeExecutable", () => {
  test("OPENCODE_CLAUDE_PATH wins over PATH and ~/.local/bin", async () => {
    await using base = await tmpdir()
    const search = path.join(base.path, "search")
    const home = path.join(base.path, "home")
    await install(search)
    await install(path.join(home, ".local", "bin"))

    expect(ClaudeIO.resolveClaudeExecutable({ OPENCODE_CLAUDE_PATH: "/custom/claude", PATH: search }, home)).toBe(
      "/custom/claude",
    )
  })

  test("PATH wins over ~/.local/bin", async () => {
    await using base = await tmpdir()
    const search = path.join(base.path, "search")
    const home = path.join(base.path, "home")
    const onPath = await install(search)
    await install(path.join(home, ".local", "bin"))

    expect(ClaudeIO.resolveClaudeExecutable({ PATH: search }, home)).toBe(onPath)
  })

  test("~/.local/bin answers when PATH has no claude", async () => {
    await using base = await tmpdir()
    const search = path.join(base.path, "search")
    const home = path.join(base.path, "home")
    await mkdir(search)
    const local = await install(path.join(home, ".local", "bin"))

    expect(ClaudeIO.resolveClaudeExecutable({ PATH: search }, home)).toBe(local)
  })

  test("nothing resolves without a claude anywhere", async () => {
    await using base = await tmpdir()
    const search = path.join(base.path, "search")
    await mkdir(search)

    expect(ClaudeIO.resolveClaudeExecutable({ PATH: search }, path.join(base.path, "home"))).toBeUndefined()
  })

  test("real.which reads OPENCODE_CLAUDE_PATH", () => {
    process.env.OPENCODE_CLAUDE_PATH = "/custom/claude"
    expect(ClaudeIO.real.which()).toBe("/custom/claude")
  })
})
