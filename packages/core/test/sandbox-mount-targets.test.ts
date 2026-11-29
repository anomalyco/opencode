import { expect, test } from "bun:test"
import fs from "node:fs/promises"
import path from "node:path"
import { LinuxMountTargets } from "../src/sandbox/linux-mount-targets"
import { tmpdir } from "./fixture/tmpdir"

test("synthetic targets survive overlapping leases and disappear after the last release", async () => {
  await using temporary = await tmpdir()
  const registry = path.join(temporary.path, "registry")
  const file = path.join(temporary.path, "config")
  const directory = path.join(temporary.path, "metadata")
  const keep = path.join(temporary.path, "user-file")
  await fs.writeFile(keep, "")
  const open = () =>
    LinuxMountTargets.acquire(registry, async (register) => {
      expect(await register(file, "file")).toBe(true)
      expect(await register(directory, "directory")).toBe(true)
      expect(await register(keep, "file")).toBe(false)
    })
  const [first, second] = await Promise.all([open(), open()])
  try {
    await first.release()
    expect(await fs.stat(file)).toMatchObject({ size: 0 })
    expect(await fs.readdir(directory)).toEqual([])
    await second.release()
    expect((await fs.readdir(temporary.path)).sort()).toEqual(["registry", "user-file"])
    expect(await fs.readdir(registry)).toEqual([])
  } finally {
    await Promise.all([first.release(), second.release()])
  }
})

test("failed preparation cleans up while release preserves replaced files and populated directories", async () => {
  await using temporary = await tmpdir()
  const registry = path.join(temporary.path, "registry")
  const file = path.join(temporary.path, "config")
  const directory = path.join(temporary.path, "metadata")
  await expect(
    LinuxMountTargets.acquire(registry, async (register) => {
      await register(file, "file")
      throw new Error("mount preparation failed")
    }),
  ).rejects.toThrow("mount preparation failed")
  expect(await fs.readdir(temporary.path)).toEqual(["registry"])

  const lease = await LinuxMountTargets.acquire(registry, async (register) => {
    await register(file, "file")
    await register(directory, "directory")
  })
  try {
    await fs.rename(file, path.join(temporary.path, "old-config"))
    await fs.writeFile(file, "")
    await fs.writeFile(path.join(directory, "keep"), "user data")
  } finally {
    await lease.release()
  }
  expect(await fs.readFile(file, "utf8")).toBe("")
  expect(await fs.readFile(path.join(directory, "keep"), "utf8")).toBe("user data")
  expect(await fs.readdir(registry)).toEqual([])
})

test("recognizes only the tracked empty config inode, including through a parent alias", async () => {
  await using temporary = await tmpdir()
  const registry = path.join(temporary.path, "registry")
  const workspace = path.join(temporary.path, "workspace")
  const alias = path.join(temporary.path, "alias")
  await fs.mkdir(workspace)
  await fs.symlink(workspace, alias, "dir")
  const json = path.join(workspace, "opencode.json")
  const jsonc = path.join(workspace, "opencode.jsonc")
  await fs.writeFile(json, "")
  const lease = await LinuxMountTargets.acquire(registry, (register) => register(jsonc, "file"))
  try {
    expect(await LinuxMountTargets.isConfigPlaceholder(json, registry)).toBe(false)
    expect(await LinuxMountTargets.isConfigPlaceholder(jsonc, registry)).toBe(true)
    expect(await LinuxMountTargets.isConfigPlaceholder(path.join(alias, "opencode.jsonc"), registry)).toBe(true)
    await fs.rename(jsonc, path.join(workspace, "original"))
    await fs.writeFile(jsonc, "")
    expect(await LinuxMountTargets.isConfigPlaceholder(jsonc, registry)).toBe(false)
  } finally {
    await lease.release()
  }
  expect(await fs.readFile(jsonc, "utf8")).toBe("")
})
