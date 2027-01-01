export * as PtyHandoff from "./pty-handoff.js"

import type { PersistentPty } from "@opencode/schema/persistent-pty"
import { mkdir, readdir, readFile, rename, rm, rmdir, stat, unlink, writeFile } from "node:fs/promises"
import { join } from "node:path"
import type { Info } from "./service.js"
import { headers } from "./service-probe.js"

type Sidecar = {
  readonly source: Pick<Info, "id" | "pid" | "url">
  readonly handoff: PersistentPty.Handoff | null
  readonly expiresAt: number
  readonly failed?: true
}

/**
 * Publish the ticket before stopping its owner so every replacement contender can adopt it.
 * Returns whether the server answered (or another caller had already prepared its ticket).
 * Never throws: terminals are best-effort, so any failure replaces the service without a handoff.
 */
export async function prepare(file: string, info: Info, timeout: number): Promise<boolean> {
  return prepareHandoff(file, info, timeout, false)
}

/**
 * Bounded recovery preparation for the unresponsive-eviction path. One handoff attempt, no
 * shutdown fallback that could break a concurrent caller's handoff, no failed marker, and on
 * failure only clears a sidecar that is not a concurrent caller's fresh ticket.
 */
export async function tryPrepare(file: string, info: Info, timeout: number): Promise<boolean> {
  return prepareHandoff(file, info, timeout, true).catch(() => false)
}

async function prepareHandoff(file: string, info: Info, timeout: number, recovery: boolean): Promise<boolean> {
  if (await prepared(file, info)) return true
  const { OpenCode } = await import("./promise/index.js")
  const client = OpenCode.make({
    baseUrl: info.url,
    headers: headers({
      url: info.url,
      auth: info.password === undefined ? undefined : { type: "basic", username: "opencode", password: info.password },
    }),
  })
  const attempted = await client.experimental.persistentPty
    .handoff({ signal: AbortSignal.timeout(timeout) })
    .then(parse)
    .then((handoff) => ({ ok: true as boolean, handoff }))
    .catch(async (cause: unknown) => {
      // Another caller may already have prepared and stopped this server.
      if (await prepared(file, info)) return { ok: true, handoff: undefined }
      if (recovery) return { ok: await clearIfUnprepared(file, info), handoff: undefined }
      console.warn(
        "Background service cannot hand off persistent terminals; shutting them down before replacement",
        cause,
      )
      await client.experimental.persistentPty.shutdown({ signal: AbortSignal.timeout(timeout) }).catch(() => {})
      if (await prepared(file, info)) return { ok: true, handoff: undefined }
      return { ok: false, handoff: null }
    })
  if (attempted.handoff === undefined) return attempted.ok
  const outcome = await publish(file, info, attempted.handoff, !attempted.ok).catch((cause: unknown) => {
    console.warn("Failed to publish persistent terminal handoff", cause)
    return undefined
  })
  if (outcome === undefined) return recovery ? clearIfUnprepared(file, info) : false
  if (outcome === "prepared") return true
  if (outcome === "skipped") return false
  return attempted.ok
}

function isPrepared(record: Sidecar, info: Info) {
  return record.failed !== true && record.expiresAt > Date.now() && same(record.source, info)
}

function shouldKeep(record: Sidecar, info: Info) {
  return (
    record.failed !== true && record.expiresAt > Date.now() && (record.handoff !== null || same(record.source, info))
  )
}

async function prepared(file: string, info: Info) {
  const record = await read(file)
  return record !== undefined && isPrepared(record, info)
}

async function exists(path: string) {
  return stat(path).then(
    () => true,
    () => false,
  )
}

async function clearIfUnprepared(file: string, info: Info): Promise<boolean> {
  const sidecar = file + ".pty-handoff"
  if (!(await exists(sidecar))) return false
  const result = await withLock(file, async () => {
    const outcome = await readState(file)
    if (outcome.state === "absent" || outcome.state === "unreadable") return false
    if (outcome.state === "ok") {
      if (isPrepared(outcome.record, info)) return true
      if (shouldKeep(outcome.record, info)) return false
    }
    await rm(sidecar, { force: true })
    return false
  }).catch(() => false)
  // If another caller holds the lock (likely publishing), skip unlinking.
  if (result === undefined) return prepared(file, info).catch(() => false)
  return result
}

