export * as CodeModeRepl from "./repl.js"

import { createHash } from "node:crypto"
import { constants, zstdCompressSync, zstdDecompressSync } from "node:zlib"
import { CodeMode, type Extension } from "@opencode/codemode"
import { and, eq, inArray, notExists, sql } from "drizzle-orm"
import { Deferred, Effect, Semaphore } from "effect"
import { DatabaseBatch } from "../database/batch.js"
import type { Database } from "../database/database.js"
import type { SessionMessage } from "../session/message.js"
import type { SessionSchema } from "../session/schema.js"
import { SessionMessageTable } from "../session/sql.js"
import { CodeModeReplBlobRefTable, CodeModeReplBlobTable, CodeModeReplSessionTable } from "./sql.js"

type DB = Database.Interface["db"]

/** Unload top-level bindings untouched for more than this many cells so live RAM stays bounded. */
export const UNLOAD_AFTER_CELLS = 5
/** Maximum number of live session interpreters kept warm in memory across the process. */
export const MAX_WARM_SESSIONS = 64
/** Soft byte budget (estimated interpreter baseline plus latest root snapshot size) for warm live interpreters. */
export const MAX_WARM_BYTES = 256 * 1024 * 1024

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

/** Stable identifier for the Code Mode REPL extension profile. */
export const modeKey = (agents: boolean) => `full:${agents ? "agents" : "plain"}`
const compress = (bytes: Uint8Array) => zstdCompressSync(bytes, zstdOptions)
const decompress = (bytes: Uint8Array) => zstdDecompressSync(bytes)
const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex")

interface PendingBlob {
  readonly bytes: number
  readonly data: Buffer
}

interface TrackedStore {
  readonly store: CodeMode.SessionStore
  readonly pending: Map<string, PendingBlob>
  committedRefs: Set<string> | undefined
}

interface WarmEntry {
  session: CodeMode.Session<never>
  runtime: unknown
  modeKey: string
  store: TrackedStore
  bytes: number
  cellCounter: number
  epoch: number
  dirty: boolean
  lastMessageID: SessionMessage.ID | undefined
}

interface SessionLock {
  readonly semaphore: Semaphore.Semaphore
  readonly activeRuns: Set<string>
  readonly backgroundRuns: Set<string>
  acquiring: number
  epoch: number
  suspending?: {
    readonly entry: WarmEntry
    readonly effect: Effect.Effect<CodeMode.Suspended, CodeMode.SuspendError>
  }
  flushing?: {
    readonly entry: WarmEntry
    readonly effect: Effect.Effect<void>
  }
  resumed?: {
    readonly entry: WarmEntry
    readonly hash: string
    readonly programs: Map<string, CodeMode.Program<never, CodeMode.SnapshotError>>
  }
}

const warm = new Map<SessionSchema.ID, WarmEntry>()
const locks = new Map<SessionSchema.ID, SessionLock>()

function lockFor(sessionID: SessionSchema.ID): SessionLock {
  const existing = locks.get(sessionID)
  if (existing !== undefined) return existing
  const created: SessionLock = {
    semaphore: Semaphore.makeUnsafe(1),
    activeRuns: new Set(),
    backgroundRuns: new Set(),
    acquiring: 0,
    epoch: 0,
  }
  locks.set(sessionID, created)
  return created
}

function isBusy(lock: SessionLock | undefined): boolean {
  return lock !== undefined && (lock.activeRuns.size > 0 || lock.acquiring > 0 || lock.resumed !== undefined)
}

function dropLockIfIdle(sessionID: SessionSchema.ID, lock: SessionLock | undefined) {
  if (lock === undefined) return
  if (!isBusy(lock) && !warm.has(sessionID)) locks.delete(sessionID)
}

function touchWarm(sessionID: SessionSchema.ID, entry: WarmEntry) {
  warm.delete(sessionID)
  warm.set(sessionID, entry)
}

