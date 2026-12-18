export * as CodeModeRepl from "./repl.js"

import { createHash } from "node:crypto"
import { CodeMode, type Extension } from "@opencode/codemode"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { and, eq, gt, inArray, isNotNull, lt, notExists, or, sql } from "drizzle-orm"
import { Clock, Context, Deferred, Duration, Effect, Exit, Fiber, Layer, Queue, Semaphore } from "effect"
import { DatabaseBatch } from "../database/batch.js"
import type { Database } from "../database/database.js"
import { JobTable } from "../job/sql.js"
import type { Location } from "../location.js"
import { LocationServiceMap } from "../location-service-map.js"
import type { SessionMessage } from "../session/message.js"
import type { SessionSchema } from "../session/schema.js"
import { SessionMessageTable, SessionTable } from "../session/sql.js"
import { Zstd } from "#zstd"
import { CodeModeReplBlobRefTable, CodeModeReplBlobTable, CodeModeReplSessionTable } from "./sql.js"

type DB = Database.Interface["db"]

/** Maximum number of live session interpreters kept warm in memory across the process. */
export const MAX_WARM_SESSIONS = 64
/** Soft byte budget (estimated interpreter baseline plus latest root snapshot size) for warm live interpreters. */
export const MAX_WARM_BYTES = 256 * 1024 * 1024
/** Idle time before a primary session's warm interpreter is evicted back to SQLite (matches model-transport). */
export const IDLE_TTL_MS = 30 * 60_000
/** Idle time before a subagent session's warm interpreter is evicted back to SQLite. */
export const SUBAGENT_IDLE_TTL_MS = 5 * 60_000
/** Persisted REPL state untouched for this long is removed by the retention sweep. */
export const RETENTION = Duration.days(7)
/**
 * Maximum uncompressed bytes of persisted REPL state for one session (root snapshot plus unloaded blobs).
 * Larger snapshots are not saved, and oversized rows are swept once the session has been idle past the warm TTL.
 * Deleting rows frees SQLite pages for reuse but does not shrink an existing database file; reclaiming disk
 * space needs a separate VACUUM, which is deliberately not run automatically.
 */
export const MAX_PERSISTED_BYTES = 64 * 1024 * 1024

// Approximate JSC heap per idle interpreter with built-ins initialized (~38 MiB across 64 empty sessions).
const WARM_SESSION_OVERHEAD_BYTES = 600 * 1024
export const NOTICE_KIND = "repl-reset"
export const EMPTY_NOTICE =
  "The Code Mode REPL is empty: variables, functions, and classes from earlier execute calls do not exist here (even if a compaction summary lists them). Redefine what you need before using it, and check before repeating side-effecting actions."

let cachedBuildId: string | undefined
function currentBuildId(): string {
  if (cachedBuildId !== undefined) return cachedBuildId
  const session = CodeMode.make({}).experimental.session()
  cachedBuildId = Effect.runSync(session.save()).header.build
  return cachedBuildId
}

/** Stable identifier for the Code Mode REPL extension profile. */
export const modeKey = (agents: boolean) => `full:${agents ? "agents" : "plain"}`
const ZSTD_LEVEL = 1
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
  /** Persistence is disabled for this warm entry after an oversized snapshot, while another live entry owns the session. */
  persistenceDisabled: boolean
  /** Started in place of state that could not be kept, so the session must still be told its REPL is empty. */
  replaced: boolean
  pendingCleanup: boolean
  maxVisibleSeq: number
  committing: number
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
  /** Pure read-only check for whether `sessionID` has no live interpreter or restorable REPL state for `expectedModeKey`. */
  readonly isEmpty: (db: DB, sessionID: SessionSchema.ID, expectedModeKey: string) => Effect.Effect<boolean>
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
  /**
   * Deletes persisted REPL state that is older than retention, or that is larger than the per-session byte cap after
   * the warm TTL, unless its session has an active execution claim or a running Code Mode job, and cleans up
   * references and orphaned blobs.
   */
  readonly sweepPersisted: (db: DB, now?: number) => Effect.Effect<number>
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

// A session's `globalThis` is a binding of its own (made with the session, or the `const globalThis = {}` OpenCode
// seeded in sessions saved before it). One no cell has read or written holds nothing to keep.
const isUntouchedGlobalThis = (item: CodeMode.SessionBinding) => item.name === "globalThis" && item.lastUsedCell === 0

