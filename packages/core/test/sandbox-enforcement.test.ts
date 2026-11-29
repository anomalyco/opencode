import { expect, test } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { SandboxPolicy } from "../src/sandbox/policy"
import { tmpdir } from "./fixture/tmpdir"
import { nativeSandbox, sandboxHost } from "./fixture/sandbox-host"

const backend = await nativeSandbox()
const native = test.skipIf(!backend)

native("protects built-in skill sources and config files on writable project ancestors", async () => {
  await using temporary = await tmpdir()
  const host = await sandboxHost(temporary.path)
  const ancestor = path.join(host.directory, "parent")
  const project = path.join(ancestor, "project")
  await fs.mkdir(project, { recursive: true })
  const existing = path.join(ancestor, "opencode.json")
  const absent = path.join(ancestor, "opencode.jsonc")
  await fs.writeFile(existing, "{}\n")
  const policy = await backend!.policy({ ...host, directory: project }, { writableRoots: [host.directory] })
  for (const directory of [host.directory, ancestor, project]) {
    for (const name of [".opencode", ".agents", ".claude", "opencode.json", "opencode.jsonc"]) {
      expect(policy.protectedPaths).toContain(path.join(directory, name))
    }
  }
  {
    await using lease = await SandboxPolicy.acquire(
      await backend!.launch(
        policy,
        "/bin/sh",
        ["-c", 'for file do (printf fixture > "$file") 2>/dev/null && exit 1; done; exit 0', "check", existing, absent],
        SandboxPolicy.environment(process.env, host.scratch),
      ),
    )
    const launch = lease.command
    const result = Bun.spawnSync([launch.command, ...launch.args], { cwd: project, env: launch.env, timeout: 10_000 })
    expect({ exit: result.exitCode, stderr: result.stderr.toString() }).toEqual({ exit: 0, stderr: "" })
  }
  expect(await fs.readFile(existing, "utf8")).toBe("{}\n")
  await expect(fs.stat(absent)).rejects.toMatchObject({ code: "ENOENT" })
})

