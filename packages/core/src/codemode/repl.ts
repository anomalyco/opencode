export * as CodeModeRepl from "./repl.js"

import { createHash } from "node:crypto"
import { constants, zstdCompressSync, zstdDecompressSync } from "node:zlib"
import { CodeMode, type Extension } from "@opencode/codemode"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { and, eq, inArray, notExists, sql } from "drizzle-orm"
import { Clock, Context, Deferred, Duration, Effect, Exit, Fiber, Layer, Queue, Semaphore } from "effect"
import { DatabaseBatch } from "../database/batch.js"
import type { Database } from "../database/database.js"
import type { Location } from "../location.js"
import { LocationServiceMap } from "../location-service-map.js"
import type { SessionMessage } from "../session/message.js"
import type { SessionSchema } from "../session/schema.js"
import { SessionMessageTable } from "../session/sql.js"
import { CodeModeReplBlobRefTable, CodeModeReplBlobTable, CodeModeReplSessionTable } from "./sql.js"

type DB = Database.Interface["db"]

/** Unload top-level bindings untouched for more than this many cells so live RAM stays bounded. */
export const UNLOAD_AFTER_CELLS = 5
/**
 * Unload top-level bindings whose shallow `sizeHint` reaches this threshold immediately after each cell
 * (code units for strings, bytes for `ArrayBuffer`/`DataView`/typed arrays, item count for arrays/maps/sets/objects).
 */
export const UNLOAD_IMMEDIATE_SIZE_HINT = 512 * 1024
/** Maximum number of live session interpreters kept warm in memory across the process. */
export const MAX_WARM_SESSIONS = 64
/** Soft byte budget (estimated interpreter baseline plus latest root snapshot size) for warm live interpreters. */
export const MAX_WARM_BYTES = 256 * 1024 * 1024
/** Idle time before a primary session's warm interpreter is evicted back to SQLite (matches model-transport). */
export const IDLE_TTL_MS = 30 * 60_000
/** Idle time before a subagent session's warm interpreter is evicted back to SQLite. */
export const SUBAGENT_IDLE_TTL_MS = 5 * 60_000
/** Calls that may fail to restore a saved row (keeping it untouched) before it is discarded so the REPL can save again. */
export const MAX_RESTORE_ATTEMPTS = 3

// Approximate JSC heap per idle interpreter with built-ins initialized (~38 MiB across 64 empty sessions).
const WARM_SESSION_OVERHEAD_BYTES = 600 * 1024
export const NOTICE_KIND = "repl-reset"
export const EMPTY_NOTICE =
  "The Code Mode REPL is empty: variables, functions, and classes from earlier execute calls do not exist here (even if a compaction summary lists them). Redefine what you need before using it, and check before repeating side-effecting actions."

const zstdOptions = { params: { [constants.ZSTD_c_compressionLevel]: 1 } }

let cachedBuildId: string | undefined
function currentBuildId(): string {
  if (cachedBuildId !== undefined) return cachedBuildId
  const session = CodeMode.make({}).experimental.session()
  cachedBuildId = Effect.runSync(session.save()).header.build
  return cachedBuildId
}

// Rows saved before metadata was recorded carry their build only in the snapshot header.
function headerBuild(root: Uint8Array): string | undefined {
  try {
    return (CodeMode.fromBytes(decompress(root)) as CodeMode.Snapshot).header.build
  } catch {
    return undefined
  }
}

/** Stable identifier for the Code Mode REPL extension profile. */
export const modeKey = (agents: boolean) => `full:${agents ? "agents" : "plain"}`
const compress = (bytes: Uint8Array) => zstdCompressSync(bytes, zstdOptions)
const decompress = (bytes: Uint8Array) => zstdDecompressSync(bytes)
const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex")
const locationKey = (ref: Location.Ref) => `${LocationServiceMap.canonical(ref).directory}\0${ref.workspaceID ?? ""}`

/** True if history has a completed `execute` call or compaction since the last empty-REPL notice. */
export function needsEmptyNotice(messages: ReadonlyArray<SessionMessage.Info>): boolean {
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i]!
    if (message.type === "synthetic" && message.metadata?.notice === NOTICE_KIND) return false
    if (message.type === "compaction" && message.status === "completed") return true
    if (
      message.type === "assistant" &&
      message.content.some(
        (part) => part.type === "tool" && part.name === "execute" && part.state.status === "completed",
      )
    ) {
      return true
    }
  }
  return false
}

/** Reports whether serialized snapshot bytes represent a suspended mid-cell REPL session. */
export function isSuspendedSession(bytes: Uint8Array): boolean {
  try {
    const parsed = CodeMode.fromBytes(bytes) as {
      readonly header?: { readonly session?: { readonly suspended?: unknown } }
    }
    return parsed?.header?.session?.suspended === true
  } catch {
    return false
  }
}

/** Reads pending cell runIds from a psychoscript suspended session snapshot (root 5 is session.pending). */
export function snapshotContainsRun(snapshot: CodeMode.Snapshot, runID: string): boolean {
  const pendingRef = snapshot.roots[5]
  if (!Array.isArray(pendingRef) || pendingRef[0] !== "r" || typeof pendingRef[1] !== "number") return false
  const records = snapshot.records as ReadonlyArray<{
    readonly t?: unknown
    readonly e?: ReadonlyArray<unknown>
    readonly v?: ReadonlyArray<unknown>
  }>
  const pending = records[pendingRef[1]]
  if (pending?.t !== "Map" || !Array.isArray(pending.e)) return false
  let cellsRef: unknown
  for (let i = 0; i < pending.e.length; i += 2) {
    if (pending.e[i] === "cells") {
      cellsRef = pending.e[i + 1]
      break
    }
  }
  if (!Array.isArray(cellsRef) || cellsRef[0] !== "r" || typeof cellsRef[1] !== "number") return false
  const cells = records[cellsRef[1]]
  if (cells?.t !== "Array" || !Array.isArray(cells.v)) return false
  for (const itemRef of cells.v) {
    if (!Array.isArray(itemRef) || itemRef[0] !== "r" || typeof itemRef[1] !== "number") continue
    const item = records[itemRef[1]]
    if (item?.t !== "Object" || !Array.isArray(item.e)) continue
    for (let i = 0; i < item.e.length; i += 2) {
      if (item.e[i] === "runId" && item.e[i + 1] === runID) return true
    }
  }
  return false
}

interface PendingBlob {
  readonly bytes: number
  readonly data: Buffer
}

interface TrackedStore {
  readonly store: CodeMode.SessionStore
  readonly pending: Map<string, PendingBlob>
  committedRefs: Set<string> | undefined
  readError: unknown
}

type RunRole = "fg" | "bg"

type SuspendState =
  | { readonly _tag: "Live" }
  | { readonly _tag: "Suspending"; readonly shared: Effect.Effect<CodeMode.Suspended, CodeMode.SuspendError> }
  | { readonly _tag: "Suspended"; readonly shared?: Effect.Effect<CodeMode.Suspended, CodeMode.SuspendError> }

interface WarmEntry {
  readonly session: CodeMode.Session<never>
  readonly runtime: unknown
  readonly modeKey: string
  readonly store: TrackedStore
  readonly runs: Map<string, RunRole>
  readonly pendingMessageIDs: Set<SessionMessage.ID>
  readonly db: DB | undefined
  location: string | undefined
  subagent: boolean
  lastUsedAt: number
  bytes: number
  cellCounter: number
  epoch: number
  dirty: boolean
  persisted: boolean
  maxVisibleSeq: number
  committing: number
  notice: string | undefined
  suspendState: SuspendState
  flushing?: Effect.Effect<void>
  resumed?: {
    readonly hash: string
    readonly programs: Map<string, CodeMode.Program<never, CodeMode.SnapshotError>>
  }
}

