export * as LinuxMountTargets from "./linux-mount-targets.js"

import fs from "node:fs/promises"
import path from "node:path"
import { createHash, randomUUID } from "node:crypto"
import { Flock } from "@opencode/util/flock"

type Kind = "file" | "directory"
type Identity = { dev: string; ino: string; birth: string }
type Marker = { kind: Kind; parent: Identity; target: Identity; owners: string[] }

function identity(stat: { dev: bigint; ino: bigint; birthtimeNs: bigint }): Identity {
  return { dev: String(stat.dev), ino: String(stat.ino), birth: String(stat.birthtimeNs) }
}

function matches(a: Identity, b: Identity) {
  return a.dev === b.dev && a.ino === b.ino && a.birth === b.birth
}

function missing(error: NodeJS.ErrnoException) {
  return error.code === "ENOENT" || error.code === "ENOTDIR"
}

async function stat(target: string) {
  return fs.lstat(target, { bigint: true }).catch((error: NodeJS.ErrnoException) => {
    if (!missing(error)) throw error
  })
}

export const directory = () => path.join("/tmp", `opencode-sandbox-mounts-${process.getuid?.()}`)

async function trustedRegistry(registry: string) {
  const info = await stat(registry)
  return (
    info?.isDirectory() &&
    info.uid === BigInt(process.getuid?.() ?? -1) &&
    (info.mode & 0o077n) === 0n &&
    (await fs.realpath(registry)) === registry
  )
}

function withRegistry<A>(registry: string, run: () => Promise<A>) {
  return Flock.withLock("mount-targets", run, { dir: registry, timeoutMs: 5_000 })
}

function markerPath(registry: string, target: string) {
  return path.join(registry, createHash("sha256").update(target).digest("hex") + ".json")
}

async function readMarker(file: string): Promise<Marker | undefined> {
  const text = await fs.readFile(file, "utf8").catch((error: NodeJS.ErrnoException) => {
    if (!missing(error)) throw error
  })
  return text === undefined ? undefined : JSON.parse(text)
}

/** Host config loading and writes must ignore only empty files owned by the mount registry. */
export async function isConfigPlaceholder(
  target: string,
  registry = process.platform === "linux" ? directory() : undefined,
) {
  if (!registry || !["opencode.json", "opencode.jsonc"].includes(path.basename(target))) return false
  try {
    const candidate = await stat(target)
    if (!candidate?.isFile() || candidate.size !== 0n || !(await trustedRegistry(registry))) return false
    return await withRegistry(registry, async () => {
      const parent = await fs.realpath(path.dirname(target))
      const canonical = path.join(parent, path.basename(target))
      const marker = await readMarker(markerPath(registry, canonical))
      if (marker?.kind !== "file" || !marker.owners.length) return false
      const current = await stat(canonical)
      return (
        !!current?.isFile() &&
        current.size === 0n &&
        matches(marker.target, identity(current)) &&
        matches(marker.parent, identity(await fs.stat(parent, { bigint: true })))
      )
    })
  } catch {
    // Unverifiable registry state must not hide a real config file.
    return false
  }
}

export async function acquire<A>(
  registry: string,
  build: (register: (target: string, kind?: Kind) => Promise<boolean>) => Promise<A>,
) {
  await fs.mkdir(registry, { mode: 0o700 }).catch((error: NodeJS.ErrnoException) => {
    if (error.code !== "EEXIST") throw error
  })
  if (!(await trustedRegistry(registry))) throw new Error("Unsafe sandbox mount registry")

  const owner = randomUUID()
  const targets: string[] = []
  const write = async (file: string, value: Marker) => {
    const temporary = `${file}.${owner}`
    await fs.writeFile(temporary, JSON.stringify(value), { mode: 0o600 })
    await fs.rename(temporary, file)
  }

  const register = async (target: string, kind?: Kind) => {
    if (targets.includes(target)) return true
    const existing = await stat(target)
    if (!existing && !kind) return false
    const parent = path.dirname(target)
    if ((await fs.realpath(parent)) !== parent) throw new Error(`Sandbox mount parent is a symlink: ${parent}`)
    const file = markerPath(registry, target)
    const parentIdentity = identity(await fs.stat(parent, { bigint: true }))
    if (existing) {
      const marker = await readMarker(file)
      if (!marker || !matches(marker.parent, parentIdentity) || !matches(marker.target, identity(existing)))
        return false
      marker.owners.push(owner)
      await write(file, marker)
      targets.push(target)
      return true
    }
    if (!kind) return false
    // Bubblewrap would create the missing host entry itself. Create it here so
    // we can record its identity and distinguish it from a user's empty file.
    let created: Identity
    if (kind === "file") {
      const handle = await fs.open(target, "wx", 0o444)
      try {
        created = identity(await handle.stat({ bigint: true }))
      } finally {
        await handle.close()
      }
    } else {
      await fs.mkdir(target)
      created = identity(await fs.lstat(target, { bigint: true }))
    }
    const marker = { kind, parent: parentIdentity, target: created, owners: [owner] }
    try {
      await write(file, marker)
    } catch (error) {
      await remove(target, marker)
      throw error
    }
    targets.push(target)
    return true
  }

  // A target can be shared by overlapping launches. Only the last release
  // may remove it, provided its recorded identity and empty state still match.
  const clean = async () => {
    for (const target of targets.toReversed()) {
      const file = markerPath(registry, target)
      const marker = await readMarker(file)
      if (!marker?.owners.includes(owner)) continue
      marker.owners = marker.owners.filter((item) => item !== owner)
      if (marker.owners.length) {
        await write(file, marker)
        continue
      }
      await remove(target, marker)
      await fs.unlink(file)
    }
  }
  const value = await withRegistry(registry, async () => {
    try {
      return await build(register)
    } catch (error) {
      await clean()
      throw error
    }
  })
  let closing: Promise<void> | undefined
  return { value, release: () => (closing ??= targets.length ? withRegistry(registry, clean) : Promise.resolve()) }
}

async function remove(target: string, marker: Marker) {
  const parent = path.dirname(target)
  const parentInfo = await stat(parent)
  if (!parentInfo?.isDirectory() || !matches(marker.parent, identity(parentInfo))) return
  const current = await stat(target)
  if (!current || !matches(marker.target, identity(current))) return
  try {
    if (marker.kind === "directory" && current.isDirectory()) await fs.rmdir(target)
    if (marker.kind === "file" && current.isFile() && current.size === 0n) await fs.unlink(target)
  } catch (error) {
    if (!missing(error as NodeJS.ErrnoException) && (error as NodeJS.ErrnoException).code !== "ENOTEMPTY") throw error
  }
}