const LOCK_STALE_MS = 5_000
const LOCK_RETRY_MS = 10
const LOCK_TIMEOUT_MS = 200
const LOCK_CONTENTION = new Set(["EEXIST", "ENOTEMPTY", "EPERM", "EACCES"])

function errorCode(error: unknown) {
  return error instanceof Error && "code" in error && typeof error.code === "string" ? error.code : undefined
}

async function withLock<T>(file: string, run: () => Promise<T>): Promise<T | undefined> {
  const lock = file + ".pty-handoff.lock"
  const token = crypto.randomUUID()
  const staging = `${lock}.${token}`
  const staged = await mkdir(staging)
    .then(() => writeFile(join(staging, token), "", { mode: 0o600, flag: "wx" }))
    .then(
      () => true,
      () => false,
    )
  if (!staged) {
    await rm(staging, { recursive: true, force: true }).catch(() => {})
    return undefined
  }
  const deadline = Date.now() + LOCK_TIMEOUT_MS
  while (true) {
    const acquired = await rename(staging, lock).then(
      () => true,
      (error: unknown) => {
        const code = errorCode(error)
        return code !== undefined && LOCK_CONTENTION.has(code) ? false : undefined
      },
    )
    if (acquired === true) {
      return run().finally(async () => {
        await unlink(join(lock, token)).catch(() => {})
        await rmdir(lock).catch(() => {})
      })
    }
    if (acquired === undefined) {
      await rm(staging, { recursive: true, force: true }).catch(() => {})
      return undefined
    }
    if ((await reclaimStaleLock(lock)) && Date.now() < deadline) continue
    if (Date.now() >= deadline) {
      await rm(staging, { recursive: true, force: true }).catch(() => {})
      return undefined
    }
    await new Promise<void>((resolve) => setTimeout(resolve, LOCK_RETRY_MS))
  }
}

async function reclaimStaleLock(lock: string) {
  const entries = await readdir(lock).catch(() => undefined)
  if (entries === undefined) return false
  if (entries.length === 0) {
    const meta = await stat(lock).catch(() => undefined)
    if (meta === undefined || Date.now() - meta.mtimeMs <= LOCK_STALE_MS) return false
    return rmdir(lock).then(
      () => true,
      () => false,
    )
  }
  let removed = false
  for (const entry of entries) {
    const entryPath = join(lock, entry)
    const meta = await stat(entryPath).catch(() => undefined)
    if (meta === undefined || Date.now() - meta.mtimeMs <= LOCK_STALE_MS) continue
    const unlinked = await unlink(entryPath).then(
      () => true,
      (error: unknown) => errorCode(error) === "ENOENT",
    )
    if (unlinked) removed = true
  }
  if (!removed) return false
  return rmdir(lock).then(
    () => true,
    () => false,
  )
}

function parse(body: unknown) {
  if (typeof body !== "object" || body === null || !("handoff" in body))
    throw new Error("Invalid persistent terminal handoff response")
  if (body.handoff === null) return null
  if (!isHandoff(body.handoff) || body.handoff.expiresAt <= Date.now())
    throw new Error("Invalid or expired persistent terminal handoff")
  return body.handoff
}

