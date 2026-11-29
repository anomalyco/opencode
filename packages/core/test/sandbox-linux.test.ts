import { expect, test } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { LinuxSandbox } from "../src/sandbox/linux"
import { SandboxPolicy } from "../src/sandbox/policy"
import { tmpdir } from "./fixture/tmpdir"
import { nativeSandbox, sandboxHost } from "./fixture/sandbox-host"

const native = test.skipIf(process.platform !== "linux" || !(await nativeSandbox()))

native.each([false, true])(
  "Bubblewrap isolates PID lookup and mounts procfs read-only with fullDiskRead=%s",
  async (fullDiskRead) => {
    await using temporary = await tmpdir()
    const host = await sandboxHost(temporary.path)
    const backend = await LinuxSandbox.backend()
    const policy = await backend.policy(host, { fullDiskRead })
    const run = async (script: string) => {
      const env = SandboxPolicy.environment(process.env, host.scratch)
      await using lease = await SandboxPolicy.acquire(await backend.launch(policy, "/bin/sh", ["-c", script], env))
      const launch = lease.command
      return Bun.spawnSync([launch.command, ...launch.args], { cwd: host.directory, env: launch.env, timeout: 10_000 })
    }
    expect((await run(`test ! -e /proc/${process.pid}/cmdline`)).exitCode).toBe(0)
    // A broad read can stack fresh procfs over a host mount. Resolve the
    // effective mount via the descriptor instead of counting hidden layers.
    for (const target of ["/proc", "/proc/sys", "/proc/sys/kernel/core_pattern"]) {
      const mounted = await run(`exec 8<'${target}'; cat /proc/self/fdinfo/8 /proc/self/mountinfo`)
      expect(mounted.exitCode).toBe(0)
      const info = mounted.stdout.toString()
      const id = /^mnt_id:\s*(\d+)$/m.exec(info)?.[1]
      expect(id).toBeDefined()
      const mount = info.split("\n").find((line) => line.startsWith(`${id} `))
      expect({ target, mount, readonly: mount?.split(" ")[5].split(",").includes("ro") }).toMatchObject({
        readonly: true,
      })
    }
  },
)

native("Bubblewrap cleans up synthetic workspace targets after exit and cancellation", async () => {
  await using temporary = await tmpdir()
  const host = await sandboxHost(temporary.path)
  const config = path.join(host.directory, "opencode.json")
  const agents = path.join(host.directory, ".agents")
  await fs.writeFile(config, "")
  await fs.mkdir(agents)
  const before = (await fs.readdir(host.directory)).sort()
  const backend = await LinuxSandbox.backend()
  const policy = await backend.policy(host, {})
  const env = SandboxPolicy.environment(process.env, host.scratch)
  const prepare = (script: string) => backend.launch(policy, "/bin/sh", ["-c", script], env)

  const planned = await prepare("exit 0")
  expect((await fs.readdir(host.directory)).sort()).toEqual(before)
  {
    await using lease = await SandboxPolicy.acquire(planned)
    const command = lease.command
    const result = Bun.spawnSync([command.command, ...command.args], {
      cwd: host.directory,
      env: command.env,
      timeout: 10_000,
    })
    expect({ exit: result.exitCode, stderr: result.stderr.toString() }).toEqual({ exit: 0, stderr: "" })
  }
  expect((await fs.readdir(host.directory)).sort()).toEqual(before)

  {
    await using lease = await SandboxPolicy.acquire(
      await prepare("if (printf bad > opencode.jsonc) 2>/dev/null; then exit 1; fi; printf ready; exec sleep 30"),
    )
    const command = lease.command
    const child = Bun.spawn([command.command, ...command.args], {
      cwd: host.directory,
      env: command.env,
      stdout: "pipe",
      stderr: "pipe",
      timeout: 10_000,
    })
    try {
      const reader = child.stdout.getReader()
      try {
        const { value } = await reader.read()
        expect(Buffer.from(value ?? []).toString()).toBe("ready")
      } finally {
        reader.releaseLock()
      }
      expect(await fs.readdir(host.directory)).toContain("opencode.jsonc")
    } finally {
      child.kill()
      await child.exited
    }
  }
  expect((await fs.readdir(host.directory)).sort()).toEqual(before)
  expect(await fs.readFile(config, "utf8")).toBe("")
  expect(await fs.readdir(agents)).toEqual([])
  expect(await fs.readdir(host.scratch)).toEqual([".runtime"])
})
