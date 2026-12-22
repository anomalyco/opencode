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
  ShellSelect.resolve.reset()
  try {
    await fn()
  } finally {
    if (prev === undefined) delete process.env.SHELL
    else process.env.SHELL = prev
    ShellSelect.resolve.reset()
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
    for (const shell of ["pwsh", "powershell", "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"])
      expect(ShellSelect.args(shell, "Write-Output hi")).toEqual([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Write-Output hi",
      ])
  })

  // On Windows, `which("bash")` can find WSL's launcher, which doesn't forward the environment.
  const bash = process.platform === "win32" ? ShellSelect.gitbash() : which("bash")
  test.skipIf(!bash)("passes Git Bash commands through the environment", () => {
    if (!bash) return
    // Off Windows, a Windows path stands for a remote host's shell, judged by its path alone.
    const gitbash = process.platform === "win32" ? bash : "C:\\Program Files\\Git\\bin\\bash.exe"
    const command = `echo ${"x".repeat(9000)} | wc -c\nprintf '%s' "${"$"}{OPENCODE_SHELL_COMMAND-unset}"`
    expect(ShellSelect.commandEnv("C:\\Windows\\System32\\bash.exe", command)).toEqual({})
    expect(ShellSelect.commandEnv("/bin/bash", command)).toEqual({})
    const args = ShellSelect.args(gitbash, command)
    // A `"` on the Windows command line is mis-split under MSYS=noglob and drops the command.
    expect(args.join(" ")).not.toContain('"')
    const result = Bun.spawnSync([bash, ...args], {
      env: { ...process.env, ...ShellSelect.commandEnv(gitbash, command) },
    })
    expect(result.stdout.toString().trim().split(/\s+/)).toEqual(["9001", "unset"])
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