async function publish(file: string, info: Info, handoff: PersistentPty.Handoff | null, failed: boolean) {
  const outcome = await withLock(file, async () => {
    if (failed) {
      const existing = await readState(file)
      if (existing.state === "unreadable") return "skipped" as const
      if (existing.state === "ok" && shouldKeep(existing.record, info)) {
        return isPrepared(existing.record, info) ? ("prepared" as const) : ("skipped" as const)
      }
    }
    const temporary = `${file}.pty-handoff.${crypto.randomUUID()}.tmp`
    await writeFile(
      temporary,
      JSON.stringify({
        source: { id: info.id, pid: info.pid, url: info.url },
        handoff,
        expiresAt: handoff?.expiresAt ?? Date.now() + 30_000,
        ...(failed ? { failed: true as const } : {}),
      } satisfies Sidecar),
      { mode: 0o600, flag: "wx" },
    )
    await rename(temporary, file + ".pty-handoff").finally(() => rm(temporary, { force: true }))
    return "written" as const
  })
  if (outcome === undefined) throw new Error("Timed out waiting for persistent terminal handoff lock")
  return outcome
}

export async function environment(file: string, env?: Readonly<Record<string, string>>) {
  const record = await read(file)
  const current: Info | undefined = await readFile(file, "utf8")
    .then((text) => JSON.parse(text))
    .catch(() => undefined)
  const handoff =
    record !== undefined &&
    record.failed !== true &&
    record.expiresAt > Date.now() &&
    (current === undefined || same(record.source, current))
      ? record.handoff
      : undefined
  return { ...env, OPENCODE_PTY_HANDOFF: handoff == null ? undefined : JSON.stringify(handoff) }
}

export async function complete(file: string, info: Info) {
  const record = await read(file)
  if (record !== undefined && !same(record.source, info)) await clear(file)
}

export async function clear(file: string) {
  await rm(file + ".pty-handoff", { force: true })
}

type ReadOutcome =
  | { readonly state: "ok"; readonly record: Sidecar }
  | { readonly state: "absent" }
  | { readonly state: "invalid" }
  | { readonly state: "unreadable" }

async function read(file: string): Promise<Sidecar | undefined> {
  const outcome = await readState(file)
  return outcome.state === "ok" ? outcome.record : undefined
}

async function readState(file: string): Promise<ReadOutcome> {
  const text = await readFile(file + ".pty-handoff", "utf8").catch((error: unknown) =>
    errorCode(error) === "ENOENT" ? ({ state: "absent" } as const) : ({ state: "unreadable" } as const),
  )
  if (typeof text !== "string") return text
  const value = parseJson(text)
  if (value === undefined) return { state: "invalid" }
  const record = decodeSidecar(value)
  return record === undefined ? { state: "invalid" } : { state: "ok", record }
}

function parseJson(text: string): unknown {
  try {
    return JSON.parse(text)
  } catch {
    return undefined
  }
}

function decodeSidecar(value: unknown): Sidecar | undefined {
  if (typeof value !== "object" || value === null || !("source" in value) || !("handoff" in value)) return
  if (typeof value.source !== "object" || value.source === null) return
  if (!("pid" in value.source) || typeof value.source.pid !== "number") return
  if (!("url" in value.source) || typeof value.source.url !== "string") return
  if ("id" in value.source && typeof value.source.id !== "string") return
  if (value.handoff !== null && !isHandoff(value.handoff)) return
  if (!("expiresAt" in value) || typeof value.expiresAt !== "number" || !Number.isFinite(value.expiresAt)) return
  if ("failed" in value && value.failed !== true) return
  return {
    source: {
      id: "id" in value.source && typeof value.source.id === "string" ? value.source.id : undefined,
      pid: value.source.pid,
      url: value.source.url,
    },
    handoff: value.handoff,
    expiresAt: value.expiresAt,
    ...("failed" in value ? { failed: true as const } : {}),
  }
}

function same(left: Sidecar["source"], right: Info) {
  return left.id === right.id && left.pid === right.pid && left.url === right.url
}

function isHandoff(value: unknown): value is PersistentPty.Handoff {
  return (
    typeof value === "object" &&
    value !== null &&
    "directory" in value &&
    typeof value.directory === "string" &&
    "instanceID" in value &&
    typeof value.instanceID === "string" &&
    "ticket" in value &&
    typeof value.ticket === "string" &&
    "expiresAt" in value &&
    typeof value.expiresAt === "number" &&
    Number.isFinite(value.expiresAt)
  )
}
