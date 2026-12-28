import { readFile, writeFile } from "node:fs/promises"
import path from "node:path"
import { describe, expect, test } from "bun:test"
import { install, sha256 } from "@opencode/core/util/private-executable"
import { tmpdir } from "./fixture/tmpdir"

const bytes = new TextEncoder().encode("#!/bin/sh\necho ok\n")
const input = (root: string, replaceInvalid?: boolean) => ({
  root,
  name: "tool",
  version: "1.0.0",
  sha256: sha256(bytes),
  read: async () => bytes,
  replaceInvalid,
})

describe("private executable install", () => {
  test("installs into a version and hash folder and reuses a valid copy", async () => {
    await using tmp = await tmpdir()
    const installed = await install(input(path.join(tmp.path, "tool")))

    expect(path.relative(tmp.path, path.dirname(installed))).toBe(
      path.join("tool", `1.0.0-${sha256(bytes).slice(0, 16)}`),
    )
    expect(
      await install({ ...input(path.join(tmp.path, "tool")), read: () => Promise.reject(new Error("read")) }),
    ).toBe(installed)
  })

  test("reinstalls a corrupted copy only when asked", async () => {
    await using tmp = await tmpdir()
    const installed = await install(input(path.join(tmp.path, "tool")))
    await writeFile(installed, "corrupt")

    await expect(install(input(path.join(tmp.path, "tool")))).rejects.toThrow("Cached tool checksum mismatch")
    expect(await install(input(path.join(tmp.path, "tool"), true))).toBe(installed)
    expect(new Uint8Array(await readFile(installed))).toEqual(bytes)
  })

  test("rejects embedded bytes that don't match their hash", async () => {
    await using tmp = await tmpdir()
    await expect(
      install({ ...input(path.join(tmp.path, "tool")), read: async () => new TextEncoder().encode("other") }),
    ).rejects.toThrow("Embedded tool checksum mismatch")
  })
})