function maxLastCell(bindings: ReadonlyArray<CodeMode.SessionBinding>): number {
  let max = 0
  for (const item of bindings) if (item.lastCell > max) max = item.lastCell
  return max
}

/** Drops any live in-memory interpreter for `sessionID` without touching persisted SQLite state. */
export function forget(sessionID: SessionSchema.ID) {
  warm.delete(sessionID)
  const lock = locks.get(sessionID)
  if (lock === undefined) return
  lock.epoch++
  lock.resumed = undefined
  lock.suspending = undefined
  lock.flushing = undefined
  dropLockIfIdle(sessionID, lock)
}

/** Marks a running REPL cell for `sessionID` as moved to background so revert can cancel it. */
export function markBackground(sessionID: SessionSchema.ID, runID: string) {
  const lock = locks.get(sessionID)
  if (lock !== undefined && lock.activeRuns.has(runID)) lock.backgroundRuns.add(runID)
}

/** Returns all background job/run IDs currently executing in `sessionID`'s REPL. */
export function backgroundRuns(sessionID: SessionSchema.ID): ReadonlyArray<string> {
  const lock = locks.get(sessionID)
  return lock === undefined ? [] : [...lock.backgroundRuns]
}

/** Returns all active run IDs currently executing in `sessionID`'s REPL. */
export function activeRuns(sessionID: SessionSchema.ID): ReadonlyArray<string> {
  const lock = locks.get(sessionID)
  return lock === undefined ? [] : [...lock.activeRuns]
}

/** True if history has a completed `execute` call or compaction since the last empty-REPL notice. */
export function needsEmptyNotice(messages: ReadonlyArray<SessionMessage.Info>): boolean {
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i]!
    if (message.type === "synthetic" && message.metadata?.notice === NOTICE_KIND) return false
    if (message.type === "compaction" && message.status === "completed") return true
    if (
      message.type === "assistant" &&
      message.content.some((part) => part.type === "tool" && part.name === "execute" && part.state.status === "completed")
    ) {
      return true
    }
  }
  return false
}

/** True when `sessionID` has no usable persisted or warm REPL for `expectedModeKey`, deleting stale rows. */
export const isEmpty = Effect.fnUntraced(function* (
  db: DB,
  sessionID: SessionSchema.ID,
  expectedModeKey: string,
) {
  if (isBusy(locks.get(sessionID))) return false
  if (warm.get(sessionID)?.modeKey === expectedModeKey) return false
  const row = yield* db
    .select({ metadata: CodeModeReplSessionTable.metadata })
    .from(CodeModeReplSessionTable)
    .where(eq(CodeModeReplSessionTable.session_id, sessionID))
    .get()
    .pipe(Effect.orDie)
  if (row === undefined) return true
  if (row.metadata?.mode !== expectedModeKey || row.metadata?.build !== currentBuildId()) {
    forget(sessionID)
    yield* deletePersisted(db, sessionID)
    return true
  }
  return false
})
function makeStore(db: DB | undefined, committedRefs: Set<string> | undefined): TrackedStore {
  const pending = new Map<string, PendingBlob>()
  if (db === undefined) {
    const memory = new Map<string, Buffer>()
    return {
      pending,
      committedRefs,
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
          db
            .select({ data: CodeModeReplBlobTable.data })
            .from(CodeModeReplBlobTable)
            .where(eq(CodeModeReplBlobTable.hash, hash))
            .get()
            .pipe(Effect.orDie),
        ).then((row) => {
          if (row === undefined) throw new CodeMode.SnapshotError(`Missing REPL blob ${hash}.`)
          try {
            return decompress(row.data)
          } catch {
            throw new CodeMode.SnapshotError(`Unreadable REPL blob ${hash}.`)
          }
        })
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

const deletePersisted = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID) {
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
  if (released.length > 0) yield* deleteOrphanBlobs(db, released.map((row) => row.hash))
})

/** Removes persisted REPL state and releases any blob refs owned exclusively by `sessionID`. */
export const releaseSession = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID) {
  forget(sessionID)
  yield* deletePersisted(db, sessionID)
})