function hasNoUserBindings(session: CodeMode.Session<never>): boolean {
  const bindings = session.bindings()
  return bindings.length === 0 || (bindings.length === 1 && isUntouchedGlobalThis(bindings[0]!))
}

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
          if (memory.has(hash)) return hash
          return Zstd.compress(bytes, ZSTD_LEVEL).then((data) => {
            memory.set(hash, data)
            return hash
          })
        },
        get: (hash) => {
          const data = memory.get(hash)
          if (data === undefined) throw new Error(`Missing REPL blob ${hash}.`)
          return Zstd.decompress(data)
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
        if (pending.has(hash) || tracked.committedRefs?.has(hash)) return hash
        return Zstd.compress(bytes, ZSTD_LEVEL).then((data) => {
          pending.set(hash, { bytes: bytes.byteLength, data })
          return hash
        })
      },
      get: (hash) => {
        const staged = pending.get(hash)
        if (staged !== undefined) return Zstd.decompress(staged.data)
        return Effect.runPromise(
          Effect.suspend(() =>
            db
              .select({ data: CodeModeReplBlobTable.data })
              .from(CodeModeReplBlobTable)
              .where(eq(CodeModeReplBlobTable.hash, hash))
              .get(),
          ).pipe(Effect.orDie),
        )
          .then((row) => {
            if (row === undefined) throw lostBlob("Missing", hash)
            return Zstd.decompress(row.data).then(
              (bytes) => {
                // Blobs are keyed by the SHA-256 of their uncompressed bytes, which also catches corruption zstd decodes.
                if (sha256(bytes) === hash) return bytes
                throw lostBlob("Unreadable", hash)
              },
              () => {
                throw lostBlob("Unreadable", hash)
              },
            )
          })
          .catch((error) => {
            // A failed read must not wipe the rest of the saved REPL along with the binding it couldn't load.
            tracked.readError = error
            throw error
          })
      },
    },
  }
  return tracked
}

// A blob that's gone or corrupt won't come back, so the binding it held can only be replaced under another name:
// redeclaring it loads the old value first.
const lostBlob = (state: "Missing" | "Unreadable", hash: string) =>
  new CodeMode.SnapshotError(
    `${state} REPL blob ${hash}: a saved variable can't be loaded anymore. Store what you need under a new name instead of reading or redeclaring it.`,
  )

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

const totalPersistedBytes = sql`${CodeModeReplSessionTable.bytes} + COALESCE((
  SELECT SUM(${CodeModeReplBlobTable.bytes})
  FROM ${CodeModeReplBlobRefTable}
  JOIN ${CodeModeReplBlobTable} ON ${CodeModeReplBlobTable.hash} = ${CodeModeReplBlobRefTable.hash}
  WHERE ${CodeModeReplBlobRefTable.session_id} = ${CodeModeReplSessionTable.session_id}
), 0)`

// A backgrounded script can keep running while its session has no execution claim, so both the claim and a running
// Code Mode job protect the session's persisted REPL state.
const notSweepProtected = (db: DB) =>
  and(
    notExists(
      db
        .select({ one: sql`1` })
        .from(SessionTable)
        .where(and(eq(SessionTable.id, CodeModeReplSessionTable.session_id), isNotNull(SessionTable.time_suspended))),
    ),
    notExists(
      db
        .select({ one: sql`1` })
        .from(JobTable)
        .where(
          and(
            eq(JobTable.session_id, CodeModeReplSessionTable.session_id),
            eq(JobTable.kind, "codemode"),
            eq(JobTable.status, "running"),
          ),
        ),
    ),
  )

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

// psychoscript picks what to unload: groups no cell used since the previous one, big enough to be worth a blob.
const unloadCold = (sessionID: SessionSchema.ID, entry: WarmEntry) =>
  Effect.gen(function* () {
    entry.cellCounter++
    const trimmed = yield* entry.session.trim().pipe(Effect.option)
    if (trimmed._tag === "None") return
    const result = trimmed.value
    if (result.unloaded.length === 0 && result.skipped.length === 0 && result.reloads === 0) return
    yield* Effect.logDebug("trimmed Code Mode REPL", {
      sessionID,
      unloaded: result.unloaded.length,
      unloadedBytes: result.unloaded.reduce((sum, group) => sum + group.bytes, 0),
      skipped: result.skipped.length,
      reloads: result.reloads,
    })
  })