native.each([false, true])(
  "The sandbox enforces file and process policy with fullDiskRead=%s",
  async (fullDiskRead) => {
    await using temporary = await tmpdir()
    const root = temporary.path
    const host = await sandboxHost(root)
    const nested = path.join(host.directory, "nested")
    await fs.mkdir(path.join(nested, ".git"), { recursive: true })
    await fs.writeFile(path.join(nested, ".git", "config"), "git-canary")
    await fs.writeFile(path.join(host.directory, "opencode.json"), "{}")
    const skills = path.join(host.directory, ".claude", "skills")
    await fs.mkdir(skills, { recursive: true })
    const skill = path.join(skills, "review.md")
    await fs.writeFile(skill, "skill-canary")
    await fs.writeFile(path.join(host.config, "private"), "config-canary")
    const submodule = path.join(host.directory, "submodule")
    const extra = path.join(root, "extra")
    await fs.mkdir(submodule)
    await fs.mkdir(path.join(extra, ".git"), { recursive: true })
    const submoduleGit = path.join(submodule, ".git")
    const backing = path.join(host.directory, "worktree-metadata")
    await fs.mkdir(backing)
    const index = path.join(backing, "index")
    await fs.writeFile(index, "original-index")
    await fs.writeFile(submoduleGit, "gitdir: ../worktree-metadata")
    const readOnly = path.join(host.directory, "read-only")
    await fs.mkdir(readOnly)
    await fs.writeFile(path.join(readOnly, "file"), "read-only-canary")
    const database = path.join(host.directory, "state.db")
    await fs.writeFile(database, "database-canary")
    await fs.writeFile(database + "-wal", "wal-canary")
    const outside = path.join(root, "outside")
    await fs.writeFile(outside, "outside-canary")
    const policy = await backend!.policy(
      host,
      { fullDiskRead, readableRoots: [readOnly], writableRoots: [nested, submodule] },
      database,
    )
    const run = async (script: string, input = policy, env = process.env) => {
      await using lease = await SandboxPolicy.acquire(
        await backend!.launch(input, "/bin/sh", ["-c", script], SandboxPolicy.environment(env, host.scratch), nested),
      )
      const launch = lease.command
      return Bun.spawnSync([launch.command, ...launch.args], { cwd: nested, env: launch.env, timeout: 10_000 })
    }
    const positive = await run("printf local > result; cat result")
    expect(positive.stderr.toString()).toBe("")
    expect(positive.exitCode).toBe(0)
    expect(positive.stdout.toString()).toBe("local")
    expect(await fs.readFile(path.join(nested, "result"), "utf8")).toBe("local")
    expect((await run(`cat '${outside}'`)).exitCode === 0).toBe(fullDiskRead)
    expect((await run(`echo blocked > '${outside}'`)).exitCode).not.toBe(0)
    expect(await fs.readFile(outside, "utf8")).toBe("outside-canary")
    expect((await run(`cat '${host.config}/private'`)).exitCode).not.toBe(0)
    expect((await run("echo blocked > .git/config")).exitCode).not.toBe(0)
    expect((await run(`echo blocked > '${submoduleGit}'`)).exitCode).not.toBe(0)
    expect((await run(`echo blocked > '${index}'`)).exitCode).not.toBe(0)
    expect(await fs.readFile(index, "utf8")).toBe("original-index")
    expect((await run("echo allowed > .gitignore")).exitCode).toBe(0)
    expect((await run(`echo blocked > '${host.directory}/opencode.json'`)).exitCode).not.toBe(0)
    expect((await run(`cat '${skill}'`)).stdout.toString()).toBe("skill-canary")
    expect((await run(`printf denied > '${skill}'`)).exitCode).not.toBe(0)
    expect((await run(`printf denied > '${skills}/new.md'`)).exitCode).not.toBe(0)
    expect(await fs.readFile(skill, "utf8")).toBe("skill-canary")

    expect((await run(`cat '${readOnly}/file'`)).stdout.toString()).toBe("read-only-canary")
    expect((await run(`printf denied > '${readOnly}/file'`)).exitCode).not.toBe(0)
    for (const [file, canary] of [
      [database, "database-canary"],
      [database + "-wal", "wal-canary"],
    ]) {
      // A privileged process may read the empty mask, but never the host data.
      expect((await run(`cat '${file}'`)).stdout.byteLength).toBe(0)
      expect((await run(`printf denied > '${file}'`)).exitCode).not.toBe(0)
      expect(await fs.readFile(file, "utf8")).toBe(canary)
    }
    expect((await run('printf scratch > "$TMPDIR/probe"')).exitCode).toBe(0)
    const scratchGit = await run(
      'GIT_CONFIG_SYSTEM=/dev/null GIT_CONFIG_GLOBAL=/dev/null git -c init.templateDir= -c init.defaultBranch=main init --quiet "$TMPDIR"',
    )
    expect({ exit: scratchGit.exitCode, stderr: scratchGit.stderr.toString() }).toEqual({ exit: 0, stderr: "" })
    expect(await fs.readFile(path.join(host.scratch, ".git", "HEAD"), "utf8")).toBe("ref: refs/heads/main\n")

    const gitWrites = await backend!.policy(host, { fullDiskRead, allowRootGitWrites: true, writableRoots: [extra] })
    expect((await run("echo allowed > .git/config", gitWrites)).exitCode).toBe(0)
    expect((await run(`echo allowed > '${submoduleGit}'`, gitWrites)).exitCode).toBe(0)
    expect((await run(`echo blocked > '${extra}/.git/index'`, gitWrites)).exitCode).not.toBe(0)
  },
)

native.each([false, true])(
  "the sandbox blocks connections to host sockets with fullDiskRead=%s",
  async (fullDiskRead) => {
    await using temporary = await tmpdir("oc-net-")
    const host = await sandboxHost(temporary.path)
    const socket = path.join(host.directory, "s")
    const tcp = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: () => new Response("host") })
    const unix = Bun.serve({ unix: socket, fetch: () => new Response("host") })
    try {
      const curl = Bun.which("curl")
      if (!curl) throw new Error("Install curl for sandbox validation")
      const policy = await backend!.policy(host, { fullDiskRead })
      for (const destination of [[`http://127.0.0.1:${tcp.port}`], ["--unix-socket", socket, "http://localhost"]]) {
        const args = ["--fail", "--silent", "--show-error", "--noproxy", "*", "--max-time", "2", ...destination]
        const spawn = async (command: string, args: readonly string[], env?: SandboxPolicy.Command["env"]) => {
          const child = Bun.spawn([command, ...args], { cwd: host.directory, env, stdout: "pipe", stderr: "ignore" })
          return { exit: await child.exited, output: await new Response(child.stdout).text() }
        }
        expect(await spawn(curl, args)).toEqual({ exit: 0, output: "host" })
        await using lease = await SandboxPolicy.acquire(
          await backend!.launch(policy, curl, args, SandboxPolicy.environment(process.env, host.scratch)),
        )
        const launch = lease.command
        expect((await spawn(launch.command, launch.args, launch.env)).exit).not.toBe(0)
      }
    } finally {
      tcp.stop(true)
      unix.stop(true)
    }
  },
)
