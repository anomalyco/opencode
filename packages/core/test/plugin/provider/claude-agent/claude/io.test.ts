import { expect, test } from "bun:test"
import { mkdir, writeFile } from "node:fs/promises"
import path from "node:path"
import { tmpdir } from "../../../../fixture/tmpdir"

test("finds the native Claude installation after the override and PATH", async () => {
  await using home = await tmpdir()
  const bin = path.join(home.path, ".local", "bin")
  const name = process.platform === "win32" ? "claude.exe" : "claude"
  const native = path.join(bin, name)
  const onPath = path.join(home.path, name)
  await mkdir(bin, { recursive: true })

  // Bun caches os.homedir(), so start the resolver with the fixture home.
  function lookup(override?: string) {
    const result = Bun.spawnSync({
      cmd: [
        process.execPath,
        "-e",
        'import { ClaudeIO } from "@opencode/core/plugin/provider/claude-agent/claude/io"; console.log(ClaudeIO.real.which() ?? "")',
      ],
      env: {
        ...process.env,
        HOME: home.path,
        USERPROFILE: home.path,
        PATH: home.path,
        PATHEXT: ".exe",
        OPENCODE_CLAUDE_PATH: override,
      },
    })
    expect(result.stderr.toString()).toBe("")
    expect(result.exitCode).toBe(0)
    return result.stdout.toString().trim()
  }

  expect(lookup()).toBe("")
  await writeFile(native, "", { mode: 0o755 })
  expect(lookup()).toBe(native)
  await writeFile(onPath, "", { mode: 0o755 })
  expect(lookup()).toBe(onPath)
  expect(lookup(native)).toBe(native)
})
