export * as CodeModeRepl from "./repl.js"

import { createHash } from "node:crypto"
import { constants, zstdCompressSync, zstdDecompressSync } from "node:zlib"
import { CodeMode, type Extension } from "@opencode/codemode"
import { and, eq, inArray, notExists, sql } from "drizzle-orm"
import { Effect, Semaphore } from "effect"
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
/** Soft byte budget (sum of latest serialized root snapshot sizes) for warm live interpreters. */
export const MAX_WARM_BYTES = 256 * 1024 * 1024

const zstdOptions = { params: { [constants.ZSTD_c_compressionLevel]: 1 } }
const compress = (bytes: Uint8Array) => Buffer.from(zstdCompressSync(bytes, zstdOptions))
const decompress = (bytes: Uint8Array) => new Uint8Array(zstdDecompressSync(bytes))
const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex")

interface TrackedStore {
  readonly store: CodeMode.SessionStore
  readonly written: Set<string>
}

interface WarmEntry {
  session: CodeMode.Session<never>
  runtime: unknown
  modeKey: string
  store: TrackedStore
  bytes: number
  epoch: number
}

interface SessionLock {
  readonly semaphore: Semaphore.Semaphore
  activeRunID: string | undefined
  backgroundRunID: string | undefined
  epoch: number
}

const warm = new Map<SessionSchema.ID, WarmEntry>()
const locks = new Map<SessionSchema.ID, SessionLock>()

function lockFor(sessionID: SessionSchema.ID): SessionLock {
  const existing = locks.get(sessionID)
  if (existing !== undefined) return existing
  const created: SessionLock = {
    semaphore: Semaphore.makeUnsafe(1),
    activeRunID: undefined,
    backgroundRunID: undefined,
    epoch: 0,
  }
  locks.set(sessionID, created)
  return created
}

function touchWarm(sessionID: SessionSchema.ID, entry: WarmEntry) {
  warm.delete(sessionID)
  warm.set(sessionID, entry)
}

/** Drops any live in-memory interpreter for `sessionID` without touching persisted SQLite state. */
export function forget(sessionID: SessionSchema.ID) {
  warm.delete(sessionID)
  const lock = locks.get(sessionID)
  if (lock !== undefined) {
    lock.epoch++
    if (lock.activeRunID === undefined) locks.delete(sessionID)
  }
}

/** Marks the currently running REPL cell for `sessionID` as moved to background so new cells fail fast. */
export function markBackground(sessionID: SessionSchema.ID, runID: string) {
  const lock = locks.get(sessionID)
  if (lock !== undefined && lock.activeRunID === runID) lock.backgroundRunID = runID
}

/** Returns the background job/run ID holding `sessionID`'s REPL lease, if any. */
export function backgroundRun(sessionID: SessionSchema.ID): string | undefined {
  return locks.get(sessionID)?.backgroundRunID
}

/** Formats a single prompt-cache-safe footer line describing reset state and live bindings. */
export function formatFooter(bindings: ReadonlyArray<CodeMode.SessionBinding>, resetNotice?: string): string {
  const parts: Array<string> = []
  if (resetNotice !== undefined) parts.push(resetNotice)
  if (bindings.length > 0) {
    const names = bindings
      .slice(0, 12)
      .map((item) => item.name)
      .join(", ")
    const more = bindings.length > 12 ? `, +${bindings.length - 12} more` : ""
    const unloaded = bindings.filter((item) => !item.loaded).length
    const suffix = unloaded > 0 ? `, ${unloaded} unloaded` : ""
    parts.push(`[repl: ${bindings.length} ${bindings.length === 1 ? "binding" : "bindings"} (${names}${more})${suffix}]`)
  }
  return parts.join("\n")
}