/** Drops persisted REPL state if its latest cell lives at or after `seq`. */
export const releaseFrom = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID, seq: number) {
  forget(sessionID)
  const row = yield* db
    .select({ visible_seq: CodeModeReplSessionTable.visible_seq })
    .from(CodeModeReplSessionTable)
    .where(eq(CodeModeReplSessionTable.session_id, sessionID))
    .get()
    .pipe(Effect.orDie)
  if (row === undefined || row.visible_seq < seq) return
  yield* deletePersisted(db, sessionID)
})

/** Shares the parent's persisted REPL snapshot and blob refs with `targetID` when forked at or after its latest cell. */
export const fork = Effect.fnUntraced(function* (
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
  },
) {
  const compressed = compress(input.raw)
  const metadata = { mode: input.modeKey, build: input.build }
  const nextKeys = new Set(input.bindings.flatMap((item) => (item.storeKey === undefined ? [] : [item.storeKey])))
  const stagedBlobs: Array<{ readonly hash: string; readonly bytes: number; readonly data: Buffer }> = []
  for (const [hash, blob] of input.store.pending) {
    if (nextKeys.has(hash)) stagedBlobs.push({ hash, bytes: blob.bytes, data: blob.data })
  }
  const now = Date.now()
  yield* db
    .transaction(
      Effect.fnUntraced(function* (tx) {
        for (const batch of DatabaseBatch.batches(stagedBlobs, 3)) {
          yield* tx
            .insert(CodeModeReplBlobTable)
            .values(batch)
            .onConflictDoNothing()
            .run()
            .pipe(Effect.orDie)
        }

        yield* tx
          .insert(CodeModeReplSessionTable)
          .values({
            session_id: input.sessionID,
            visible_seq: input.visibleSeq,
            root_blob: compressed,
            bytes: input.raw.byteLength,
            metadata,
            time_updated: now,
          })
          .onConflictDoUpdate({
            target: CodeModeReplSessionTable.session_id,
            set: {
              visible_seq: input.visibleSeq,
              root_blob: compressed,
              bytes: input.raw.byteLength,
              metadata,
              time_updated: now,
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
        for (const batch of DatabaseBatch.batches(removed, 1)) {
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

const unloadCold = (entry: WarmEntry) =>
  Effect.gen(function* () {
    const items = entry.session.bindings()
    entry.cellCounter = Math.max(entry.cellCounter + 1, maxLastCell(items))
    if (entry.cellCounter <= UNLOAD_AFTER_CELLS) return
    const cutoff = entry.cellCounter - UNLOAD_AFTER_CELLS
    const stale = items.filter((item) => item.loaded && item.lastCell <= cutoff).map((item) => item.name)
    if (stale.length === 0) return
    yield* entry.session.unload(stale).pipe(Effect.ignore)
  })

function evictIfNeeded(keep: SessionSchema.ID) {
  let totalBytes = 0
  for (const entry of warm.values()) totalBytes += entry.bytes
  for (const [id, entry] of [...warm.entries()]) {
    if (warm.size <= MAX_WARM_SESSIONS && totalBytes <= MAX_WARM_BYTES) break
    if (id === keep) continue
    const lock = locks.get(id)
    if (isBusy(lock)) continue
    // Every idle warm entry was already checkpointed at the end of its last cell; drop it without re-saving.
    warm.delete(id)
    totalBytes -= entry.bytes
    dropLockIfIdle(id, lock)
  }
}

const flushPendingBlobs = Effect.fnUntraced(function* (
  db: DB,
  sessionID: SessionSchema.ID,
  entry: WarmEntry,
) {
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

const commitEntry = Effect.fnUntraced(function* (input: {
  readonly db: DB | undefined
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID | undefined
  readonly modeKey: string
  readonly entry: WarmEntry
}) {
  yield* unloadCold(input.entry)
  const snapshot = yield* input.entry.session.save().pipe(Effect.option)
  if (snapshot._tag === "Some") {
    const raw = CodeMode.toBytes(snapshot.value)
    if (input.db === undefined) {
      input.entry.bytes = WARM_SESSION_OVERHEAD_BYTES + raw.byteLength
    } else {
      const message =
        input.messageID === undefined
          ? undefined
          : yield* input.db
              .select({ seq: SessionMessageTable.seq })
              .from(SessionMessageTable)
              .where(
                and(
                  eq(SessionMessageTable.session_id, input.sessionID),
                  eq(SessionMessageTable.id, input.messageID),
                ),
              )
              .get()
              .pipe(Effect.orDie)
      input.entry.bytes = yield* saveRow(input.db, {
        sessionID: input.sessionID,
        modeKey: input.modeKey,
        build: snapshot.value.header.build,
        visibleSeq: message?.seq ?? 0,
        raw,
        bindings: input.entry.session.bindings(),
        store: input.entry.store,
      })
    }
  }
  touchWarm(input.sessionID, input.entry)
  evictIfNeeded(input.sessionID)
})

/** Reports whether serialized snapshot bytes represent a suspended mid-cell REPL session. */
export function isSuspendedSession(bytes: Uint8Array): boolean {
  try {
    const parsed = CodeMode.fromBytes(bytes) as { readonly header?: { readonly session?: { readonly suspended?: unknown } } }
    return parsed?.header?.session?.suspended === true
  } catch {
    return false
  }
}

interface ActiveCell<R> {
  readonly entry: WarmEntry
  readonly cell: CodeMode.Program<R, CodeMode.SnapshotError>
}

function flushSuspendedOnce(
  lock: SessionLock,
  db: DB | undefined,
  sessionID: SessionSchema.ID,
  entry: WarmEntry,
): Effect.Effect<void> {
  if (lock.flushing?.entry === entry) return lock.flushing.effect
  const gate = Deferred.makeUnsafe<void>()
  lock.flushing = { entry, effect: Deferred.await(gate) }
  return Effect.gen(function* () {
    if (warm.get(sessionID) === entry) warm.delete(sessionID)
    if (lock.resumed?.entry === entry) lock.resumed = undefined
    if (db !== undefined) yield* flushPendingBlobs(db, sessionID, entry)
  }).pipe(Effect.ensuring(Deferred.succeed(gate, undefined)))
}

function suspendSessionOnce(
  lock: SessionLock,
  db: DB | undefined,
  sessionID: SessionSchema.ID,
  entry: WarmEntry,
  options: CodeMode.SuspendOptions | undefined,
): Effect.Effect<CodeMode.Suspended, CodeMode.SuspendError> {
  if (lock.suspending?.entry === entry) return lock.suspending.effect
  const gate = Deferred.makeUnsafe<CodeMode.Suspended, CodeMode.SuspendError>()
  lock.suspending = { entry, effect: Deferred.await(gate) }
  return entry.session.suspend(options).pipe(
    Effect.tap(() => flushSuspendedOnce(lock, db, sessionID, entry)),
    Effect.tap((outcome) => Deferred.succeed(gate, outcome)),
    Effect.tapError((error) =>
      Effect.sync(() => {
        if (lock.suspending?.entry === entry) lock.suspending = undefined
      }).pipe(Effect.andThen(Deferred.fail(gate, error))),
    ),
  )
}

function managedProgram<R>(input: {
  readonly db: DB | undefined
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID | undefined
  readonly runID: string
  readonly modeKey: string
  readonly onParseError?: (error: CodeMode.Diagnostic) => CodeMode.Diagnostic
  readonly prepare: (lock: SessionLock, startEpoch: number) => Effect.Effect<ActiveCell<R>, CodeMode.SnapshotError>
}): CodeMode.Program<R, CodeMode.SnapshotError> {
  const started = Deferred.makeUnsafe<ActiveCell<R>, CodeMode.SuspendError>()
  const formatOutcome = (raw: CodeMode.Outcome): CodeMode.Outcome =>
    raw.ok === false && input.onParseError !== undefined ? { ...raw, error: input.onParseError(raw.error) } : raw

  return {
    run: () =>
      Effect.suspend(() => {
        const lock = lockFor(input.sessionID)
        let activeEntry: WarmEntry | undefined
        let startEpoch = 0
        let released = false
        const releaseRun = () => {
          if (released) return
          released = true
          lock.activeRuns.delete(input.runID)
          lock.backgroundRuns.delete(input.runID)
          if (lock.activeRuns.size === 0 && activeEntry !== undefined) {
            if (lock.suspending?.entry === activeEntry) lock.suspending = undefined
            if (lock.flushing?.entry === activeEntry) lock.flushing = undefined
          }
        }
        return Effect.gen(function* () {
          lock.acquiring++
          const active = yield* lock.semaphore
            .withPermit(
              Effect.gen(function* () {
                startEpoch = lock.epoch
                const prepared = yield* input.prepare(lock, startEpoch).pipe(
                  Effect.tapError(() =>
                    Deferred.fail(
                      started,
                      new CodeMode.SuspendError({ message: "The REPL cell did not start.", running: [] }),
                    ),
                  ),
                )
                activeEntry = prepared.entry
                lock.activeRuns.add(input.runID)
                yield* Deferred.succeed(started, prepared)
                return prepared
              }),
            )
            .pipe(Effect.ensuring(Effect.sync(() => void lock.acquiring--)))

          let blobFailed = false
          const rawOutcome: CodeMode.Outcome = yield* active.cell.run().pipe(
            Effect.catch((error) =>
              Effect.gen(function* () {
                blobFailed = true
                if (lock.epoch === startEpoch) {
                  lock.epoch++
                  if (warm.get(input.sessionID) === active.entry) warm.delete(input.sessionID)
                  lock.resumed = undefined
                  lock.suspending = undefined
                  lock.flushing = undefined
                  if (input.db !== undefined) yield* deletePersisted(input.db, input.sessionID)
                }
                return {
                  ok: false as const,
                  error: { kind: "ExecutionFailure" as const, message: error.message },
                  toolCalls: [],
                }
              }),
            ),
          )

          if (rawOutcome.ok === "suspended") {
            yield* flushSuspendedOnce(lock, input.db, input.sessionID, active.entry)
            return rawOutcome
          }

          const outcome = formatOutcome(rawOutcome)
          active.entry.dirty = true
          if (input.messageID !== undefined) active.entry.lastMessageID = input.messageID
          releaseRun()
          // Defer idle snapshot & unload until the last concurrent cell in this session finishes.
          if (!blobFailed && lock.epoch === startEpoch && lock.activeRuns.size === 0 && lock.resumed === undefined) {
            yield* lock.semaphore.withPermit(
              Effect.gen(function* () {
                if (
                  lock.epoch !== startEpoch ||
                  lock.activeRuns.size > 0 ||
                  lock.resumed !== undefined ||
                  warm.get(input.sessionID) !== active.entry ||
                  !active.entry.dirty
                ) {
                  return
                }
                active.entry.dirty = false
                yield* commitEntry({
                  db: input.db,
                  sessionID: input.sessionID,
                  messageID: active.entry.lastMessageID ?? input.messageID,
                  modeKey: input.modeKey,
                  entry: active.entry,
                })
              }),
            )
          }
          return outcome
        }).pipe(
          Effect.ensuring(
            Deferred.fail(
              started,
              new CodeMode.SuspendError({ message: "The REPL cell ended before starting.", running: [] }),
            ).pipe(
              Effect.andThen(
                Effect.sync(() => {
                  releaseRun()
                  dropLockIfIdle(input.sessionID, lock)
                }),
              ),
            ),
          ),
        )
      }),
    suspend: (options) =>
      Effect.gen(function* () {
        const active = yield* Deferred.await(started)
        const lock = lockFor(input.sessionID)
        if (!lock.activeRuns.has(input.runID)) {
          const outcome = yield* active.cell.suspend(options)
          if (outcome.ok === "suspended") {
            yield* flushSuspendedOnce(lock, input.db, input.sessionID, active.entry)
            return outcome
          }
          return formatOutcome(outcome)
        }
        return yield* suspendSessionOnce(lock, input.db, input.sessionID, active.entry, options)
      }),
  }
}

/**
 * Wraps one REPL cell execution as a `CodeMode.Program` so `CodeModeTool.launch` runs it with the
 * existing tool-call progress, permission nesting, file-diff tracking, handoff suspend, and job machinery.
 */
export function program<R>(input: {
  readonly db: DB | undefined
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID | undefined
  readonly runID: string
  readonly runtime: CodeMode.Runtime<R>
  readonly extensions: ReadonlyArray<Extension.Extension>
  readonly modeKey: string
  readonly code: string
  readonly bindings: Readonly<Record<string, CodeMode.DataValue>> | undefined
  readonly onParseError?: (error: CodeMode.Diagnostic) => CodeMode.Diagnostic
}): CodeMode.Program<R, CodeMode.SnapshotError> {
  return managedProgram({
    db: input.db,
    sessionID: input.sessionID,
    messageID: input.messageID,
    runID: input.runID,
    modeKey: input.modeKey,
    onParseError: input.onParseError,
    prepare: (lock, startEpoch) =>
      Effect.gen(function* () {
        const acquire = Effect.gen(function* () {
          const cached = warm.get(input.sessionID)
          if (cached !== undefined && cached.epoch === startEpoch) {
            if (cached.runtime === input.runtime && cached.modeKey === input.modeKey) return cached
            if (cached.modeKey === input.modeKey && (lock.activeRuns.size > 0 || lock.resumed !== undefined)) {
              // Defer runtime swap while another cell is actively running on this interpreter.
              return cached
            }
            if (cached.modeKey === input.modeKey) {
              // Tool inventory changed (e.g. MCP added/removed): transfer state onto the new runtime.
              yield* cached.session.unload().pipe(Effect.ignore)
              const saved = yield* cached.session.save().pipe(Effect.option)
              if (saved._tag === "Some") {
                const restored = yield* input.runtime.experimental
                  .restore(saved.value, { extensions: input.extensions, store: cached.store.store })
                  .pipe(Effect.option)
                if (restored._tag === "Some") {
                  const next: WarmEntry = {
                    session: restored.value as unknown as CodeMode.Session<never>,
                    runtime: input.runtime,
                    modeKey: input.modeKey,
                    store: cached.store,
                    bytes: cached.bytes,
                    cellCounter: cached.cellCounter,
                    epoch: startEpoch,
                    dirty: cached.dirty,
                    lastMessageID: cached.lastMessageID,
                  }
                  touchWarm(input.sessionID, next)
                  return next
                }
              }
            }
            warm.delete(input.sessionID)
            if (input.db !== undefined) yield* deletePersisted(input.db, input.sessionID)
          }

          if (input.db !== undefined) {
            const row = yield* input.db
              .select()
              .from(CodeModeReplSessionTable)
              .where(eq(CodeModeReplSessionTable.session_id, input.sessionID))
              .get()
              .pipe(Effect.orDie)
            if (row !== undefined) {
              const tracked = makeStore(input.db, undefined)
              const raw = yield* Effect.try(() => decompress(row.root_blob)).pipe(Effect.option)
              const restored =
                raw._tag === "Some" &&
                row.metadata?.mode === input.modeKey &&
                row.metadata?.build === currentBuildId()
                  ? yield* input.runtime.experimental
                      .restore(raw.value, { extensions: input.extensions, store: tracked.store })
                      .pipe(Effect.option)
                  : { _tag: "None" as const }
              if (restored._tag === "Some") {
                const session = restored.value as unknown as CodeMode.Session<never>
                const next: WarmEntry = {
                  session,
                  runtime: input.runtime,
                  modeKey: input.modeKey,
                  store: tracked,
                  bytes: WARM_SESSION_OVERHEAD_BYTES + row.bytes,
                  cellCounter: maxLastCell(session.bindings()),
                  epoch: startEpoch,
                  dirty: false,
                  lastMessageID: undefined,
                }
                touchWarm(input.sessionID, next)
                return next
              }
              yield* deletePersisted(input.db, input.sessionID)
            }
          }

          const tracked = makeStore(input.db, new Set())
          const fresh: WarmEntry = {
            session: input.runtime.experimental.session(undefined, {
              extensions: input.extensions,
              runId: input.runID,
              store: tracked.store,
            }) as unknown as CodeMode.Session<never>,
            runtime: input.runtime,
            modeKey: input.modeKey,
            store: tracked,
            bytes: WARM_SESSION_OVERHEAD_BYTES,
            cellCounter: 0,
            epoch: startEpoch,
            dirty: false,
            lastMessageID: undefined,
          }
          touchWarm(input.sessionID, fresh)
          return fresh
        })

        const entry = yield* acquire
        const typedSession = entry.session as unknown as CodeMode.Session<R>
        return {
          entry,
          cell: typedSession.program(input.code, input.bindings, { runId: input.runID }),
        }
      }),
  })
}

/**
 * Resumes a suspended mid-cell REPL snapshot after a planned server handoff, committing the session's
 * updated idle snapshot once the resumed cell finishes (or supporting another chained suspend).
 */
export function resume<R>(input: {
  readonly db: DB | undefined
  readonly sessionID: SessionSchema.ID
  readonly messageID: SessionMessage.ID | undefined
  readonly runID: string
  readonly runtime: CodeMode.Runtime<R>
  readonly extensions: ReadonlyArray<Extension.Extension>
  readonly modeKey: string
  readonly state: CodeMode.Snapshot | Uint8Array
}): CodeMode.Program<R, CodeMode.SnapshotError> {
  return managedProgram({
    db: input.db,
    sessionID: input.sessionID,
    messageID: input.messageID,
    runID: input.runID,
    modeKey: input.modeKey,
    prepare: (lock, startEpoch) =>
      Effect.gen(function* () {
        const stateBytes = input.state instanceof Uint8Array ? input.state : CodeMode.toBytes(input.state)
        const stateHash = sha256(stateBytes)
        if (lock.resumed !== undefined && lock.resumed.hash === stateHash) {
          const pending = lock.resumed.programs.get(input.runID)
          if (pending !== undefined) {
            const entry = lock.resumed.entry
            lock.resumed.programs.delete(input.runID)
            if (lock.resumed.programs.size === 0) lock.resumed = undefined
            return { entry, cell: pending as unknown as CodeMode.Program<R, CodeMode.SnapshotError> }
          }
        }
        const tracked = makeStore(input.db, undefined)
        const resumed = yield* input.runtime.experimental.resume(input.state, {
          extensions: input.extensions,
          store: tracked.store,
          runId: input.runID,
        })
        const session = resumed.session as unknown as CodeMode.Session<never>
        const entry: WarmEntry = {
          session,
          runtime: input.runtime,
          modeKey: input.modeKey,
          store: tracked,
          bytes: WARM_SESSION_OVERHEAD_BYTES,
          cellCounter: maxLastCell(session.bindings()),
          epoch: startEpoch,
          dirty: false,
          lastMessageID: input.messageID,
        }
        touchWarm(input.sessionID, entry)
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
          warm.delete(input.sessionID)
          return yield* Effect.fail(
            new CodeMode.SnapshotError(`Suspended session snapshot does not contain run ${input.runID}.`),
          )
        }
        if (remaining.size > 0) lock.resumed = { entry, hash: stateHash, programs: remaining }
        return {
          entry,
          cell: (matched ?? resumed.program) as unknown as CodeMode.Program<R, CodeMode.SnapshotError>,
        }
      }),
  })
}