const saveRow = Effect.fnUntraced(function* (
  db: DB,
  input: {
    readonly sessionID: SessionSchema.ID
    readonly modeKey: string
    readonly build: string
    readonly visibleSeq: number
    readonly raw: Uint8Array
    readonly compressed: Buffer
    /** Every store key the snapshot references (its header's `session.storeKeys`). */
    readonly keys: ReadonlyArray<string>
    readonly store: TrackedStore
    readonly now: number
  },
) {
  const metadata = { mode: input.modeKey, build: input.build }
  const nextKeys = new Set(input.keys)
  const stagedBlobs: Array<{ readonly hash: string; readonly bytes: number; readonly data: Buffer }> = []
  for (const [hash, blob] of input.store.pending) {
    if (nextKeys.has(hash)) stagedBlobs.push({ hash, bytes: blob.bytes, data: blob.data })
  }
  const saved = yield* db
    .transaction(
      Effect.fnUntraced(function* (tx) {
        let totalBytes = input.raw.byteLength
        if (totalBytes <= MAX_PERSISTED_BYTES) {
          const stored = new Map<string, number>()
          for (const batch of DatabaseBatch.batches([...nextKeys], 1)) {
            const rows = yield* tx
              .select({ hash: CodeModeReplBlobTable.hash, bytes: CodeModeReplBlobTable.bytes })
              .from(CodeModeReplBlobTable)
              .where(inArray(CodeModeReplBlobTable.hash, batch))
              .all()
              .pipe(Effect.orDie)
            for (const row of rows) stored.set(row.hash, row.bytes)
          }
          for (const hash of nextKeys) totalBytes += input.store.pending.get(hash)?.bytes ?? stored.get(hash) ?? 0
        }
        if (totalBytes > MAX_PERSISTED_BYTES) return { status: "too_large" as const, bytes: totalBytes }

        for (const batch of DatabaseBatch.batches(stagedBlobs, 3)) {
          yield* tx.insert(CodeModeReplBlobTable).values(batch).onConflictDoNothing().run().pipe(Effect.orDie)
        }

        yield* tx
          .insert(CodeModeReplSessionTable)
          .values({
            session_id: input.sessionID,
            visible_seq: input.visibleSeq,
            root_blob: input.compressed,
            bytes: input.raw.byteLength,
            metadata,
            time_updated: input.now,
          })
          .onConflictDoUpdate({
            target: CodeModeReplSessionTable.session_id,
            set: {
              visible_seq: sql`MAX(${CodeModeReplSessionTable.visible_seq}, ${input.visibleSeq})`,
              root_blob: input.compressed,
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
        return { status: "saved" as const }
      }),
    )
    .pipe(Effect.orDie)
  if (saved.status === "too_large") return saved
  input.store.pending.clear()
  input.store.committedRefs = nextKeys
  return { status: "saved" as const, bytes: WARM_SESSION_OVERHEAD_BYTES + input.raw.byteLength }
})

const flushPendingBlobs = Effect.fnUntraced(function* (
  db: DB,
  sessionID: SessionSchema.ID,
  entry: WarmEntry,
  suspended: CodeMode.Snapshot,
) {
  if (entry.store.pending.size === 0) return
  // A snapshot that lists no keys keeps every staged blob; the next commit reconciles the extra refs.
  const keys = suspended.header.session?.storeKeys
  const liveKeys = keys === undefined ? undefined : new Set(keys)
  const staged: Array<{ readonly hash: string; readonly bytes: number; readonly data: Buffer }> = []
  for (const [hash, blob] of entry.store.pending) {
    if (liveKeys === undefined || liveKeys.has(hash)) staged.push({ hash, bytes: blob.bytes, data: blob.data })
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
    readonly persistenceDisabled?: boolean
    readonly replaced?: boolean
    readonly maxVisibleSeq?: number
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
    persistenceDisabled: init.persistenceDisabled ?? false,
    replaced: init.replaced ?? false,
    pendingCleanup: false,
    maxVisibleSeq: init.maxVisibleSeq ?? 0,
    committing: 0,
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

  const sweepPersisted = Effect.fnUntraced(function* (db: DB, at?: number) {
    const now = at ?? nowMs()
    const cutoff = now - Duration.toMillis(RETENTION)
    const idle = now - IDLE_TTL_MS
    const maxBytes = MAX_PERSISTED_BYTES
    const staleOrLarge = () =>
      or(
        lt(CodeModeReplSessionTable.time_updated, cutoff),
        and(lt(CodeModeReplSessionTable.time_updated, idle), gt(totalPersistedBytes, maxBytes)),
      )
    const candidates = yield* db
      .select({ sessionID: CodeModeReplSessionTable.session_id })
      .from(CodeModeReplSessionTable)
      .where(and(staleOrLarge(), notSweepProtected(db)))
      .all()
      .pipe(Effect.orDie)
    let pruned = 0
    for (const candidate of candidates) {
      const sessionID = candidate.sessionID
      const lock = lockFor(sessionID)
      const deleted = yield* lock.semaphore
        .withPermit(
          Effect.gen(function* () {
            if (lock.acquiring > 0 || lock.pendingRuns.size > 0 || lock.liveEntries.size > 0) return false
            const removed = yield* db
              .transaction((tx) =>
                Effect.gen(function* () {
                  const txDb = tx as unknown as DB
                  // A cell may have updated or claimed the session since the candidate query; recheck atomically.
                  const eligible = yield* txDb
                    .select({ sessionID: CodeModeReplSessionTable.session_id })
                    .from(CodeModeReplSessionTable)
                    .where(
                      and(eq(CodeModeReplSessionTable.session_id, sessionID), staleOrLarge(), notSweepProtected(txDb)),
                    )
                    .get()
                    .pipe(Effect.orDie)
                  if (eligible === undefined) return false
                  yield* deletePersistedInTx(txDb, sessionID)
                  return true
                }),
              )
              .pipe(Effect.orDie)
            if (!removed) return false
            forget(sessionID)
            return true
          }),
        )
        .pipe(Effect.ensuring(Effect.sync(() => dropLockIfIdle(sessionID, lock))))
      if (!deleted) continue
      pruned++
    }
    return pruned
  })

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
    if (!entry.persisted && entry.cellCounter === 0 && hasNoUserBindings(entry.session)) {
      entry.dirty = false
      entry.pendingMessageIDs.clear()
      if (isCurrent()) touchWarm(input.sessionID, entry)
      evictIfNeeded(input.sessionID)
      return
    }
    if (entry.db !== undefined && entry.persistenceDisabled) {
      entry.dirty = false
      entry.pendingMessageIDs.clear()
      if (isCurrent()) touchWarm(input.sessionID, entry)
      evictIfNeeded(input.sessionID)
      return
    }
    if (entry.db !== undefined) {
      yield* unloadCold(input.sessionID, entry)
      if (!isCurrent()) return
    }
    const captured = yield* Effect.gen(function* () {
      const snapshot = yield* entry.session.save()
      return { snapshot, raw: CodeMode.toBytes(snapshot) }
    }).pipe(Effect.exit)
    if (!isCurrent()) return
    if (Exit.isFailure(captured)) {
      yield* Effect.logWarning("failed to capture Code Mode REPL snapshot", {
        sessionID: input.sessionID,
        cause: String(captured.cause),
      })
      if (isCurrent()) touchWarm(input.sessionID, entry)
      evictIfNeeded(input.sessionID)
      return
    }
    const { snapshot, raw } = captured.value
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
      // Never guess the keys: an empty list would drop the refs of every unloaded binding.
      const keys = snapshot.header.session?.storeKeys
      if (keys === undefined) return yield* Effect.die(new Error("The REPL snapshot lists no store keys."))
      if (raw.byteLength > MAX_PERSISTED_BYTES) return { status: "too_large" as const, bytes: raw.byteLength }
      const compressed = yield* Effect.promise(() => Zstd.compress(raw, ZSTD_LEVEL))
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
      const saved = yield* saveRow(db, {
        sessionID: input.sessionID,
        modeKey: entry.modeKey,
        build: snapshot.header.build,
        visibleSeq,
        raw,
        compressed,
        keys,
        store: entry.store,
        now: nowMs(),
      })
      if (saved.status === "too_large") return saved
      return { status: "saved" as const, bytes: saved.bytes, visibleSeq }
    }).pipe(Effect.exit)
    if (Exit.isSuccess(persisted)) {
      if (persisted.value === undefined) return
      if (persisted.value.status === "too_large") {
        yield* Effect.logWarning("Code Mode REPL state exceeds persistence limit", {
          sessionID: input.sessionID,
          bytes: persisted.value.bytes,
          max: MAX_PERSISTED_BYTES,
        })
        entry.dirty = false
        entry.pendingMessageIDs.clear()
        entry.bytes = Math.max(entry.bytes, persisted.value.bytes)
        const otherBusy = [...input.lock.liveEntries].some((other) => other !== entry && entryBusy(other))
        if (otherBusy) {
          entry.persistenceDisabled = true
          if (isCurrent()) touchWarm(input.sessionID, entry)
          evictIfNeeded(input.sessionID)
          return
        }
        entry.store.pending.clear()
        yield* deletePersisted(db, input.sessionID)
        entry.store.committedRefs = undefined
        entry.persisted = false
        forget(input.sessionID)
        return
      }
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

  const flushSuspendedOnce = (
    sessionID: SessionSchema.ID,
    entry: WarmEntry,
    suspended: CodeMode.Snapshot,
  ): Effect.Effect<void> => {
    if (entry.flushing !== undefined) return entry.flushing
    const gate = Deferred.makeUnsafe<void>()
    const effect = Deferred.await(gate)
    entry.flushing = effect
    return Effect.gen(function* () {
      if (warm.get(sessionID) === entry) warm.delete(sessionID)
      entry.resumed = undefined
      if (entry.db !== undefined) yield* flushPendingBlobs(entry.db, sessionID, entry, suspended)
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
      Effect.tap((suspended) => {
        vmSuspended = true
        return flushSuspendedOnce(sessionID, entry, suspended.state)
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

  const isEmpty = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID, expectedModeKey: string) {
    const lock = locks.get(sessionID)
    if (lock !== undefined && (lock.acquiring > 0 || lock.liveEntries.size > 0)) return false
    const cached = warm.get(sessionID)
    if (entryBusy(cached)) return false
    // A live interpreter ran every cell since it started, so a cell that declared nothing lost nothing, unless the
    // interpreter itself replaced state it could not restore.
    if (cached?.modeKey === expectedModeKey) {
      return cached.replaced && cached.cellCounter === 0 && !cached.persisted && hasNoUserBindings(cached.session)
    }
    const row = yield* db
      .select({ metadata: CodeModeReplSessionTable.metadata })
      .from(CodeModeReplSessionTable)
      .where(eq(CodeModeReplSessionTable.session_id, sessionID))
      .get()
      .pipe(Effect.orDie)
    if (row === undefined) return true
    return row.metadata?.mode !== expectedModeKey || row.metadata?.build !== currentBuildId()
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
                  const deferredCleanup =
                    entry.pendingCleanup &&
                    entry.runs.size === 0 &&
                    entry.db !== undefined &&
                    warm.get(input.sessionID) === undefined
                      ? lock.semaphore.withPermit(
                          Effect.suspend(() => {
                            if (!entry.pendingCleanup || entry.runs.size > 0 || lock.liveEntries.size > 1) {
                              return Effect.void
                            }
                            entry.pendingCleanup = false
                            return warm.get(input.sessionID) === undefined
                              ? deletePersisted(entry.db!, input.sessionID)
                              : Effect.void
                          }),
                        )
                      : Effect.void
                  return Deferred.fail(
                    started,
                    new CodeMode.SuspendError({ message: "The REPL cell ended before starting.", running: [] }),
                  ).pipe(
                    Effect.andThen(flush),
                    Effect.andThen(deferredCleanup),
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
                  yield* lock.semaphore.withPermit(
                    Effect.gen(function* () {
                      if (lock.epoch !== active.entry.epoch) return
                      lock.epoch++
                      if (warm.get(input.sessionID) === active.entry) warm.delete(input.sessionID)
                      active.entry.resumed = undefined
                      // Defer deleting persisted blobs while a sibling cell can still fault them in; keep rows on DB read errors.
                      if (input.db !== undefined && active.entry.store.readError === undefined) {
                        if (active.entry.runs.size <= 1 && lock.liveEntries.size <= 1) {
                          yield* deletePersisted(input.db, input.sessionID)
                        } else {
                          active.entry.pendingCleanup = true
                        }
                      }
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
              yield* flushSuspendedOnce(input.sessionID, active.entry, rawOutcome.state)
              finishedOutcome = rawOutcome
              return rawOutcome
            }

            const outcome = formatOutcome(rawOutcome)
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
              yield* flushSuspendedOnce(input.sessionID, active.entry, outcome.state)
              return outcome
            }
            return formatOutcome(outcome)
          }
          const suspended = yield* suspendEntryOnce(input.sessionID, active.entry, options)
          const settled = currentOutcome()
          if (settled !== undefined && settled.ok !== "suspended") return settled
          if (!suspended.state.header.session?.runIds?.includes(input.runID)) {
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
          // Restoring yields, so a revert or forget can land meanwhile; don't revive what it dropped.
          const reset = () =>
            Effect.fail(
              new CodeMode.SnapshotError("The REPL was reset while its saved state was loading. Run the cell again."),
            )
          const acquire = Effect.gen(function* () {
            let replaced = false
            const cached = warm.get(input.sessionID)
            if (cached !== undefined && cached.epoch === epoch && cached.suspendState._tag === "Live") {
              if (loc !== undefined) cached.location = loc
              if (input.subagent !== undefined) cached.subagent = input.subagent
              if (cached.runtime === input.runtime && cached.modeKey === input.modeKey) return cached
              if (cached.modeKey === input.modeKey && entryBusy(cached)) {
                // Defer runtime swap while another cell is actively running on this interpreter.
                return cached
              }
              if (cached.modeKey === input.modeKey) {
                // Tool inventory changed (e.g. MCP added/removed): transfer state onto the new runtime.
                yield* cached.session.trim({ all: true }).pipe(Effect.ignore)
                const saved = yield* cached.session.save().pipe(Effect.option)
                if (saved._tag === "Some") {
                  cached.store.readError = undefined
                  const restored = yield* input.runtime.experimental
                    .restore(saved.value, { extensions: input.extensions, store: cached.store.store })
                    .pipe(Effect.result)
                  if (restored._tag === "Success") {
                    if (lock.epoch !== epoch) return yield* reset()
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
                      persistenceDisabled: cached.persistenceDisabled,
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
              replaced = cached.modeKey === input.modeKey
              epoch = ++lock.epoch
              // Skip deleting persisted blobs while an older-epoch cell can still lazy-fault them; next save overwrites.
              yield* clearPersistedIfIdle(input.db, lock, input.sessionID)
            }

            let clearedState: "cleared" | "busy" = "cleared"
            if (input.db !== undefined) {
              const row = yield* input.db
                .select()
                .from(CodeModeReplSessionTable)
                .where(eq(CodeModeReplSessionTable.session_id, input.sessionID))
                .get()
                .pipe(Effect.orDie)
              if (row !== undefined) {
                const tracked = makeStore(input.db, undefined)
                const current = row.metadata?.mode === input.modeKey && row.metadata?.build === currentBuildId()
                // Rows from another mode or build are discarded below, so don't pay to decompress them.
                const raw = current
                  ? yield* Effect.tryPromise(() => Zstd.decompress(row.root_blob)).pipe(Effect.option)
                  : undefined
                const restored =
                  raw?._tag === "Some"
                    ? yield* input.runtime.experimental
                        .restore(raw.value, { extensions: input.extensions, store: tracked.store })
                        .pipe(Effect.result)
                    : undefined
                // Even a row that failed to load must not be cleared below once a reset may have replaced it.
                if (lock.epoch !== epoch) return yield* reset()
                if (restored !== undefined && restored._tag === "Success") {
                  const session = restored.success as unknown as CodeMode.Session<never>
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
                replaced ||= current
                clearedState = yield* clearPersistedIfIdle(input.db, lock, input.sessionID)
              }
            }

            // When older-epoch rows may still remain in SQLite, pass undefined so the next save queries and prunes them.
            const tracked = makeStore(input.db, clearedState === "cleared" ? new Set() : undefined)
            const session = input.runtime.experimental.session(undefined, {
              extensions: input.extensions,
              runId: input.runID,
              store: tracked.store,
            }) as unknown as CodeMode.Session<never>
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
              replaced,
            })
            touchWarm(input.sessionID, fresh)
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
    sweepPersisted,
    isWarm: (sessionID) => warm.has(sessionID),
  })
})

export const layer = Layer.effect(Service, make)

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