function makeStore(db: DB | undefined): TrackedStore {
  const written = new Set<string>()
  if (db === undefined) {
    const memory = new Map<string, Buffer>()
    return {
      written,
      store: {
        put: (bytes) => {
          const hash = sha256(bytes)
          if (!memory.has(hash)) memory.set(hash, compress(bytes))
          written.add(hash)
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
  return {
    written,
    store: {
      put: async (bytes) => {
        const hash = sha256(bytes)
        const data = compress(bytes)
        await Effect.runPromise(
          db
            .insert(CodeModeReplBlobTable)
            .values({ hash, bytes: bytes.byteLength, data })
            .onConflictDoNothing()
            .run()
            .pipe(Effect.orDie),
        )
        written.add(hash)
        return hash
      },
      get: async (hash) => {
        const row = await Effect.runPromise(
          db
            .select({ data: CodeModeReplBlobTable.data })
            .from(CodeModeReplBlobTable)
            .where(eq(CodeModeReplBlobTable.hash, hash))
            .get()
            .pipe(Effect.orDie),
        )
        if (row === undefined) throw new Error(`Missing REPL blob ${hash}.`)
        return decompress(row.data)
      },
    },
  }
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

/** Resets persisted REPL state if its latest cell lives at or after `seq` (for revert commit). */
export const releaseFrom = Effect.fnUntraced(function* (db: DB, sessionID: SessionSchema.ID, seq: number) {
  forget(sessionID)
  const row = yield* db
    .select({ visible_seq: CodeModeReplSessionTable.visible_seq })
    .from(CodeModeReplSessionTable)
    .where(eq(CodeModeReplSessionTable.session_id, sessionID))
    .get()
    .pipe(Effect.orDie)
  if (row === undefined || row.visible_seq < seq) return
  yield* releaseSession(db, sessionID)
})

/** Shares the parent's persisted REPL snapshot and blob refs with `targetID` when at or before `throughSeq`. */
export const fork = Effect.fnUntraced(function* (
  db: DB,
  sourceID: SessionSchema.ID,
  targetID: SessionSchema.ID,
  throughSeq: number | undefined,
) {
  if (throughSeq === undefined) return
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
        mode_key: row.mode_key,
        visible_seq: row.visible_seq,
        root_blob: row.root_blob,
        bytes: row.bytes,
        binding_names: row.binding_names,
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
  if (refs.length === 0) return
  for (const batch of DatabaseBatch.batches(refs, 2)) {
    yield* db
      .insert(CodeModeReplBlobRefTable)
      .values(batch.map((ref) => ({ session_id: targetID, hash: ref.hash })))
      .onConflictDoNothing()
      .run()
      .pipe(Effect.orDie)
  }
})

const persist = Effect.fnUntraced(function* (
  db: DB,
  input: {
    readonly sessionID: SessionSchema.ID
    readonly messageID: SessionMessage.ID | undefined
    readonly modeKey: string
    readonly snapshot: CodeMode.Snapshot
    readonly bindings: ReadonlyArray<CodeMode.SessionBinding>
    readonly written: Set<string>
  },
) {
  const raw = CodeMode.toBytes(input.snapshot)
  const compressed = compress(raw)
  const message =
    input.messageID === undefined
      ? undefined
      : yield* db
          .select({ seq: SessionMessageTable.seq })
          .from(SessionMessageTable)
          .where(and(eq(SessionMessageTable.session_id, input.sessionID), eq(SessionMessageTable.id, input.messageID)))
          .get()
          .pipe(Effect.orDie)
  const visibleSeq = message?.seq ?? 0
  const bindingNames = input.bindings.map((item) => item.name)
  const nextKeys = new Set(
    input.bindings.flatMap((item) => (item.storeKey === undefined ? [] : [item.storeKey])),
  )
  const now = Date.now()
  yield* db.transaction(
    Effect.fnUntraced(function* (tx) {
      yield* tx
        .insert(CodeModeReplSessionTable)
        .values({
          session_id: input.sessionID,
          mode_key: input.modeKey,
          visible_seq: visibleSeq,
          root_blob: compressed,
          bytes: raw.byteLength,
          binding_names: bindingNames,
          time_updated: now,
        })
        .onConflictDoUpdate({
          target: CodeModeReplSessionTable.session_id,
          set: {
            mode_key: input.modeKey,
            visible_seq: visibleSeq,
            root_blob: compressed,
            bytes: raw.byteLength,
            binding_names: bindingNames,
            time_updated: now,
          },
        })
        .run()
        .pipe(Effect.orDie)

      const existing = yield* tx
        .select({ hash: CodeModeReplBlobRefTable.hash })
        .from(CodeModeReplBlobRefTable)
        .where(eq(CodeModeReplBlobRefTable.session_id, input.sessionID))
        .all()
        .pipe(Effect.orDie)
      const prevKeys = new Set(existing.map((row) => row.hash))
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
            and(eq(CodeModeReplBlobRefTable.session_id, input.sessionID), inArray(CodeModeReplBlobRefTable.hash, batch)),
          )
          .run()
          .pipe(Effect.orDie)
      }
      const candidates = [...removed]
      for (const hash of input.written) if (!nextKeys.has(hash)) candidates.push(hash)
      if (candidates.length > 0) yield* deleteOrphanBlobs(tx as unknown as DB, candidates)
      input.written.clear()
    }),
  ).pipe(Effect.orDie)
  return raw.byteLength
})

const unloadCold = (session: CodeMode.Session<never>) =>
  Effect.gen(function* () {
    const items = session.bindings()
    let maxCell = 0
    for (const item of items) if (item.lastCell > maxCell) maxCell = item.lastCell
    if (maxCell <= UNLOAD_AFTER_CELLS) return
    const cutoff = maxCell - UNLOAD_AFTER_CELLS
    const stale = items.filter((item) => item.loaded && item.lastCell <= cutoff).map((item) => item.name)
    if (stale.length === 0) return
    yield* session.unload(stale).pipe(Effect.ignore)
  })

const evictIfNeeded = (db: DB | undefined, keep: SessionSchema.ID) =>
  Effect.gen(function* () {
    let totalBytes = 0
    for (const entry of warm.values()) totalBytes += entry.bytes
    for (const [id, entry] of [...warm.entries()]) {
      if (warm.size <= MAX_WARM_SESSIONS && totalBytes <= MAX_WARM_BYTES) break
      if (id === keep) continue
      const lock = locks.get(id)
      if (lock !== undefined && lock.activeRunID !== undefined) continue
      warm.delete(id)
      totalBytes -= entry.bytes
      if (db === undefined) continue
      // Spill remaining loaded bindings before dropping so the next cold restore is tiny and lazy.
      yield* entry.session.unload().pipe(Effect.ignore)
      const saved = yield* entry.session.save().pipe(Effect.option)
      if (saved._tag === "Some") {
        const existing = yield* db
          .select({ visible_seq: CodeModeReplSessionTable.visible_seq })
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, id))
          .get()
          .pipe(Effect.orDie)
        if (existing !== undefined) {
          const raw = CodeMode.toBytes(saved.value)
          const bindings = entry.session.bindings()
          yield* persistWithSeq(db, id, entry.modeKey, existing.visible_seq, raw, bindings)
        }
      }
    }
  })

const persistWithSeq = Effect.fnUntraced(function* (
  db: DB,
  sessionID: SessionSchema.ID,
  modeKey: string,
  visibleSeq: number,
  raw: Uint8Array,
  bindings: ReadonlyArray<CodeMode.SessionBinding>,
) {
  const compressed = compress(raw)
  const bindingNames = bindings.map((item) => item.name)
  const nextKeys = new Set(bindings.flatMap((item) => (item.storeKey === undefined ? [] : [item.storeKey])))
  yield* db.transaction(
    Effect.fnUntraced(function* (tx) {
      yield* tx
        .update(CodeModeReplSessionTable)
        .set({
          mode_key: modeKey,
          visible_seq: visibleSeq,
          root_blob: compressed,
          bytes: raw.byteLength,
          binding_names: bindingNames,
          time_updated: Date.now(),
        })
        .where(eq(CodeModeReplSessionTable.session_id, sessionID))
        .run()
        .pipe(Effect.orDie)
      const existing = yield* tx
        .select({ hash: CodeModeReplBlobRefTable.hash })
        .from(CodeModeReplBlobRefTable)
        .where(eq(CodeModeReplBlobRefTable.session_id, sessionID))
        .all()
        .pipe(Effect.orDie)
      const prevKeys = new Set(existing.map((row) => row.hash))
      const added = [...nextKeys].filter((hash) => !prevKeys.has(hash))
      const removed = [...prevKeys].filter((hash) => !nextKeys.has(hash))
      for (const batch of DatabaseBatch.batches(added, 2)) {
        yield* tx
          .insert(CodeModeReplBlobRefTable)
          .values(batch.map((hash) => ({ session_id: sessionID, hash })))
          .onConflictDoNothing()
          .run()
          .pipe(Effect.orDie)
      }
      for (const batch of DatabaseBatch.batches(removed, 1)) {
        yield* tx
          .delete(CodeModeReplBlobRefTable)
          .where(and(eq(CodeModeReplBlobRefTable.session_id, sessionID), inArray(CodeModeReplBlobRefTable.hash, batch)))
          .run()
          .pipe(Effect.orDie)
      }
      if (removed.length > 0) yield* deleteOrphanBlobs(tx as unknown as DB, removed)
    }),
  ).pipe(Effect.orDie)
})

function resetMessage(reason: string, names: ReadonlyArray<string>): string {
  if (names.length === 0) return `[repl reset: ${reason}]`
  const shown = names.slice(0, 12).join(", ")
  const more = names.length > 12 ? `, +${names.length - 12} more` : ""
  return `[repl reset: ${reason}; lost bindings: ${shown}${more}]`
}

/**
 * Wraps one REPL cell execution as a `CodeMode.Program` so `CodeModeTool.launch` runs it with the
 * existing tool-call progress, permission nesting, file-diff tracking, and job machinery.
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
  readonly onFooter?: (footer: string) => void
  readonly onParseError?: (error: CodeMode.Diagnostic) => CodeMode.Diagnostic
}): CodeMode.Program<R, CodeMode.SnapshotError> {
  const lock = lockFor(input.sessionID)
  return {
    run: () =>
      lock.semaphore.withPermit(
        Effect.gen(function* () {
          lock.activeRunID = input.runID
          const startEpoch = lock.epoch
          let resetNotice: string | undefined
          const tracked = makeStore(input.db)

          const acquire = Effect.gen(function* () {
            const cached = warm.get(input.sessionID)
            if (cached !== undefined && cached.epoch === startEpoch) {
              if (cached.runtime === input.runtime && cached.modeKey === input.modeKey) {
                return cached
              }
              const priorNames = cached.session.bindings().map((item) => item.name)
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
                      epoch: startEpoch,
                    }
                    touchWarm(input.sessionID, next)
                    return next
                  }
                }
              }
              warm.delete(input.sessionID)
              if (input.db !== undefined) yield* deletePersisted(input.db, input.sessionID)
              resetNotice = resetMessage("runtime configuration changed", priorNames)
            }

            if (input.db !== undefined) {
              const row = yield* input.db
                .select()
                .from(CodeModeReplSessionTable)
                .where(eq(CodeModeReplSessionTable.session_id, input.sessionID))
                .get()
                .pipe(Effect.orDie)
              if (row !== undefined) {
                const raw = decompress(row.root_blob)
                const restored =
                  row.mode_key === input.modeKey
                    ? yield* input.runtime.experimental
                        .restore(raw, { extensions: input.extensions, store: tracked.store })
                        .pipe(Effect.option)
                    : { _tag: "None" as const }
                if (restored._tag === "Some") {
                  const next: WarmEntry = {
                    session: restored.value as unknown as CodeMode.Session<never>,
                    runtime: input.runtime,
                    modeKey: input.modeKey,
                    store: tracked,
                    bytes: row.bytes,
                    epoch: startEpoch,
                  }
                  touchWarm(input.sessionID, next)
                  return next
                }
                yield* deletePersisted(input.db, input.sessionID)
                resetNotice = resetMessage(
                  row.mode_key === input.modeKey ? "runtime updated" : "runtime configuration changed",
                  row.binding_names,
                )
              }
            }

            const fresh: WarmEntry = {
              session: input.runtime.experimental.session(undefined, {
                extensions: input.extensions,
                runId: input.runID,
                store: tracked.store,
              }) as unknown as CodeMode.Session<never>,
              runtime: input.runtime,
              modeKey: input.modeKey,
              store: tracked,
              bytes: 0,
              epoch: startEpoch,
            }
            touchWarm(input.sessionID, fresh)
            return fresh
          })

          const entry = yield* acquire
          const typedSession = entry.session as unknown as CodeMode.Session<R>
          const rawResult = yield* typedSession.eval(input.code, input.bindings, { runId: input.runID })
          const result: CodeMode.Result =
            !rawResult.ok && input.onParseError !== undefined
              ? { ...rawResult, error: input.onParseError(rawResult.error) }
              : rawResult

          // Only commit if the session wasn't forgotten/reverted/deleted while the cell ran.
          if (lock.epoch === startEpoch) {
            yield* unloadCold(entry.session)
            const snapshot = yield* entry.session.save().pipe(Effect.option)
            const liveBindings = entry.session.bindings()
            if (snapshot._tag === "Some") {
              entry.bytes =
                input.db === undefined
                  ? CodeMode.toBytes(snapshot.value).byteLength
                  : yield* persist(input.db, {
                      sessionID: input.sessionID,
                      messageID: input.messageID,
                      modeKey: input.modeKey,
                      snapshot: snapshot.value,
                      bindings: liveBindings,
                      written: entry.store.written,
                    })
            }
            touchWarm(input.sessionID, entry)
            const footer = formatFooter(liveBindings, resetNotice)
            if (footer.length > 0) input.onFooter?.(footer)
            yield* evictIfNeeded(input.db, input.sessionID)
          }

          return result
        }).pipe(
          Effect.ensuring(
            Effect.sync(() => {
              if (lock.activeRunID === input.runID) lock.activeRunID = undefined
              if (lock.backgroundRunID === input.runID) lock.backgroundRunID = undefined
              if (lock.activeRunID === undefined && !warm.has(input.sessionID)) locks.delete(input.sessionID)
            }),
          ),
        ),
      ),
    suspend: () =>
      Effect.fail(
        new CodeMode.SuspendError({
          message: "Session REPL cells cannot suspend mid-run yet; state up to the last completed cell is saved.",
          running: [],
        }),
      ),
  }
}