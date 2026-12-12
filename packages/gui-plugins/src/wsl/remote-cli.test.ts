import { afterEach, expect, test } from "bun:test"
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import path from "node:path"
import { discoverScript } from "./remote-cli"

const roots: string[] = []

afterEach(async () => {
  await Promise.all(roots.splice(0).map((root) => rm(root, { recursive: true, force: true })))
})

async function fixture() {
  const root = await mkdtemp(path.join(tmpdir(), "wsl-discover-"))
  roots.push(root)
  const home = path.join(root, "home")
  await mkdir(home, { recursive: true })

  return { root, home }
}

async function binary(dir: string) {
  await mkdir(dir, { recursive: true })
  const file = path.join(dir, "opencode")
  await writeFile(file, "#!/bin/sh\necho 'opencode v2.0.0'\n")
  await chmod(file, 0o755)

  return file
}

async function discover(home: string, searchPath: string) {
  const proc = Bun.spawn(["/bin/sh", "-c", discoverScript()], {
    env: { HOME: home, PATH: searchPath },
    stdout: "pipe",
  })

  const output = await new Response(proc.stdout).text()
  await proc.exited

  return output.trim()
}

test.skipIf(process.platform === "win32")("finds a CLI installed on the distro PATH", async () => {
  const { root, home } = await fixture()
  const system = await binary(path.join(root, "usr", "bin"))

  expect(await discover(home, `${path.join(root, "usr", "bin")}:/bin`)).toBe(system)
})

test.skipIf(process.platform === "win32")("prefers the managed CLI over one on PATH", async () => {
  const { root, home } = await fixture()
  await binary(path.join(root, "usr", "bin"))
  const managed = await binary(path.join(home, ".opencode", "bin"))

  expect(await discover(home, `${path.join(root, "usr", "bin")}:/bin`)).toBe(managed)
})

test.skipIf(process.platform === "win32")("prints nothing when no CLI is installed", async () => {
  const { home } = await fixture()

  expect(await discover(home, "/bin")).toBe("")
})