interface SessionLock {
  readonly semaphore: Semaphore.Semaphore
  readonly liveEntries: Set<WarmEntry>
  readonly consumedHashes: Set<string>
  readonly pendingRuns: Set<string>
  readonly pendingDroppedRuns: Map<string, Set<string>>
  acquiring: number
  epoch: number
}

interface ActiveCell<R> {
  readonly entry: WarmEntry
  readonly cell: CodeMode.Program<R, CodeMode.SnapshotError>
}

export interface ProgramInput<R> {
  readonly db: DB | undefined
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID | undefined
  readonly runID: string
  readonly runtime: CodeMode.Runtime<R>
  readonly extensions: ReadonlyArray<Extension.Extension>
  readonly modeKey: string
  readonly location?: Location.Ref | undefined
  readonly subagent?: boolean | undefined
  readonly code: string
  readonly bindings: Readonly<Record<string, CodeMode.DataValue>> | undefined
  readonly onParseError?: (error: CodeMode.Diagnostic) => CodeMode.Diagnostic
}

export interface ResumeInput<R> {
  readonly db: DB | undefined
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID | undefined
  readonly runID: string
  readonly runtime: CodeMode.Runtime<R>
  readonly extensions: ReadonlyArray<Extension.Extension>
  readonly modeKey: string
  readonly location?: Location.Ref | undefined
  readonly subagent?: boolean | undefined
  readonly state: CodeMode.Snapshot | Uint8Array
}

export interface Interface {
  /** Wraps one REPL cell execution as a suspendable `CodeMode.Program`. */
  readonly program: <R>(input: ProgramInput<R>) => CodeMode.Program<R, CodeMode.SnapshotError>
  /** Resumes one or more co-suspended REPL cells from a serialized snapshot. */
  readonly resume: <R>(input: ResumeInput<R>) => CodeMode.Program<R, CodeMode.SnapshotError>
  /** Cancels and releases an unclaimed sibling program from a resumed multi-cell snapshot. */
  readonly dropResumed: (sessionID: SessionSchema.ID, runID: string, snapshotBytes?: Uint8Array) => Effect.Effect<void>
  /** Pure read-only check for whether `sessionID` has no live REPL state and no saved state this build could restore. */
  readonly isEmpty: (db: DB, sessionID: SessionSchema.ID) => Effect.Effect<boolean>
  /** Drops any live in-memory interpreter for `sessionID` without touching persisted SQLite state. */
  readonly forget: (sessionID: SessionSchema.ID) => void
  /** Drops idle warm interpreters last used at `ref` when its Location shuts down; SQLite state stays intact. */
  readonly forgetLocation: (ref: Location.Ref) => number
  /** Removes persisted REPL state and releases any blob refs owned exclusively by `sessionID` (runs in caller's tx). */
  readonly releaseSession: (db: DB, sessionID: SessionSchema.ID) => Effect.Effect<void>
  /** Drops persisted REPL state if its latest cell lives at or after `seq` (runs in caller's tx). */
  readonly releaseFrom: (db: DB, sessionID: SessionSchema.ID, seq: number) => Effect.Effect<void>
  /** Shares the parent's persisted REPL snapshot and blob refs with `targetID` when forked at or after its latest cell. */
  readonly fork: (
    db: DB,
    sourceID: SessionSchema.ID,
    targetID: SessionSchema.ID,
    throughSeq: number | undefined,
  ) => Effect.Effect<void>
  /** Marks a running (or starting) REPL cell for `sessionID` as background so revert can cancel it. */
  readonly markBackground: (sessionID: SessionSchema.ID, runID: string) => void
  /** Clears a pending background marker once a job ends. */
  readonly unmarkBackground: (runID: string) => void
  /** Returns all background job/run IDs currently executing (or starting) in `sessionID`'s REPL. */
  readonly backgroundRuns: (sessionID: SessionSchema.ID) => ReadonlyArray<string>
  /** Returns active run IDs sharing the same live REPL entry as `runID` (or all active in `sessionID` if omitted). */
  readonly activeRuns: (sessionID: SessionSchema.ID, runID?: string) => ReadonlyArray<string>
  /** Evicts idle warm interpreters whose inactivity TTL elapsed without touching SQLite state. */
  readonly sweepIdle: (now?: number) => number
  /** Whether `sessionID` currently has a live interpreter cached in memory. */
  readonly isWarm: (sessionID: SessionSchema.ID) => boolean
}

export class Service extends Context.Service<Service, Interface>()("@opencode/CodeModeRepl") {}

const idleTtlMs = (entry: WarmEntry) => (entry.subagent ? SUBAGENT_IDLE_TTL_MS : IDLE_TTL_MS)
const isSuspended = (entry: WarmEntry) => entry.suspendState._tag === "Suspended"

function entryBusy(entry: WarmEntry | undefined): boolean {
  if (entry === undefined) return false
  return (
    entry.runs.size > 0 ||
    entry.committing > 0 ||
    entry.resumed !== undefined ||
    entry.suspendState._tag === "Suspending"
  )
}

const GLOBAL_THIS = "globalThis"

const isUntouchedGlobalThis = (item: CodeMode.SessionBinding) =>
  item.name === GLOBAL_THIS && item.cellId === "cell-1" && item.lastCell === 1 && item.sizeHint === 0

// Seed an empty per-session `globalThis` bag as a real binding so cell-1 writes persist and cold values unload cleanly.
const seedGlobalThis = (session: CodeMode.Session<never>) =>
  session.bindings().some((item) => item.name === GLOBAL_THIS)
    ? Effect.void
    : session.eval(`const ${GLOBAL_THIS} = {}`).pipe(Effect.ignore)

function maxLastCell(bindings: ReadonlyArray<CodeMode.SessionBinding>): number {
  let max = 0
  for (const item of bindings) if (item.lastCell > max) max = item.lastCell
  return max
}

const cancelProgram = (program: CodeMode.Program<never, CodeMode.SnapshotError>) =>
  Effect.gen(function* () {
    const fiber = yield* Effect.forkDetach(program.run().pipe(Effect.ignoreCause), { startImmediately: true })
    yield* Fiber.interrupt(fiber)
  })

function makeStore(db: DB | undefined, committedRefs: Set<string> | undefined): TrackedStore {
  const pending = new Map<string, PendingBlob>()
  if (db === undefined) {
    const memory = new Map<string, Buffer>()
    return {
      pending,
      committedRefs,
      readError: undefined,
      store: {
        put: (bytes) => {
          const hash = sha256(bytes)
          if (!memory.has(hash)) memory.set(hash, compress(bytes))
          return hash
        },
        get: (hash) => {
          const data = memory.get(hash)
          if (data === undefined) throw new Error(`Missing REPL blob ${hash}.`)
          return decompress(data)
        },
      },
    }
  }
  // Stage writes in memory and flush them inside saveRow's transaction so cancelled cells never strand orphan blobs.
  const tracked: TrackedStore = {
    pending,
    committedRefs,
    readError: undefined,
    store: {
      put: (bytes) => {
        const hash = sha256(bytes)
        if (!pending.has(hash) && !tracked.committedRefs?.has(hash)) {
          pending.set(hash, { bytes: bytes.byteLength, data: compress(bytes) })
        }
        return hash
      },
      get: (hash) => {
        const staged = pending.get(hash)
        if (staged !== undefined) return decompress(staged.data)
        return Effect.runPromise(
          Effect.suspend(() =>
            db
              .select({ data: CodeModeReplBlobTable.data })
              .from(CodeModeReplBlobTable)
              .where(eq(CodeModeReplBlobTable.hash, hash))
              .get(),
          ).pipe(Effect.orDie),
        ).then(
          (row) => {
            if (row === undefined) throw new CodeMode.SnapshotError(`Missing REPL blob ${hash}.`)
            try {
              return decompress(row.data)
            } catch {
              throw new CodeMode.SnapshotError(`Unreadable REPL blob ${hash}.`)
            }
          },
          (error) => {
            tracked.readError = error
            throw error
          },
        )
      },
    },
  }
  return tracked
}

