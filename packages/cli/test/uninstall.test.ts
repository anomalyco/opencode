import { expect, test } from "bun:test"
import { mkdir, mkdtemp, rm } from "node:fs/promises"
import os from "node:os"
import path from "node:path"
import { isolatedEnv } from "./fixture/environment"

test("removes the installer's PATH line and keeps lines with other directories", async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), "opencode-uninstall-"))
  try {
    const bin = path.join(root, ".opencode", "bin")
    const zshrc = path.join(root, ".zshrc")
    const own = `export PATH="$HOME/.opencode/bin:$HOME/go/bin:$PATH"`
    await mkdir(bin, { recursive: true })
    // The installer writes the opencode2 alias beside the binary.
    await Promise.all(["opencode", "opencode2"].map((name) => Bun.write(path.join(bin, name), "")))
    await Bun.write(zshrc, `${own}\nalias ll='ls -la'\n\n# opencode\nexport PATH=/home/me/.opencode/bin:$PATH\n`)

    const child = Bun.spawn([process.execPath, path.join(import.meta.dir, "fixture/uninstall.ts"), "--force"], {
      cwd: path.join(import.meta.dir, ".."),
      env: isolatedEnv(root, { SHELL: "/bin/zsh", ZDOTDIR: undefined }),
      stdout: "pipe",
      stderr: "pipe",
    })
    const [stderr, exitCode] = await Promise.all([new Response(child.stderr).text(), child.exited])
    expect(exitCode, stderr).toBe(0)
    expect(await Bun.file(zshrc).text()).toBe(`${own}\nalias ll='ls -la'\n\n`)
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})
