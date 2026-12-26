import { describe, expect, test } from "bun:test"
import path from "path"
import { ShellSelect } from "@opencode/core/shell/select"
import { FSUtil } from "@opencode/util/fs-util"
import { which } from "@opencode/core/util/which"
import fs from "node:fs/promises"
import { appExecutionAlias } from "./fixture/app-execution-alias"
import { tmpdir } from "./fixture/tmpdir"

const alias = appExecutionAlias()

const withShell = async (shell: string | undefined, fn: () => void | Promise<void>) => {
  const prev = process.env.SHELL
  if (shell === undefined) delete process.env.SHELL
  else process.env.SHELL = shell
  try {
    await fn()
  } finally {
    if (prev === undefined) delete process.env.SHELL
    else process.env.SHELL = prev
  }
}

describe("shell", () => {
  test("normalizes shell names", () => {
    expect(ShellSelect.name("/bin/bash")).toBe("bash")
    // A Windows machine's shell path reads the same on any server.
    expect(ShellSelect.name("C:/tools/NU.EXE")).toBe("nu")
    expect(ShellSelect.name("C:/tools/PWSH.EXE")).toBe("pwsh")
    expect(ShellSelect.name("C:\\Program Files\\PowerShell\\7\\pwsh.exe")).toBe("pwsh")
    expect(ShellSelect.name("powershell.exe")).toBe("powershell")
  })

  test("detects login shells", () => {
    expect(ShellSelect.login("/bin/bash")).toBe(true)
    expect(ShellSelect.login("C:/tools/pwsh.exe")).toBe(false)
  })

  test("falls back when configured shell cannot be resolved", async () => {
    await withShell(undefined, async () => {
      const configured = ShellSelect.resolve({ priority: "config" })
      const compatible = ShellSelect.resolve({ priority: "compat" })
      expect(ShellSelect.resolve({ priority: "config" }, "opencode-missing-shell")).toBe(configured)
      expect(ShellSelect.resolve({ priority: "compat" }, "opencode-missing-shell")).toBe(compatible)
    })
  })

  test("falls back for terminal-only shells when compatibility is required", () => {
    expect(ShellSelect.name(ShellSelect.resolve({ priority: "compat" }, "fish"))).not.toBe("fish")
    expect(ShellSelect.name(ShellSelect.resolve({ priority: "compat" }, "nu"))).not.toBe("nu")
  })

  test("builds command args per shell family", () => {
    expect(ShellSelect.args("/bin/sh", "echo hi")).toEqual(["-c", "echo hi"])
    expect(ShellSelect.args("/usr/bin/fish", "echo hi")).toEqual(["-c", "echo hi"])
    expect(ShellSelect.args("/bin/zsh", "echo hi")).toEqual(["+o", "nomatch", "-c", "echo hi"])
    expect(ShellSelect.args("/bin/bash", "echo hi")).toEqual(["-c", "echo hi"])
    expect(ShellSelect.args("pwsh", "Write-Output hi")).toEqual([
      "-NoLogo",
      "-NoProfile",
      "-NonInteractive",
      "-Command",
      "Write-Output hi",
    ])
    for (const shell of ["powershell", "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"]) {
      const result = ShellSelect.args(shell, "Write-Output hi")
      expect(result.slice(0, 4)).toEqual(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
      expect(result[4].startsWith("Write-Output hi\n")).toBe(true)
      expect(result[4]).toContain("exit $LASTEXITCODE")
    }
  })

  const ps51 = process.platform === "win32" ? which("powershell") : undefined
  const ps51Exit = (command: string) => {
    if (!ps51) throw new Error("powershell not found")
    return Bun.spawnSync([ps51, ...ShellSelect.args(ps51, command)]).exitCode
  }
  test.skipIf(!ps51)("keeps native exit codes under Windows PowerShell", () => {
    expect(ps51Exit('cmd /c "echo x 1>&2 & exit 0"')).toBe(0)
    expect(ps51Exit('cmd /c "echo x 1>&2 & exit 0" 2>&1')).toBe(0)
    expect(ps51Exit('cmd /c "echo x 1>&2 & exit 0" 2>&1 | Out-Null')).toBe(0)
    expect(ps51Exit('cmd /c "exit 3"')).toBe(3)
    expect(ps51Exit('cmd /c "echo x 1>&2 & exit 3" 2>&1')).toBe(3)
    expect(ps51Exit("exit 7")).toBe(7)
    expect(ps51Exit("Write-Output hi")).toBe(0)
    expect(ps51Exit("Get-Item C:\\opencode-does-not-exist")).toBe(1)
  })

  const zsh = which("zsh")
  test.skipIf(!zsh || process.platform === "win32")("passes an unmatched zsh glob through to the command", () => {
    if (!zsh) return
    const result = Bun.spawnSync([zsh, ...ShellSelect.args(zsh, "echo opencode-missing-*.nope; echo after")])
    expect(result.stdout.toString()).toBe("opencode-missing-*.nope\nafter\n")
    expect(result.exitCode).toBe(0)
  })

  if (process.platform !== "win32") {
    test("resolves the environment shell without retaining a removed executable", async () => {
      await withShell(undefined, async () => {
        await using directory = await tmpdir()
        const fallback = ShellSelect.environment()
        const shell = path.join(directory.path, "preferred-shell")
        await fs.symlink("/bin/sh", shell)
        process.env.SHELL = shell
        expect(ShellSelect.environment()).toBe(shell)
        expect(ShellSelect.resolve({ priority: "config" })).toBe(shell)
        await fs.unlink(shell)
        expect(ShellSelect.environment()).toBe(fallback)
      })
    })
  }

  if (process.platform === "win32") {
    test("rejects blacklisted shells case-insensitively", async () => {
      await withShell("NU.EXE", async () => {
        expect(ShellSelect.name(ShellSelect.resolve({ priority: "compat" }))).not.toBe("nu")
      })
    })

    test("normalizes Git Bash shell paths from env", async () => {
      const shell = "/cygdrive/c/Program Files/Git/bin/bash.exe"
      await withShell(shell, async () => {
        expect(ShellSelect.resolve({ priority: "config" })).toBe(FSUtil.windowsPath(shell))
      })
    })

    test("resolves /usr/bin/bash from env to Git Bash", async () => {
      const bash = ShellSelect.gitbash()
      if (!bash) return
      await withShell("/usr/bin/bash", async () => {
        expect(ShellSelect.resolve({ priority: "compat" })).toBe(bash)
        expect(ShellSelect.resolve({ priority: "config" })).toBe(bash)
      })
    })

    test("resolves bare bash to Git Bash before PATH", async () => {
      const bash = ShellSelect.gitbash()
      if (!bash) return
      expect(ShellSelect.resolve({ priority: "compat" }, "bash")).toBe(bash)
      expect(ShellSelect.resolve({ priority: "config" }, "bash")).toBe(bash)
      await withShell("bash", async () => {
        expect(ShellSelect.resolve({ priority: "compat" })).toBe(bash)
        expect(ShellSelect.resolve({ priority: "config" })).toBe(bash)
      })
    })

    test("resolves bare PowerShell shells", async () => {
      const shell = which("pwsh") || which("powershell")
      if (!shell) return
      await withShell(path.win32.basename(shell), async () => {
        expect(ShellSelect.resolve({ priority: "config" })).toBe(shell)
      })
    })

    // Store installs of PowerShell 7 are app execution aliases; stat throws EACCES for them. Skipped where no
    // Microsoft Store app is installed for the user; see the fixture.
    test.skipIf(!alias)("resolves a configured app execution alias", () => {
      expect(ShellSelect.resolve({ priority: "config" }, alias!.file)).toBe(alias!.file)
    })
  }
})