const deleteOrphanBlobs = Effect.fnUntraced(function* (db: DB, candidates: ReadonlyArray<string>) {
  const unique = [...new Set(candidates)]
  for (const batch of DatabaseBatch.batches(unique, 1)) {
    yield* db
      .delete(CodeModeReplBlobTable)
      .where(
        and(
          inArray(CodeModeReplBlobTable.hash, batch),
          notExists(
            db
              .select({ one: sql`1` })
              .from(CodeModeReplBlobRefTable)
              .where(eq(CodeModeReplBlobRefTable.hash, CodeModeReplBlobTable.hash)),
          ),
        ),
      )
      .run()
      .pipe(Effect.orDie)
  }
})

// Callers already inside a transaction (such as SessionProjector) must use this directly because
// Cloudflare Durable Object SQLite rejects nested transactions.
const deletePersistedInTx = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID) {
  yield* db
    .delete(CodeModeReplSessionTable)
    .where(eq(CodeModeReplSessionTable.session_id, sessionID))
    .run()
    .pipe(Effect.orDie)
  const released = yield* db
    .delete(CodeModeReplBlobRefTable)
    .where(eq(CodeModeReplBlobRefTable.session_id, sessionID))
    .returning({ hash: CodeModeReplBlobRefTable.hash })
    .all()
    .pipe(Effect.orDie)
  if (released.length > 0)
    yield* deleteOrphanBlobs(
      db,
      released.map((row) => row.hash),
    )
})

const deletePersisted = (db: DB, sessionID: SessionSchema.ID) =>
  db.transaction((tx) => deletePersistedInTx(tx as unknown as DB, sessionID)).pipe(Effect.orDie)

const clearPersistedIfIdle = (
  db: DB | undefined,
  lock: SessionLock,
  sessionID: SessionSchema.ID,
): Effect.Effect<"cleared" | "busy"> =>
  Effect.gen(function* () {
    if (lock.liveEntries.size > 0) return "busy" as const
    if (db !== undefined) yield* deletePersisted(db, sessionID)
    return "cleared" as const
  })

const unloadCold = (entry: WarmEntry) =>
  Effect.gen(function* () {
    const items = entry.session.bindings()
    entry.cellCounter = Math.max(entry.cellCounter + 1, maxLastCell(items))
    const cutoff = entry.cellCounter - UNLOAD_AFTER_CELLS
    const stale = items
      .filter(
        (item) =>
          item.loaded &&
          !isUntouchedGlobalThis(item) &&
          (item.sizeHint >= UNLOAD_IMMEDIATE_SIZE_HINT ||
            (entry.cellCounter > UNLOAD_AFTER_CELLS && item.lastCell <= cutoff)),
      )
      .map((item) => item.name)
    if (stale.length === 0) return
    yield* entry.session.unload(stale).pipe(Effect.ignore)
  })

const saveRow = Effect.fnUntraced(function* (
  db: DB,
  input: {
    readonly sessionID: SessionSchema.ID
    readonly modeKey: string
    readonly build: string
    readonly visibleSeq: number
    readonly raw: Uint8Array
    readonly bindings: ReadonlyArray<CodeMode.SessionBinding>
    readonly store: TrackedStore
    readonly now: number
  },
) {
  const compressed = compress(input.raw)
  const metadata = { mode: input.modeKey, build: input.build }
  const nextKeys = new Set(input.bindings.flatMap((item) => (item.storeKey === undefined ? [] : [item.storeKey])))
  const stagedBlobs: Array<{ readonly hash: string; readonly bytes: number; readonly data: Buffer }> = []
  for (const [hash, blob] of input.store.pending) {
    if (nextKeys.has(hash)) stagedBlobs.push({ hash, bytes: blob.bytes, data: blob.data })
  }
  yield* db
    .transaction(
      Effect.fnUntraced(function* (tx) {
        for (const batch of DatabaseBatch.batches(stagedBlobs, 3)) {
          yield* tx.insert(CodeModeReplBlobTable).values(batch).onConflictDoNothing().run().pipe(Effect.orDie)
        }

        yield* tx
          .insert(CodeModeReplSessionTable)
          .values({
            session_id: input.sessionID,
            visible_seq: input.visibleSeq,
            root_blob: compressed,
            bytes: input.raw.byteLength,
            metadata,
            time_updated: input.now,
          })
          .onConflictDoUpdate({
            target: CodeModeReplSessionTable.session_id,
            set: {
              visible_seq: sql`MAX(${CodeModeReplSessionTable.visible_seq}, ${input.visibleSeq})`,
              root_blob: compressed,
              bytes: input.raw.byteLength,
              metadata,
              time_updated: input.now,
            },
          })
          .run()
          .pipe(Effect.orDie)

        const prevKeys =
          input.store.committedRefs ??
          new Set(
            (yield* tx
              .select({ hash: CodeModeReplBlobRefTable.hash })
              .from(CodeModeReplBlobRefTable)
              .where(eq(CodeModeReplBlobRefTable.session_id, input.sessionID))
              .all()
              .pipe(Effect.orDie)).map((row) => row.hash),
          )
        const added = [...nextKeys].filter((hash) => !prevKeys.has(hash))
        const removed = [...prevKeys].filter((hash) => !nextKeys.has(hash))

        for (const batch of DatabaseBatch.batches(added, 2)) {
          yield* tx
            .insert(CodeModeReplBlobRefTable)
            .values(batch.map((hash) => ({ session_id: input.sessionID, hash })))
            .onConflictDoNothing()
            .run()
            .pipe(Effect.orDie)
        }
        for (const batch of DatabaseBatch.batches(removed, 1, 1)) {
          yield* tx
            .delete(CodeModeReplBlobRefTable)
            .where(
              and(
                eq(CodeModeReplBlobRefTable.session_id, input.sessionID),
                inArray(CodeModeReplBlobRefTable.hash, batch),
              ),
            )
            .run()
            .pipe(Effect.orDie)
        }
        if (removed.length > 0) yield* deleteOrphanBlobs(tx as unknown as DB, removed)
      }),
    )
    .pipe(Effect.orDie)
  input.store.pending.clear()
  input.store.committedRefs = nextKeys
  return WARM_SESSION_OVERHEAD_BYTES + input.raw.byteLength
})

const flushPendingBlobs = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID, entry: WarmEntry) {
  if (entry.store.pending.size === 0) return
  const liveKeys = new Set(
    entry.session.bindings().flatMap((item) => (item.storeKey === undefined ? [] : [item.storeKey])),
  )
  const staged: Array<{ readonly hash: string; readonly bytes: number; readonly data: Buffer }> = []
  for (const [hash, blob] of entry.store.pending) {
    if (liveKeys.has(hash)) staged.push({ hash, bytes: blob.bytes, data: blob.data })
  }
  if (staged.length === 0) {
    entry.store.pending.clear()
    return
  }
  yield* db
    .transaction(
      Effect.fnUntraced(function* (tx) {
        for (const batch of DatabaseBatch.batches(staged, 3)) {
          yield* tx.insert(CodeModeReplBlobTable).values(batch).onConflictDoNothing().run().pipe(Effect.orDie)
        }
        for (const batch of DatabaseBatch.batches(staged, 2)) {
          yield* tx
            .insert(CodeModeReplBlobRefTable)
            .values(batch.map((blob) => ({ session_id: sessionID, hash: blob.hash })))
            .onConflictDoNothing()
            .run()
            .pipe(Effect.orDie)
        }
      }),
    )
    .pipe(Effect.orDie)
  entry.store.pending.clear()
  // Mark cache unknown so the next commit reconciles refs after a handoff or discarded suspend.
  entry.store.committedRefs = undefined
})

/** Builds an isolated, scoped Code Mode REPL cache with a Clock-driven idle eviction fiber. */
export const make = Effect.gen(function* () {
  const clock = yield* Clock.Clock
  const warm = new Map<SessionSchema.ID, WarmEntry>()
  const locks = new Map<SessionSchema.ID, SessionLock>()
  // Run IDs marked background before entering managedProgram; only exposed by backgroundRuns for real REPL runs.
  const pendingBackground = new Set<string>()
  // Consecutive failed restores per session in this process; a row is discarded once they reach MAX_RESTORE_ATTEMPTS.
  const failedRestores = new Map<SessionSchema.ID, number>()
  const wake = yield* Queue.sliding<void>(1)

  const nowMs = () => clock.currentTimeMillisUnsafe()
  const notifySweep = () => {
    Queue.offerUnsafe(wake, undefined)
  }

  const makeWarmEntry = (init: {
    readonly session: CodeMode.Session<never>
    readonly runtime: unknown
    readonly modeKey: string
    readonly store: TrackedStore
    readonly db: DB | undefined
    readonly location?: string | undefined
    readonly subagent?: boolean | undefined
    readonly bytes: number
    readonly cellCounter: number
    readonly epoch: number
    readonly dirty?: boolean
    readonly persisted?: boolean
    readonly maxVisibleSeq?: number
    readonly notice?: string | undefined
  }): WarmEntry => ({
    session: init.session,
    runtime: init.runtime,
    modeKey: init.modeKey,
    store: init.store,
    db: init.db,
    location: init.location,
    subagent: init.subagent ?? false,
    lastUsedAt: nowMs(),
    runs: new Map(),
    pendingMessageIDs: new Set(),
    bytes: init.bytes,
    cellCounter: init.cellCounter,
    epoch: init.epoch,
    dirty: init.dirty ?? false,
    persisted: init.persisted ?? false,
    maxVisibleSeq: init.maxVisibleSeq ?? 0,
    committing: 0,
    notice: init.notice,
    suspendState: { _tag: "Live" },
  })

  const lockFor = (sessionID: SessionSchema.ID): SessionLock => {
    const existing = locks.get(sessionID)
    if (existing !== undefined) return existing
    const created: SessionLock = {
      semaphore: Semaphore.makeUnsafe(1),
      liveEntries: new Set(),
      consumedHashes: new Set(),
      pendingRuns: new Set(),
      pendingDroppedRuns: new Map(),
      acquiring: 0,
      epoch: 0,
    }
    locks.set(sessionID, created)
    return created
  }

  const isWarmEvictable = (id: SessionSchema.ID, entry: WarmEntry): boolean => {
    const lock = locks.get(id)
    return !entryBusy(entry) && (lock === undefined || lock.acquiring === 0)
  }

  const dropLockIfIdle = (sessionID: SessionSchema.ID, lock: SessionLock | undefined) => {
    if (lock === undefined) return
    if (
      lock.acquiring === 0 &&
      lock.liveEntries.size === 0 &&
      lock.pendingRuns.size === 0 &&
      lock.pendingDroppedRuns.size === 0 &&
      !warm.has(sessionID)
    ) {
      locks.delete(sessionID)
    }
  }

  const detachEntryIfIdle = (lock: SessionLock, entry: WarmEntry) => {
    if (!entryBusy(entry)) lock.liveEntries.delete(entry)
  }

  const touchWarm = (sessionID: SessionSchema.ID, entry: WarmEntry) => {
    entry.lastUsedAt = nowMs()
    warm.delete(sessionID)
    warm.set(sessionID, entry)
  }

  const evictWarmWhere = (predicate: (id: SessionSchema.ID, entry: WarmEntry) => boolean): number => {
    let evicted = 0
    for (const [id, entry] of [...warm.entries()]) {
      if (!isWarmEvictable(id, entry) || !predicate(id, entry)) continue
      warm.delete(id)
      dropLockIfIdle(id, locks.get(id))
      evicted++
    }
    return evicted
  }

  const evictExpired = (now: number, keep?: SessionSchema.ID): number =>
    evictWarmWhere((id, entry) => id !== keep && now - entry.lastUsedAt >= idleTtlMs(entry))

  const nextExpiryAt = (): number | undefined => {
    let nextAt: number | undefined
    for (const [id, entry] of warm) {
      if (!isWarmEvictable(id, entry)) continue
      const due = entry.lastUsedAt + idleTtlMs(entry)
      if (nextAt === undefined || due < nextAt) nextAt = due
    }
    return nextAt
  }

  const evictIfNeeded = (keep: SessionSchema.ID) => {
    const now = nowMs()
    evictExpired(now, keep)
    let totalBytes = 0
    for (const entry of warm.values()) totalBytes += entry.bytes
    evictWarmWhere((id, entry) => {
      if (warm.size <= MAX_WARM_SESSIONS && totalBytes <= MAX_WARM_BYTES) return false
      if (id === keep) return false
      // Completed idle entries were already checkpointed; cancelled cells may stay uncheckpointed within the cap.
      totalBytes -= entry.bytes
      return true
    })
    notifySweep()
  }

  // Sleep until the earliest idle entry expires (or wake immediately when an earlier entry finishes).
  // Stays completely parked on Queue.take when warm has no idle entries.
  yield* Effect.gen(function* () {
    while (true) {
      yield* Queue.clear(wake)
      const nextAt = nextExpiryAt()
      if (nextAt === undefined) {
        yield* Queue.take(wake)
        continue
      }
      const waitMs = nextAt - nowMs()
      if (waitMs > 0) {
        yield* Effect.raceFirst(Effect.sleep(Duration.millis(waitMs)), Queue.take(wake))
        continue
      }
      evictExpired(nowMs())
    }
  }).pipe(Effect.forkScoped({ startImmediately: true }))

  yield* Effect.addFinalizer(() =>
    Effect.sync(() => {
      warm.clear()
      locks.clear()
      pendingBackground.clear()
    }),
  )

  const sweepIdle = (now = nowMs()): number => {
    const evicted = evictExpired(now)
    notifySweep()
    return evicted
  }

  const forgetLocation = (ref: Location.Ref): number => {
    const target = locationKey(ref)
    const evicted = evictWarmWhere((_, entry) => entry.location === target)
    notifySweep()
    return evicted
  }

  const forget = (sessionID: SessionSchema.ID) => {
    const current = warm.get(sessionID)
    warm.delete(sessionID)
    const lock = locks.get(sessionID)
    if (lock !== undefined) {
      lock.epoch++
      lock.pendingDroppedRuns.clear()
      if (current !== undefined) {
        current.resumed = undefined
        detachEntryIfIdle(lock, current)
      }
      dropLockIfIdle(sessionID, lock)
    }
    notifySweep()
  }

  const markBackground = (sessionID: SessionSchema.ID, runID: string) => {
    const lock = locks.get(sessionID)
    if (lock !== undefined) {
      for (const entry of lock.liveEntries) {
        if (entry.runs.has(runID)) {
          entry.runs.set(runID, "bg")
          pendingBackground.delete(runID)
          return
        }
      }
    }
    pendingBackground.add(runID)
  }

  const unmarkBackground = (runID: string) => {
    pendingBackground.delete(runID)
  }

  const backgroundRuns = (sessionID: SessionSchema.ID): ReadonlyArray<string> => {
    const lock = locks.get(sessionID)
    if (lock === undefined) return []
    const ids = new Set<string>()
    for (const id of lock.pendingRuns) if (pendingBackground.has(id)) ids.add(id)
    for (const entry of lock.liveEntries) {
      for (const [id, role] of entry.runs) if (role === "bg") ids.add(id)
    }
    return [...ids]
  }

  const activeRuns = (sessionID: SessionSchema.ID, runID?: string): ReadonlyArray<string> => {
    const lock = locks.get(sessionID)
    if (lock === undefined) return []
    if (runID !== undefined) {
      for (const entry of lock.liveEntries) {
        if (entry.runs.has(runID)) return [...entry.runs.keys()]
      }
      return []
    }
    const ids: Array<string> = []
    for (const entry of lock.liveEntries) for (const id of entry.runs.keys()) ids.push(id)
    return ids
  }

  const commitEntry = Effect.fnUntraced(function* (input: {
    readonly lock: SessionLock
    readonly sessionID: SessionSchema.ID
    readonly entry: WarmEntry
  }) {
    const entry = input.entry
    const isCurrent = () =>
      input.lock.epoch === entry.epoch && warm.get(input.sessionID) === entry && !isSuspended(entry)
    if (!isCurrent()) return
    if (entry.db !== undefined) {
      yield* unloadCold(entry)
      if (!isCurrent()) return
    }
    const snapshot = yield* entry.session.save().pipe(Effect.exit)
    if (!isCurrent()) return
    if (Exit.isFailure(snapshot)) {
      yield* Effect.logWarning("failed to capture Code Mode REPL snapshot", {
        sessionID: input.sessionID,
        cause: String(snapshot.cause),
      })
      if (isCurrent()) touchWarm(input.sessionID, entry)
      evictIfNeeded(input.sessionID)
      return
    }
    const raw = CodeMode.toBytes(snapshot.value)
    if (entry.db === undefined) {
      entry.bytes = WARM_SESSION_OVERHEAD_BYTES + raw.byteLength
      entry.dirty = false
      entry.pendingMessageIDs.clear()
      if (isCurrent()) touchWarm(input.sessionID, entry)
      evictIfNeeded(input.sessionID)
      return
    }
    const db = entry.db
    const persisted = yield* Effect.gen(function* () {
      let visibleSeq = entry.maxVisibleSeq
      for (const batch of DatabaseBatch.batches([...entry.pendingMessageIDs], 1, 1)) {
        const rows = yield* db
          .select({ seq: SessionMessageTable.seq })
          .from(SessionMessageTable)
          .where(and(eq(SessionMessageTable.session_id, input.sessionID), inArray(SessionMessageTable.id, batch)))
          .all()
          .pipe(Effect.orDie)
        for (const row of rows) if (row.seq > visibleSeq) visibleSeq = row.seq
      }
      if (!isCurrent()) return undefined
      const bytes = yield* saveRow(db, {
        sessionID: input.sessionID,
        modeKey: entry.modeKey,
        build: snapshot.value.header.build,
        visibleSeq,
        raw,
        bindings: entry.session.bindings(),
        store: entry.store,
        now: nowMs(),
      })
      return { bytes, visibleSeq }
    }).pipe(Effect.exit)
    if (Exit.isSuccess(persisted)) {
      if (persisted.value === undefined) return
      entry.maxVisibleSeq = persisted.value.visibleSeq
      entry.bytes = persisted.value.bytes
      entry.persisted = true
      entry.dirty = false
      entry.pendingMessageIDs.clear()
    }
    if (Exit.isFailure(persisted)) {
      yield* Effect.logWarning("failed to persist Code Mode REPL snapshot", {
        sessionID: input.sessionID,
        bytes: raw.byteLength,
        cause: String(persisted.cause),
      })
    }
    if (isCurrent()) touchWarm(input.sessionID, entry)
    evictIfNeeded(input.sessionID)
  })

  const commitEntryIfIdle = (lock: SessionLock, sessionID: SessionSchema.ID, entry: WarmEntry): Effect.Effect<void> =>
    Effect.suspend(() => {
      entry.committing++
      return lock.semaphore
        .withPermit(
          Effect.gen(function* () {
            if (
              lock.epoch !== entry.epoch ||
              entry.runs.size > 0 ||
              entry.resumed !== undefined ||
              isSuspended(entry) ||
              warm.get(sessionID) !== entry ||
              !entry.dirty
            ) {
              return
            }
            yield* commitEntry({ lock, sessionID, entry })
          }),
        )
        .pipe(
          Effect.ensuring(
            Effect.sync(() => {
              entry.committing--
              detachEntryIfIdle(lock, entry)
              dropLockIfIdle(sessionID, lock)
            }),
          ),
        )
    })

  const flushSuspendedOnce = (sessionID: SessionSchema.ID, entry: WarmEntry): Effect.Effect<void> => {
    if (entry.flushing !== undefined) return entry.flushing
    const gate = Deferred.makeUnsafe<void>()
    const effect = Deferred.await(gate)
    entry.flushing = effect
    return Effect.gen(function* () {
      if (warm.get(sessionID) === entry) warm.delete(sessionID)
      entry.resumed = undefined
      if (entry.db !== undefined) yield* flushPendingBlobs(entry.db, sessionID, entry)
    }).pipe(
      Effect.uninterruptible,
      Effect.onExit((exit) =>
        Effect.suspend(() => {
          if (Exit.isFailure(exit) && entry.flushing === effect) entry.flushing = undefined
          return Deferred.done(gate, exit)
        }),
      ),
    )
  }

  const suspendEntryOnce = (
    sessionID: SessionSchema.ID,
    entry: WarmEntry,
    options: CodeMode.SuspendOptions | undefined,
  ): Effect.Effect<CodeMode.Suspended, CodeMode.SuspendError> => {
    if (entry.suspendState._tag === "Suspending") return entry.suspendState.shared
    if (entry.suspendState._tag === "Suspended" && entry.suspendState.shared !== undefined) {
      return entry.suspendState.shared
    }
    const gate = Deferred.makeUnsafe<CodeMode.Suspended, CodeMode.SuspendError>()
    const shared = Deferred.await(gate)
    entry.suspendState = { _tag: "Suspending", shared }
    const wasWarm = warm.get(sessionID) === entry
    let vmSuspended = false
    return Effect.suspend(() => {
      // Detach from warm before session.suspend() starts so concurrent program() calls cannot pick it up.
      if (warm.get(sessionID) === entry) warm.delete(sessionID)
      return entry.session.suspend(options)
    }).pipe(
      Effect.tap(() => {
        vmSuspended = true
        return flushSuspendedOnce(sessionID, entry)
      }),
      Effect.onExit((exit) =>
        Effect.suspend(() => {
          if (Exit.isSuccess(exit) || vmSuspended) {
            entry.suspendState = { _tag: "Suspended", shared }
            return Deferred.done(gate, exit)
          }
          if (entry.suspendState._tag === "Suspending" && entry.suspendState.shared === shared) {
            entry.suspendState = { _tag: "Live" }
          }
          const lock = locks.get(sessionID)
          if (wasWarm && lock !== undefined && lock.epoch === entry.epoch && !warm.has(sessionID)) {
            touchWarm(sessionID, entry)
          }
          return Deferred.done(gate, exit)
        }),
      ),
    )
  }

  const dropResumed = (sessionID: SessionSchema.ID, runID: string, snapshotBytes?: Uint8Array): Effect.Effect<void> =>
    Effect.gen(function* () {
      const lock = locks.get(sessionID)
      let target:
        | { readonly entry: WarmEntry; readonly program: CodeMode.Program<never, CodeMode.SnapshotError> }
        | undefined
      if (lock !== undefined) {
        for (const entry of lock.liveEntries) {
          const program = entry.resumed?.programs.get(runID)
          if (program === undefined) continue
          entry.resumed!.programs.delete(runID)
          if (entry.resumed!.programs.size === 0) entry.resumed = undefined
          target = { entry, program }
          break
        }
      }
      if (target === undefined) {
        if (snapshotBytes !== undefined && isSuspendedSession(snapshotBytes)) {
          const targetLock = lockFor(sessionID)
          const hash = sha256(snapshotBytes)
          if (!targetLock.consumedHashes.has(hash)) {
            const pending = targetLock.pendingDroppedRuns.get(hash) ?? new Set<string>()
            pending.add(runID)
            targetLock.pendingDroppedRuns.set(hash, pending)
          }
        }
        return
      }
      yield* cancelProgram(target.program)
      const entry = target.entry
      if (entry.resumed === undefined && entry.runs.size === 0 && entry.dirty && !isSuspended(entry)) {
        yield* commitEntryIfIdle(lock!, sessionID, entry)
      }
      detachEntryIfIdle(lock!, entry)
      dropLockIfIdle(sessionID, lock!)
      evictIfNeeded(sessionID)
    }).pipe(Effect.uninterruptible)

  const isEmpty = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID) {
    const lock = locks.get(sessionID)
    if (lock !== undefined && (lock.acquiring > 0 || lock.liveEntries.size > 0)) return false
    const cached = warm.get(sessionID)
    // Without a database the warm interpreter is the only copy of the state.
    if (cached !== undefined && (entryBusy(cached) || cached.persisted || cached.dirty || cached.db === undefined)) {
      return false
    }
    const where = eq(CodeModeReplSessionTable.session_id, sessionID)
    const row = yield* db
      .select({ metadata: CodeModeReplSessionTable.metadata })
      .from(CodeModeReplSessionTable)
      .where(where)
      .get()
      .pipe(Effect.orDie)
    if (row === undefined) return true
    // A row this build could restore stays non-empty even when restoring it fails for now: it is kept and retried.
    const build =
      row.metadata?.build ??
      (yield* db
        .select({ root: CodeModeReplSessionTable.root_blob })
        .from(CodeModeReplSessionTable)
        .where(where)
        .get()
        .pipe(
          Effect.orDie,
          Effect.map((blob) => blob && headerBuild(blob.root)),
        ))
    return build !== undefined && build !== currentBuildId()
  })

  const releaseSession = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID) {
    forget(sessionID)
    yield* deletePersistedInTx(db, sessionID)
  })

  const releaseFrom = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID, seq: number) {
    forget(sessionID)
    const row = yield* db
      .select({ visible_seq: CodeModeReplSessionTable.visible_seq })
      .from(CodeModeReplSessionTable)
      .where(eq(CodeModeReplSessionTable.session_id, sessionID))
      .get()
      .pipe(Effect.orDie)
    if (row === undefined || row.visible_seq < seq) return
    yield* deletePersistedInTx(db, sessionID)
  })

  const fork = Effect.fnUntraced(function* (
    db: DB,
    sourceID: SessionSchema.ID,
    targetID: SessionSchema.ID,
    throughSeq: number | undefined,
  ) {
    if (throughSeq === undefined) return
    forget(targetID)
    const row = yield* db
      .select()
      .from(CodeModeReplSessionTable)
      .where(eq(CodeModeReplSessionTable.session_id, sourceID))
      .get()
      .pipe(Effect.orDie)
    if (row === undefined || row.visible_seq > throughSeq) return
    if (sourceID === targetID) return
    yield* deletePersistedInTx(db, targetID)
    yield* db
      .insert(CodeModeReplSessionTable)
      .values({ ...row, session_id: targetID })
      .onConflictDoUpdate({
        target: CodeModeReplSessionTable.session_id,
        set: {
          visible_seq: row.visible_seq,
          root_blob: row.root_blob,
          bytes: row.bytes,
          metadata: row.metadata,
          time_updated: row.time_updated,
        },
      })
      .run()
      .pipe(Effect.orDie)
    const refs = yield* db
      .select({ hash: CodeModeReplBlobRefTable.hash })
      .from(CodeModeReplBlobRefTable)
      .where(eq(CodeModeReplBlobRefTable.session_id, sourceID))
      .all()
      .pipe(Effect.orDie)
    for (const batch of DatabaseBatch.batches(refs, 2)) {
      yield* db
        .insert(CodeModeReplBlobRefTable)
        .values(batch.map((ref) => ({ session_id: targetID, hash: ref.hash })))
        .onConflictDoNothing()
        .run()
        .pipe(Effect.orDie)
    }
  })

  const managedProgram = <R>(input: {
    readonly db: DB | undefined
    readonly sessionID: SessionSchema.ID
    readonly messageID: SessionMessage.ID | undefined
    readonly runID: string
    readonly modeKey: string
    readonly onParseError?: (error: CodeMode.Diagnostic) => CodeMode.Diagnostic
    readonly prepare: (lock: SessionLock, startEpoch: number) => Effect.Effect<ActiveCell<R>, CodeMode.SnapshotError>
  }): CodeMode.Program<R, CodeMode.SnapshotError> => {
    const started = Deferred.makeUnsafe<ActiveCell<R>, CodeMode.SuspendError>()
    const formatOutcome = (raw: CodeMode.Outcome): CodeMode.Outcome =>
      raw.ok === false && input.onParseError !== undefined ? { ...raw, error: input.onParseError(raw.error) } : raw
    let finishedOutcome: CodeMode.Outcome | undefined
    const currentOutcome = () => finishedOutcome

    return {
      run: () =>
        Effect.scoped(
          Effect.gen(function* () {
            const lock = lockFor(input.sessionID)
            let blobFailed = false

            // Acquire a scoped run lease: release runs exactly once on completion, error, or interruption.
            const active = yield* Effect.acquireRelease(
              Effect.acquireUseRelease(
                Effect.sync(() => {
                  lock.acquiring++
                  lock.pendingRuns.add(input.runID)
                }),
                () =>
                  lock.semaphore.withPermit(
                    Effect.gen(function* () {
                      const prepared = yield* input
                        .prepare(lock, lock.epoch)
                        .pipe(
                          Effect.tapError(() =>
                            Deferred.fail(
                              started,
                              new CodeMode.SuspendError({ message: "The REPL cell did not start.", running: [] }),
                            ),
                          ),
                        )
                      lock.liveEntries.add(prepared.entry)
                      lock.pendingRuns.delete(input.runID)
                      const role: RunRole = pendingBackground.delete(input.runID) ? "bg" : "fg"
                      prepared.entry.runs.set(input.runID, role)
                      return prepared
                    }),
                  ),
                (_, exit) =>
                  Effect.sync(() => {
                    if (Exit.isFailure(exit)) {
                      Deferred.doneUnsafe(
                        started,
                        Exit.fail(new CodeMode.SuspendError({ message: "The REPL cell did not start.", running: [] })),
                      )
                    }
                    lock.acquiring--
                    lock.pendingRuns.delete(input.runID)
                    dropLockIfIdle(input.sessionID, lock)
                  }),
              ),
              (lease) =>
                Effect.suspend(() => {
                  const entry = lease.entry
                  pendingBackground.delete(input.runID)
                  entry.runs.delete(input.runID)
                  const invalidated = blobFailed || lock.epoch !== entry.epoch
                  if (invalidated && entry.runs.size === 0) {
                    if (warm.get(input.sessionID) === entry) warm.delete(input.sessionID)
                    entry.store.pending.clear()
                  }
                  const needsCommit =
                    !invalidated &&
                    entry.dirty &&
                    entry.suspendState._tag === "Live" &&
                    entry.runs.size === 0 &&
                    entry.resumed === undefined &&
                    warm.get(input.sessionID) === entry
                  const flush = needsCommit ? commitEntryIfIdle(lock, input.sessionID, entry) : Effect.void
                  return Deferred.fail(
                    started,
                    new CodeMode.SuspendError({ message: "The REPL cell ended before starting.", running: [] }),
                  ).pipe(
                    Effect.andThen(flush),
                    Effect.ensuring(
                      Effect.sync(() => {
                        if (
                          entry.runs.size === 0 &&
                          entry.resumed === undefined &&
                          entry.suspendState._tag === "Suspended"
                        ) {
                          entry.suspendState = { _tag: "Suspended" }
                        }
                        if (!entryBusy(entry)) entry.lastUsedAt = nowMs()
                        detachEntryIfIdle(lock, entry)
                        dropLockIfIdle(input.sessionID, lock)
                        evictIfNeeded(input.sessionID)
                      }),
                    ),
                  )
                }),
            )

            const cellFiber = yield* active.cell.run().pipe(
              Effect.catch((error) =>
                Effect.gen(function* () {
                  blobFailed = true
                  // Keep the saved row: the next call restores it again instead of starting empty.
                  yield* lock.semaphore.withPermit(
                    Effect.sync(() => {
                      if (lock.epoch !== active.entry.epoch) return
                      lock.epoch++
                      if (warm.get(input.sessionID) === active.entry) warm.delete(input.sessionID)
                      active.entry.resumed = undefined
                    }),
                  )
                  return {
                    ok: false as const,
                    error: { kind: "ExecutionFailure" as const, message: error.message },
                    toolCalls: [],
                  }
                }),
              ),
              Effect.forkScoped,
            )
            // Let cell.run() enter psychoscript's prepareCell() synchronously before suspend() observes `started`.
            yield* Effect.yieldNow
            yield* Deferred.succeed(started, active)
            const rawOutcome: CodeMode.Outcome = yield* Fiber.join(cellFiber)

            if (rawOutcome.ok === "suspended") {
              yield* flushSuspendedOnce(input.sessionID, active.entry)
              finishedOutcome = rawOutcome
              return rawOutcome
            }

            const formatted = formatOutcome(rawOutcome)
            const notice = active.entry.notice
            // Report a restore notice once; later calls on a cached VM after a discard shouldn't repeat it.
            active.entry.notice = undefined
            const outcome =
              notice === undefined || formatted.ok === "suspended"
                ? formatted
                : { ...formatted, logs: [notice, ...(formatted.logs ?? [])] }
            finishedOutcome = outcome
            // Compile/parse failures stop in psychoscript's prepareCell before any JS executes or bindings change;
            // runtime SyntaxErrors (e.g. JSON.parse, new RegExp) and UnsupportedSyntax carry other kinds and still persist.
            const failedBeforeRun =
              rawOutcome.ok === false &&
              rawOutcome.error.kind === "ParseError" &&
              rawOutcome.toolCalls.length === 0 &&
              rawOutcome.logs === undefined
            if (!blobFailed && !failedBeforeRun && lock.epoch === active.entry.epoch) {
              active.entry.dirty = true
              if (input.messageID !== undefined) active.entry.pendingMessageIDs.add(input.messageID)
            }
            return outcome
          }),
        ),
      suspend: (options) =>
        Effect.gen(function* () {
          if (finishedOutcome !== undefined) return finishedOutcome
          const active = yield* Deferred.await(started)
          if (finishedOutcome !== undefined) return finishedOutcome
          if (!active.entry.runs.has(input.runID)) {
            const outcome = yield* active.cell.suspend(options)
            if (outcome.ok === "suspended") {
              yield* flushSuspendedOnce(input.sessionID, active.entry)
              return outcome
            }
            return formatOutcome(outcome)
          }
          const suspended = yield* suspendEntryOnce(input.sessionID, active.entry, options)
          const settled = currentOutcome()
          if (settled !== undefined && settled.ok !== "suspended") return settled
          if (!snapshotContainsRun(suspended.state, input.runID)) {
            const own = yield* active.cell.suspend(options)
            return own.ok === "suspended" ? own : formatOutcome(own)
          }
          return suspended
        }),
    }
  }

  const program = <R>(input: ProgramInput<R>): CodeMode.Program<R, CodeMode.SnapshotError> =>
    managedProgram({
      db: input.db,
      sessionID: input.sessionID,
      messageID: input.messageID,
      runID: input.runID,
      modeKey: input.modeKey,
      onParseError: input.onParseError,
      prepare: (lock, initialEpoch) =>
        Effect.gen(function* () {
          let epoch = initialEpoch
          const loc = input.location === undefined ? undefined : locationKey(input.location)
          const acquire = Effect.gen(function* () {
            const cached = warm.get(input.sessionID)
            if (cached !== undefined && cached.epoch === epoch && cached.suspendState._tag === "Live") {
              if (loc !== undefined) cached.location = loc
              if (input.subagent !== undefined) cached.subagent = input.subagent
              if (cached.runtime === input.runtime && cached.modeKey === input.modeKey) return cached
              if (cached.modeKey === input.modeKey && entryBusy(cached)) {
                // Defer runtime swap while another cell is actively running on this interpreter.
                return cached
              }
              if (!entryBusy(cached)) {
                // Tool inventory or mode changed (e.g. MCP added/removed): transfer state onto the new runtime.
                yield* cached.session.unload().pipe(Effect.ignore)
                const saved = yield* cached.session.save().pipe(Effect.option)
                if (saved._tag === "Some") {
                  cached.store.readError = undefined
                  const restored = yield* input.runtime.experimental
                    .restore(saved.value, { extensions: input.extensions, store: cached.store.store })
                    .pipe(Effect.result)
                  if (restored._tag === "Success") {
                    const next = makeWarmEntry({
                      session: restored.success as unknown as CodeMode.Session<never>,
                      runtime: input.runtime,
                      modeKey: input.modeKey,
                      store: cached.store,
                      db: input.db,
                      location: loc ?? cached.location,
                      subagent: input.subagent ?? cached.subagent,
                      bytes: cached.bytes,
                      cellCounter: cached.cellCounter,
                      epoch,
                      dirty: cached.dirty,
                      persisted: cached.persisted,
                      maxVisibleSeq: cached.maxVisibleSeq,
                    })
                    for (const id of cached.pendingMessageIDs) next.pendingMessageIDs.add(id)
                    touchWarm(input.sessionID, next)
                    return next
                  }
                  if (cached.store.readError !== undefined) {
                    yield* Effect.logWarning("failed to read Code Mode REPL blob during runtime swap", {
                      sessionID: input.sessionID,
                      cause: String(cached.store.readError),
                    })
                    return yield* Effect.fail(restored.failure)
                  }
                }
              }
              warm.delete(input.sessionID)
              cached.resumed = undefined
              detachEntryIfIdle(lock, cached)
              epoch = ++lock.epoch
            }

            let clearedState: "cleared" | "busy" = "cleared"
            let notice: string | undefined
            let keepRow = false
            if (input.db !== undefined) {
              const row = yield* input.db
                .select()
                .from(CodeModeReplSessionTable)
                .where(eq(CodeModeReplSessionTable.session_id, input.sessionID))
                .get()
                .pipe(Effect.orDie)
              if (row !== undefined) {
                const tracked = makeStore(input.db, undefined)
                const build = row.metadata?.build ?? headerBuild(row.root_blob)
                // Only a row from another build is discarded; the next save records this build and mode.
                const incompatible = build !== undefined && build !== currentBuildId()
                const restored = incompatible
                  ? undefined
                  : yield* Effect.try({
                      try: () => decompress(row.root_blob),
                      catch: () => new CodeMode.SnapshotError("The saved REPL snapshot is unreadable."),
                    }).pipe(
                      Effect.flatMap((raw) =>
                        input.runtime.experimental.restore(raw, { extensions: input.extensions, store: tracked.store }),
                      ),
                      Effect.result,
                    )
                if (restored !== undefined && restored._tag === "Success") {
                  failedRestores.delete(input.sessionID)
                  const session = restored.success as unknown as CodeMode.Session<never>
                  yield* seedGlobalThis(session)
                  const next = makeWarmEntry({
                    session,
                    runtime: input.runtime,
                    modeKey: input.modeKey,
                    store: tracked,
                    db: input.db,
                    location: loc,
                    subagent: input.subagent,
                    bytes: WARM_SESSION_OVERHEAD_BYTES + row.bytes,
                    cellCounter: maxLastCell(session.bindings()),
                    epoch,
                    persisted: true,
                    maxVisibleSeq: row.visible_seq,
                  })
                  touchWarm(input.sessionID, next)
                  return next
                }
                if (restored !== undefined && tracked.readError !== undefined) {
                  yield* Effect.logWarning("failed to read Code Mode REPL blob during restore", {
                    sessionID: input.sessionID,
                    cause: String(tracked.readError),
                  })
                  return yield* Effect.fail(restored.failure)
                }
                const attempts = (failedRestores.get(input.sessionID) ?? 0) + 1
                keepRow = restored !== undefined && attempts < MAX_RESTORE_ATTEMPTS
                if (keepRow) failedRestores.set(input.sessionID, attempts)
                if (!keepRow) {
                  failedRestores.delete(input.sessionID)
                  clearedState = yield* clearPersistedIfIdle(input.db, lock, input.sessionID)
                }
                if (restored !== undefined) {
                  notice = keepRow
                    ? `The saved REPL state could not be restored (${restored.failure.message}), so this call ran in an empty REPL and nothing it defined is kept. The saved state is unchanged; the next execute call tries to restore it again.`
                    : `The saved REPL state could not be restored after ${MAX_RESTORE_ATTEMPTS} attempts (${restored.failure.message}), so it was discarded: variables, functions, and classes from earlier execute calls are gone. This REPL starts empty and saves again.`
                }
              }
            }

            // When older-epoch rows may still remain in SQLite, pass undefined so the next save queries and prunes them.
            const tracked = makeStore(input.db, clearedState === "cleared" ? new Set() : undefined)
            const session = input.runtime.experimental.session(undefined, {
              extensions: input.extensions,
              runId: input.runID,
              store: tracked.store,
            }) as unknown as CodeMode.Session<never>
            yield* seedGlobalThis(session)
            const fresh = makeWarmEntry({
              session,
              runtime: input.runtime,
              modeKey: input.modeKey,
              store: tracked,
              db: input.db,
              location: loc,
              subagent: input.subagent,
              bytes: WARM_SESSION_OVERHEAD_BYTES,
              cellCounter: 0,
              epoch,
              notice,
            })
            // Leave a VM that stands in for a kept row uncached so it never saves over it and the next call retries.
            if (!keepRow) touchWarm(input.sessionID, fresh)
            return fresh
          })

          const entry = yield* acquire
          evictIfNeeded(input.sessionID)
          const typedSession = entry.session as unknown as CodeMode.Session<R>
          return {
            entry,
            cell: typedSession.program(input.code, input.bindings, { runId: input.runID }),
          }
        }),
    })

  const resume = <R>(input: ResumeInput<R>): CodeMode.Program<R, CodeMode.SnapshotError> =>
    managedProgram({
      db: input.db,
      sessionID: input.sessionID,
      messageID: input.messageID,
      runID: input.runID,
      modeKey: input.modeKey,
      prepare: (lock, initialEpoch) =>
        Effect.gen(function* () {
          const loc = input.location === undefined ? undefined : locationKey(input.location)
          const stateBytes = input.state instanceof Uint8Array ? input.state : CodeMode.toBytes(input.state)
          const stateHash = sha256(stateBytes)
          for (const existing of lock.liveEntries) {
            if (existing.resumed?.hash !== stateHash) continue
            const pending = existing.resumed.programs.get(input.runID)
            if (pending === undefined) continue
            if (loc !== undefined) existing.location = loc
            if (input.subagent !== undefined) existing.subagent = input.subagent
            existing.resumed.programs.delete(input.runID)
            if (existing.resumed.programs.size === 0) existing.resumed = undefined
            return { entry: existing, cell: pending as unknown as CodeMode.Program<R, CodeMode.SnapshotError> }
          }
          if (lock.consumedHashes.has(stateHash)) {
            return yield* Effect.fail(
              new CodeMode.SnapshotError(`Suspended session snapshot for run ${input.runID} was already consumed.`),
            )
          }
          const tracked = makeStore(input.db, undefined)
          const resumed = yield* input.runtime.experimental.resume(input.state, {
            extensions: input.extensions,
            store: tracked.store,
            runId: input.runID,
          })
          const remaining = new Map<string, CodeMode.Program<never, CodeMode.SnapshotError>>(
            resumed.programs.map((item) => [
              item.runId,
              item.program as unknown as CodeMode.Program<never, CodeMode.SnapshotError>,
            ]),
          )
          const matched = remaining.get(input.runID)
          if (matched !== undefined) {
            remaining.delete(input.runID)
          } else if (resumed.programs.length === 1) {
            remaining.clear()
          } else {
            return yield* Effect.fail(
              new CodeMode.SnapshotError(`Suspended session snapshot does not contain run ${input.runID}.`),
            )
          }
          const droppedForHash = lock.pendingDroppedRuns.get(stateHash)
          if (droppedForHash !== undefined) {
            lock.pendingDroppedRuns.delete(stateHash)
            for (const droppedID of droppedForHash) {
              const dropped = remaining.get(droppedID)
              if (dropped === undefined) continue
              remaining.delete(droppedID)
              yield* cancelProgram(dropped)
            }
          }
          const prev = warm.get(input.sessionID)
          const epoch = prev !== undefined || lock.liveEntries.size > 0 ? ++lock.epoch : initialEpoch
          if (prev !== undefined) {
            prev.resumed = undefined
            detachEntryIfIdle(lock, prev)
          }
          const existingSeq =
            input.db === undefined
              ? 0
              : ((yield* input.db
                  .select({ seq: CodeModeReplSessionTable.visible_seq })
                  .from(CodeModeReplSessionTable)
                  .where(eq(CodeModeReplSessionTable.session_id, input.sessionID))
                  .get()
                  .pipe(Effect.orDie))?.seq ?? 0)
          const session = resumed.session as unknown as CodeMode.Session<never>
          const entry = makeWarmEntry({
            session,
            runtime: input.runtime,
            modeKey: input.modeKey,
            store: tracked,
            db: input.db,
            location: loc,
            subagent: input.subagent,
            bytes: WARM_SESSION_OVERHEAD_BYTES + stateBytes.byteLength,
            cellCounter: maxLastCell(session.bindings()),
            epoch,
            persisted: existingSeq > 0,
            maxVisibleSeq: existingSeq,
          })
          if (input.messageID !== undefined) entry.pendingMessageIDs.add(input.messageID)
          if (remaining.size > 0) entry.resumed = { hash: stateHash, programs: remaining }
          lock.consumedHashes.add(stateHash)
          touchWarm(input.sessionID, entry)
          evictIfNeeded(input.sessionID)
          return {
            entry,
            cell: (matched ?? resumed.program) as unknown as CodeMode.Program<R, CodeMode.SnapshotError>,
          }
        }),
    })

  return Service.of({
    program,
    resume,
    dropResumed,
    isEmpty,
    forget,
    forgetLocation,
    releaseSession,
    releaseFrom,
    fork,
    markBackground,
    unmarkBackground,
    backgroundRuns,
    activeRuns,
    sweepIdle,
    isWarm: (sessionID) => warm.has(sessionID),
  })
})

export const layer = Layer.effect(Service, make)

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
