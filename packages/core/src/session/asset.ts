export * as SessionAsset from "./asset.js"

import { createHash } from "node:crypto"
import { and, asc, desc, eq, inArray, lt, or, sql, type SQL } from "drizzle-orm"
import type { SQLiteColumn } from "drizzle-orm/sqlite-core"
import { Cause, Clock, Context, Effect, Layer, Option, Schema, Semaphore, Stream } from "effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import {
  ASSET_EXTENSIONS,
  assetMime,
  assetType,
  fileURLPath,
  mentionedReplyAssets,
  networkPath,
  pathFlavor,
} from "@opencode/util/media"
import { MediaProbe } from "@opencode/util/media-probe"
import { SessionAsset } from "@opencode/schema/session-asset"
import type { Session } from "@opencode/schema/session"
import { BlobStore } from "../blob-store.js"
import { BlobV2Table } from "../blob-store/sql.js"
import { Bus } from "../bus.js"
import { Database } from "../database/database.js"
import { Environment } from "../environment/index.js"
import { EnvironmentPath } from "../environment/path.js"
import { Environments } from "../environments.js"
import { Machines } from "../machine/machines.js"
import { DatabaseBatch } from "../database/batch.js"
import { SessionEvent } from "./event.js"
import { SessionHistory } from "./history.js"
import { SessionMessage } from "./message.js"
import type { SessionSchema } from "./schema.js"
import {
  BlobRefTable,
  LegacyBlobRefTable,
  LegacyBlobTable,
  SessionAssetTable,
  SessionMessageTable,
  SessionPartTable,
  SessionTable,
} from "./sql.js"
import { SessionStored } from "./stored.js"
import { Workspace } from "../workspace.js"

type DatabaseService = Database.Interface["db"]
type Row = typeof SessionAssetTable.$inferSelect
type Insert = typeof SessionAssetTable.$inferInsert

export interface ListResult {
  readonly data: ReadonlyArray<SessionAsset.Info>
  readonly cursor: { readonly next?: SessionAsset.ListCursor }
  readonly counts?: SessionAsset.Counts
}

export interface Interface {
  /**
   * A session's assets, oldest first. Brings the index up to date with the session's events first, so it is correct
   * for sessions from before the index and after a restart; from then on, events keep it current.
   */
  readonly list: (session: Session.Info, input?: SessionAsset.ListInput) => Effect.Effect<ListResult>
  /** One asset the session shows now: nothing for an unknown ID or one a staged revert hides. */
  readonly get: (session: Session.Info, assetID: string) => Effect.Effect<SessionAsset.Info | undefined>
  /** The blob holding the bytes with this hash, if one is stored. */
  readonly findBlob: (sessionID: SessionSchema.ID, hash: BlobStore.Hash) => Effect.Effect<BlobStore.ID | undefined>
  /**
   * The bytes of an asset keyed by its hash, from its stored blob, a blob from before the blob store, or the base64 its
   * message still holds inline, with their type. Nothing for an asset keyed any other way.
   */
  readonly readFallback: (
    asset: SessionAsset.Info,
  ) => Effect.Effect<{ readonly mime: string; readonly data: Uint8Array } | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionAsset") {}

export class MachinesEnabled extends Context.Service<MachinesEnabled, Effect.Effect<boolean>>()(
  "@opencode/SessionAsset/MachinesEnabled",
) {}

export const machinesEnabledNode = makeGlobalNode({
  service: MachinesEnabled,
  layer: Layer.succeed(MachinesEnabled, Effect.succeed(false)),
  deps: [],
})

const DEFAULT_LIMIT = 100

const SESSION_EVENTS: ReadonlySet<string> = new Set(
  SessionEvent.DurableDefinitions.map((definition) => definition.type),
)

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const db = (yield* Database.Service).db
    const environments = yield* Environments.Service
    const machinesEnabled = yield* MachinesEnabled
    const scope = yield* Effect.scope
    // The sessions a client listed since this process started, which events keep current; any other catches up when
    // it is listed. Each has its own writer and its own events, so a slow machine or sandbox holds up only its own.
    const followed = new Map<SessionSchema.ID, Follow>()
    const follow = (sessionID: SessionSchema.ID) => {
      const existing = followed.get(sessionID)
      if (existing) return existing
      const created: Follow = {
        lock: Semaphore.makeUnsafe(1),
        pending: [],
        draining: false,
        unchecked: new Set(),
        retryAt: 0,
      }
      followed.set(sessionID, created)
      return created
    }

    /**
     * Where a session's files are. Its environment is left out while it can't answer without being woken, as a cold
     * sandbox: then files are not checked, and the rows they have stay.
     */
    const placement = Effect.fnUntraced(function* (sessionID: SessionSchema.ID) {
      const row = yield* db
        .select({ directory: SessionTable.directory, workspaceID: SessionTable.workspace_id })
        .from(SessionTable)
        .where(eq(SessionTable.id, sessionID))
        .get()
        .pipe(Effect.orDie)
      if (!row) return undefined
      const environmentID = row.workspaceID === null ? Environment.localID : Environment.ID.make(row.workspaceID)
      const sandboxed = row.workspaceID !== null
      if ((yield* environments.availability(environmentID))._tag !== "Ready")
        return { directory: row.directory, environmentID, sandboxed } satisfies Placement
      const environment = yield* environments.get(environmentID)
      const home = environment.home
        ? yield* environment.home.pipe(
            Effect.timeout(CHECK_TIMEOUT),
            Effect.orElseSucceed(() => undefined),
          )
        : undefined
      return { directory: row.directory, environmentID, environment, home, sandboxed } satisfies Placement
    })

    // A staged revert hides its message and what follows, so a client learns of changes to those rows only once it is
    // cleared, when it lists again.
    const publish = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, diff: Diff) {
      const hidden = yield* revertSeq(db, sessionID)
      const shown = (row: Row) => hidden === undefined || row.seq < hidden
      for (const row of diff.added.filter(shown))
        yield* bus.publish(SessionAsset.Event.Added, { sessionID, asset: toInfo(row) })
      for (const row of diff.updated.filter(shown))
        yield* bus.publish(SessionAsset.Event.Updated, { sessionID, asset: toInfo(row) })
      for (const row of diff.removed.filter(shown))
        yield* bus.publish(SessionAsset.Event.Removed, { sessionID, assetID: row.id })
    })

    /** Indexes messages again, and remembers which of them still name files that could not be checked. */
    const reindex = Effect.fnUntraced(function* (
      sessionID: SessionSchema.ID,
      state: Follow,
      place: Placement,
      messageIDs: ReadonlyArray<SessionMessage.ID>,
    ) {
      const indexed = yield* indexMessages(db, sessionID, place, environments, machinesEnabled, messageIDs)
      yield* publish(sessionID, indexed.diff)
      for (const messageID of messageIDs)
        if (indexed.unchecked.has(messageID)) state.unchecked.add(messageID)
        else state.unchecked.delete(messageID)
      yield* backOff(state, place, indexed.unchecked)
    })

    const catchUp = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, state: Follow, latest: number) {
      // A move or gap handled during a read may already have caught up past that read's target.
      const current = state.seq !== undefined && state.seq >= latest
      if (current && state.unchecked.size === 0) return
      const place = yield* placement(sessionID)
      // Deleted, as while a list waited for its writer.
      if (!place) {
        followed.delete(sessionID)
        return
      }
      // Nothing happened since: only the files that could not be checked are, once the environment answers.
      if (current) {
        if (place.environment || state.unchecked.size > 0) yield* reindex(sessionID, state, place, [...state.unchecked])
        return
      }
      const indexed = yield* indexSession(db, sessionID, place, environments, machinesEnabled)
      yield* publish(sessionID, indexed.diff)
      state.seq = latest
      state.unchecked = new Set(indexed.unchecked)
      yield* backOff(state, place, indexed.unchecked)
    })

    const handle = Effect.fnUntraced(function* (state: Follow, event: SessionEvent.DurableEvent) {
      const sessionID = event.data.sessionID
      if (event.type === SessionEvent.Deleted.type) {
        followed.delete(sessionID)
        state.pending.length = 0
        return
      }
      const cursor = state.seq
      if (cursor !== undefined && event.durable.seq <= cursor) return
      // A gap means an event this process never saw, as one published elsewhere, or an index that failed: index the
      // whole session again. So does a move, as paths resolve against the session's directory.
      if (cursor === undefined || event.durable.seq !== cursor + 1 || event.type === SessionEvent.Moved.type)
        return yield* catchUp(sessionID, state, yield* Bus.latestSequence(db, sessionID))
      // A run that ends settles the reply it was writing, which no step ended: its text is read now.
      const messageID = SETTLING.has(event.type) ? yield* lastAssistant(db, sessionID) : changedMessage(event)
      // Files that could not be checked are checked again on a later event once the environment answers, but not more
      // often than {@link RETRY_AFTER} while it answers and they still can't be.
      const retry = state.unchecked.size > 0 && (yield* Clock.currentTimeMillis) >= state.retryAt
      const place = messageID || retry ? yield* placement(sessionID) : undefined
      const messages = [
        ...(messageID ? [messageID] : []),
        ...(retry ? [...state.unchecked].filter((id) => id !== messageID) : []),
      ]
      if (place && messages.length > 0) yield* reindex(sessionID, state, place, messages)
      if (event.type === SessionEvent.RevertEvent.Committed.type) yield* publish(sessionID, yield* sweep(db, sessionID))
      state.seq = event.durable.seq
    })

    // Only the worker removes a failed event; the next event or list will recover from the gap.
    const next = Effect.fnUntraced(function* (state: Follow) {
      const event = state.pending.shift()
      if (event) yield* handle(state, event)
    })

    // Each session's events in order, one session at a time, so a slow check holds up only its own session.
    const drain = (sessionID: SessionSchema.ID, state: Follow): Effect.Effect<void> =>
      Effect.suspend(() => {
        if (!state.pending.length) {
          state.draining = false
          return Effect.void
        }
        return state.lock
          .withPermits(1)(next(state))
          .pipe(
            // What failed is indexed again on the session's next event or list. Interrupted, as when the server
            // stops, it stops.
            Effect.catchCause((cause) =>
              Cause.hasInterruptsOnly(cause)
                ? Effect.failCause(cause)
                : Effect.logWarning("could not index session assets", { sessionID, cause }),
            ),
            Effect.andThen(drain(sessionID, state)),
          )
      })

    yield* bus.subscribe().pipe(
      // Every durable session event, so a gap in a session's sequence is seen.
      Stream.filter((event) => SESSION_EVENTS.has(event.type)),
      // The inventory doesn't keep its members' types; these are SessionEvent.Durable's.
      Stream.map((event) => event as SessionEvent.DurableEvent),
      Stream.runForEach((event) => {
        // A session no client listed changes nothing here.
        const state = followed.get(event.data.sessionID)
        if (!state) return Effect.void
        state.pending.push(event)
        if (state.draining) return Effect.void
        state.draining = true
        return drain(event.data.sessionID, state).pipe(Effect.forkIn(scope, { startImmediately: true }), Effect.asVoid)
      }),
      Effect.forkScoped({ startImmediately: true }),
    )

    const sync = Effect.fnUntraced(function* (sessionID: SessionSchema.ID, state: Follow) {
      // Stop at the sequence this read observed, even if the session keeps streaming.
      const latest = yield* Bus.latestSequence(db, sessionID)
      while (state.pending[0] && state.pending[0].durable.seq <= latest) {
        // A cancelled reader must leave the event for the worker waiting on this lock.
        const event = state.pending[0]
        yield* handle(state, event)
        if (state.pending[0] === event) state.pending.shift()
        if (state.seq !== undefined && state.seq >= latest) break
      }
      yield* catchUp(sessionID, state, latest)
    })

    /** The rows a session shows now, oldest first: a staged revert hides its message and everything after it. */
    const visible = Effect.fnUntraced(function* (session: Session.Info, where?: SQL) {
      const state = follow(session.id)
      yield* state.lock.withPermits(1)(sync(session.id, state))
      // Read now: the revert may have been staged or cleared while the list waited for the session's writer.
      const boundary = yield* revertSeq(db, session.id)
      return yield* db
        .select()
        .from(SessionAssetTable)
        .where(
          and(
            eq(SessionAssetTable.session_id, session.id),
            boundary === undefined ? undefined : lt(SessionAssetTable.seq, boundary),
            where,
          ),
        )
        .orderBy(asc(SessionAssetTable.seq), asc(SessionAssetTable.position))
        .all()
        .pipe(Effect.orDie)
    })

    const list = Effect.fn("SessionAsset.list")(function* (session: Session.Info, input?: SessionAsset.ListInput) {
      const rows = yield* visible(
        session,
        and(
          input?.source ? eq(SessionAssetTable.source, input.source) : undefined,
          input?.messageID ? eq(SessionAssetTable.message_id, input.messageID) : undefined,
        ),
      )
      // A session holds a few hundred at most, so filters, the first appearance of each file and the page are picked
      // here. The first appearance wins whatever the order.
      const seen = new Set<string>()
      const distinct = input?.distinct ? rows.filter((row) => !seen.has(row.key) && seen.add(row.key)) : rows
      const types = input?.type?.length ? new Set(input.type) : undefined
      const typed = types ? distinct.filter((row) => types.has(row.type)) : distinct
      const ordered = input?.order === "desc" ? typed.toReversed() : typed
      // A keyset cursor, so rows added while a client pages neither repeat nor go missing.
      const after = input?.cursor?.split(".").map(Number)
      const start = after
        ? ordered.findIndex((row) => {
            const sign = Math.sign(row.seq - after[0]!) || Math.sign(row.position - after[1]!)
            return input?.order === "desc" ? sign < 0 : sign > 0
          })
        : 0
      const page = start === -1 ? [] : ordered.slice(start, start + (input?.limit ?? DEFAULT_LIMIT))
      const last = page.at(-1)
      const more = start !== -1 && start + page.length < ordered.length
      return {
        data: page.map(toInfo),
        cursor: more && last ? { next: SessionAsset.ListCursor.make(`${last.seq}.${last.position}`) } : {},
        counts: input?.counts
          ? {
              image: distinct.filter((row) => row.type === "image").length,
              video: distinct.filter((row) => row.type === "video").length,
              audio: distinct.filter((row) => row.type === "audio").length,
              document: distinct.filter((row) => row.type === "document").length,
            }
          : undefined,
      } satisfies ListResult
    })

    const get = Effect.fn("SessionAsset.get")(function* (session: Session.Info, assetID: string) {
      const [row] = yield* visible(session, eq(SessionAssetTable.id, assetID))
      return row ? toInfo(row) : undefined
    })

    // Rows with the same bytes share a hash, so the oldest the session owns is the one every lookup settles on.
    const findBlob = (sessionID: SessionSchema.ID, hash: BlobStore.Hash) =>
      db
        .select({ id: BlobV2Table.id })
        .from(BlobV2Table)
        .where(
          and(
            eq(BlobV2Table.hash, hash),
            sql`exists (select 1 from ${BlobRefTable} where ${BlobRefTable.blob_id} = ${BlobV2Table.id} and ${BlobRefTable.session_id} = ${sessionID})`,
          ),
        )
        .orderBy(asc(BlobV2Table.time_created), asc(BlobV2Table.id))
        .limit(1)
        .get()
        .pipe(
          Effect.orDie,
          Effect.map((row) => row?.id),
        )

    const readFallback = Effect.fnUntraced(function* (asset: SessionAsset.Info) {
      if (!asset.key.startsWith("sha256:")) return undefined
      const hash = BlobStore.Hash.make(asset.key.slice("sha256:".length))
      // Media from before the blob store stay readable in the legacy SQLite table, only through this session's refs.
      const legacy = yield* db
        .select({ mime: LegacyBlobTable.mime, data: LegacyBlobTable.data })
        .from(LegacyBlobTable)
        .where(
          and(
            eq(LegacyBlobTable.hash, hash),
            sql`exists (select 1 from ${LegacyBlobRefTable} where ${LegacyBlobRefTable.hash} = ${LegacyBlobTable.hash} and ${LegacyBlobRefTable.session_id} = ${asset.sessionID})`,
          ),
        )
        .limit(1)
        .get()
        .pipe(Effect.orDie)
      if (legacy) return { mime: legacy.mime, data: legacy.data }
      const row = yield* db
        .select()
        .from(SessionMessageTable)
        .where(and(eq(SessionMessageTable.session_id, asset.sessionID), eq(SessionMessageTable.id, asset.messageID)))
        .limit(1)
        .get()
        .pipe(Effect.orDie)
      if (!row) return undefined
      const [message] = yield* SessionHistory.decodeMessageRowsWithRefs(db, [row]).pipe(
        Effect.catchTag("Session.MessageDecodeError", () => Effect.succeed([])),
      )
      // Rows indexed before the blob store still show the base64 their message carried. Only bytes that hash to the key
      // are served, so a row whose slot changed or holds an unavailable placeholder shows nothing.
      const data = message ? inlineBytes(message, asset) : undefined
      if (data === undefined || sha256(data) !== hash) return undefined
      return { mime: asset.mime, data }
    })

    return Service.of({ list, get, findBlob, readFallback })
  }),
)

export const node = makeGlobalNode({
  service: Service,
  layer,
  deps: [Bus.node, Database.node, Environments.node, machinesEnabledNode],
})

/** How long one file check may take before its environment counts as not answering. */
const CHECK_TIMEOUT = "10 seconds"

/** How long events leave files alone that could not be checked while their environment was ready. A list doesn't wait. */
const RETRY_AFTER = 30_000

/** Sets when events may check `unchecked` again: right away if the environment was cold, else after {@link RETRY_AFTER}. */
const backOff = Effect.fnUntraced(function* (state: Follow, place: Placement, unchecked: ReadonlySet<string>) {
  if (place.environment && unchecked.size > 0) state.retryAt = (yield* Clock.currentTimeMillis) + RETRY_AFTER
})

/** A session a client listed. */
interface Follow {
  /** One writer per session, so a catch-up and an event never index it at once. */
  readonly lock: Semaphore.Semaphore
  /** Its events not handled yet, in order, and whether a fiber is handling them. */
  readonly pending: SessionEvent.DurableEvent[]
  draining: boolean
  /** The last session event its index reflects. */
  seq?: number
  /** The messages that name files it could not check, which are checked again once its environment answers. */
  unchecked: Set<SessionMessage.ID>
  /** When an event may check them again. */
  retryAt: number
}

/** The seq of a message, as the one a staged revert hides from. */
const messageSeq = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
) {
  const row = yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.id, messageID)))
    .get()
    .pipe(Effect.orDie)
  return row?.seq
})

/** The seq a session's staged revert hides from, if it has one. */
const revertSeq = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const row = yield* db
    .select({ revert: SessionTable.revert })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(Effect.orDie)
  return row?.revert ? yield* messageSeq(db, sessionID, row.revert.messageID) : undefined
})

const SETTLING: ReadonlySet<string> = new Set([
  SessionEvent.Execution.Succeeded.type,
  SessionEvent.Execution.Failed.type,
  SessionEvent.Execution.Interrupted.type,
])

const lastAssistant = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const row = yield* db
    .select({ id: SessionMessageTable.id })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "assistant")))
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
  return row?.id
})

/** The message an event may have added media to, or taken it from. */
function changedMessage(event: SessionEvent.DurableEvent) {
  switch (event.type) {
    case SessionEvent.Synthetic.type:
      return SessionMessage.ID.fromEvent(event.id)
    case SessionEvent.InboxDelivered.type:
      return event.data.inboxID
    case SessionEvent.MessageContentUpdated.type:
      return event.data.messageID
    case SessionEvent.Tool.Success.type:
    case SessionEvent.Tool.Failed.type:
    case SessionEvent.Step.Ended.type:
    case SessionEvent.Step.Failed.type:
      return event.data.assistantMessageID
  }
}

interface Diff {
  readonly added: ReadonlyArray<Row>
  readonly updated: ReadonlyArray<Row>
  readonly removed: ReadonlyArray<Row>
}

/** Indexes every message of a session that can hold an asset, and drops the rows of every other. */
const indexSession = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  place: Placement,
  environments: Environments.Interface,
  machinesEnabled: Effect.Effect<boolean>,
) {
  const parts = db
    .select({ id: SessionPartTable.message_id })
    .from(SessionPartTable)
    .where(
      and(
        eq(SessionPartTable.session_id, sessionID),
        or(
          and(
            eq(SessionPartTable.type, "tool"),
            or(
              fileContent(SessionPartTable.data),
              writeCall(SessionPartTable.data),
              transferCall(SessionPartTable.data),
              and(readCall(SessionPartTable.data), namesMedia(SessionPartTable.data)),
            ),
          ),
          and(eq(SessionPartTable.type, "text"), namesMedia(SessionPartTable.data)),
        ),
      ),
    )
  const rows = yield* db
    .select()
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, sessionID),
        or(
          and(
            eq(SessionMessageTable.type, "user"),
            or(
              sql`instr(${SessionMessageTable.data}, '"files":[{')`,
              sql`instr(${SessionMessageTable.data}, '"attachments":[')`,
            ),
          ),
          and(
            eq(SessionMessageTable.type, "synthetic"),
            or(...GENERATORS.map((name) => sql`instr(${SessionMessageTable.data}, ${`"${name}"`})`)),
          ),
          and(
            eq(SessionMessageTable.type, "assistant"),
            // Rows written before parts were split keep their content inline.
            or(
              fileContent(SessionMessageTable.data),
              writeCall(SessionMessageTable.data),
              transferCall(SessionMessageTable.data),
              namesMedia(SessionMessageTable.data),
              inArray(SessionMessageTable.id, parts),
            ),
          ),
        ),
      ),
    )
    .orderBy(asc(SessionMessageTable.seq))
    .all()
    .pipe(Effect.orDie)
  const next = yield* Effect.forEach(
    rows,
    (row) => assetRows(db, sessionID, place, environments, machinesEnabled, row),
    { concurrency: 4 },
  )
  const unchecked = new Set(rows.filter((_, index) => !next[index]!.checked).map((row) => row.id))
  return {
    diff: yield* write(
      db,
      sessionID,
      undefined,
      next.flatMap((message) => message.rows),
      unchecked,
    ),
    unchecked,
  }
})

/** Indexes some messages again; a message that is gone loses its rows. */
const indexMessages = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  place: Placement,
  environments: Environments.Interface,
  machinesEnabled: Effect.Effect<boolean>,
  messageIDs: ReadonlyArray<SessionMessage.ID>,
) {
  const rows = yield* Effect.forEach(DatabaseBatch.batches(messageIDs, 1, 1), (batch) =>
    db
      .select()
      .from(SessionMessageTable)
      .where(and(eq(SessionMessageTable.session_id, sessionID), inArray(SessionMessageTable.id, batch)))
      .all()
      .pipe(Effect.orDie),
  ).pipe(Effect.map((pages) => pages.flat()))
  const next = yield* Effect.forEach(
    rows,
    (row) => assetRows(db, sessionID, place, environments, machinesEnabled, row),
    { concurrency: 4 },
  )
  const unchecked = new Set(rows.filter((_, index) => !next[index]!.checked).map((row) => row.id))
  return {
    diff: yield* write(
      db,
      sessionID,
      messageIDs,
      next.flatMap((message) => message.rows),
      unchecked,
    ),
    unchecked,
  }
})

/** Drops the rows of messages a committed revert deleted. */
const sweep = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  const gone = yield* db
    .selectDistinct({ id: SessionAssetTable.message_id })
    .from(SessionAssetTable)
    .where(
      and(
        eq(SessionAssetTable.session_id, sessionID),
        sql`not exists (select 1 from ${SessionMessageTable} where ${SessionMessageTable.id} = ${SessionAssetTable.message_id})`,
      ),
    )
    .all()
    .pipe(Effect.orDie)
  if (gone.length === 0) return { added: [], updated: [], removed: [] } satisfies Diff
  return yield* write(
    db,
    sessionID,
    gone.map((row) => row.id),
    [],
  )
})

interface Placement {
  readonly directory: string
  readonly environmentID: Environment.ID
  /** Whether the session lives in its own workspace sandbox rather than the server's own disk. */
  readonly sandboxed: boolean
  /** Where the session's files are checked: the server's own disk, or its workspace sandbox. Missing while cold. */
  readonly environment?: Environment.Interface
  readonly home?: string
}

/**
 * Replaces the rows of `messages` (every message when undefined) with `next` in one transaction, and returns what
 * changed. Rows that are the same are left alone, so indexing again changes nothing.
 */
const write = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  messages: ReadonlyArray<SessionMessage.ID> | undefined,
  next: ReadonlyArray<Insert>,
  /** Messages whose files could not be checked: their rows that name a file keep it. A message that is gone has none. */
  unchecked?: ReadonlySet<string>,
) {
  return yield* db
    .transaction(() =>
      Effect.gen(function* () {
        const existing = yield* Effect.forEach(
          messages ? DatabaseBatch.batches(messages, 1, 1) : [undefined],
          (batch) =>
            db
              .select()
              .from(SessionAssetTable)
              .where(
                and(
                  eq(SessionAssetTable.session_id, sessionID),
                  batch ? inArray(SessionAssetTable.message_id, batch) : undefined,
                ),
              )
              .all()
              .pipe(Effect.orDie),
        ).pipe(Effect.map((pages) => new Map(pages.flat().map((row) => [row.id, row]))))
        const wanted = new Set(next.map((row) => row.id))
        const removed = [...existing.values()].filter(
          (row) => !wanted.has(row.id) && !(row.path !== null && unchecked?.has(row.message_id)),
        )
        const added: Row[] = []
        const updated: Row[] = []
        for (const row of next) {
          const current = existing.get(row.id)
          if (!current) {
            added.push(yield* db.insert(SessionAssetTable).values(row).returning().get().pipe(Effect.orDie))
            continue
          }
          // Unchecked, a row its file keyed doesn't fall back to the bytes it showed.
          if (same(current, row) || (current.path !== null && !row.path && unchecked?.has(row.message_id))) continue
          const changed = yield* db
            .update(SessionAssetTable)
            .set(row)
            .where(eq(SessionAssetTable.id, row.id))
            .returning()
            .get()
            .pipe(Effect.orDie)
          if (changed) updated.push(changed)
        }
        for (const batch of DatabaseBatch.batches(
          removed.map((row) => row.id),
          1,
        ))
          yield* db.delete(SessionAssetTable).where(inArray(SessionAssetTable.id, batch)).run().pipe(Effect.orDie)
        return { added, updated, removed } satisfies Diff
      }),
    )
    .pipe(Effect.orDie)
})

const COMPARED = [
  "seq",
  "position",
  "call_id",
  "source",
  "type",
  "mime",
  "name",
  "key",
  "blob_id",
  "path",
  "bytes",
  "width",
  "height",
  "duration_ms",
  "text",
  "environment_id",
  "time_created",
] as const satisfies ReadonlyArray<keyof Row & keyof Insert>

const same = (current: Row, next: Insert) =>
  COMPARED.every((column) => (current[column] ?? null) === (next[column] ?? null))

/** An environment a draft names that is not the session's own, resolved once per message. */
interface TargetEnvironment {
  readonly environment: Environment.Interface
  readonly home?: string
}

/**
 * What one message shows, as rows, and whether every file it names was checked. Corrupt messages show nothing rather
 * than stopping the index.
 */
const assetRows = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  place: Placement,
  environments: Environments.Interface,
  machinesEnabled: Effect.Effect<boolean>,
  row: typeof SessionMessageTable.$inferSelect,
) {
  const [message] = yield* SessionHistory.decodeMessageRowsWithRefs(db, [row]).pipe(
    Effect.catchTag("Session.MessageDecodeError", () => Effect.succeed([])),
  )
  if (!message) return { rows: [], checked: true }
  const drafts = extract(message, place.directory, place.home)
  const hashes = [...new Set(drafts.flatMap((draft) => (draft.hash ? [draft.hash] : [])))]
  const blobs = hashes.length === 0 ? new Map<string, Blob>() : yield* blobsOf(db, sessionID, hashes)
  // Cross-environment targets need both a server-local session and machines enabled. Otherwise a draft naming one
  // is dropped as though it named no file, so it is neither indexed nor left unchecked.
  const allowCrossEnv = !place.sandboxed && (yield* machinesEnabled)
  // Resolved once per named environment, so several mentions on one machine share its availability and home.
  const targets = new Map<Environment.ID, Option.Option<TargetEnvironment | undefined>>()
  if (allowCrossEnv)
    for (const id of new Set(drafts.flatMap((draft) => (draft.target ? [draft.target.environment] : [])))) {
      const availability = yield* environments.availability(id)
      // An unknown machine or workspace holds no file, while one that is merely offline or cold may hold it later.
      if (
        availability._tag === "Unavailable" &&
        (Schema.is(Machines.NotFound)(availability.error) || Schema.is(Workspace.NotFound)(availability.error))
      ) {
        targets.set(id, Option.some(undefined))
        continue
      }
      if (availability._tag !== "Ready") {
        targets.set(id, Option.none())
        continue
      }
      const environment = yield* environments.get(id)
      const home = environment.home
        ? yield* environment.home.pipe(
            Effect.timeout(CHECK_TIMEOUT),
            Effect.orElseSucceed(() => undefined),
          )
        : undefined
      targets.set(id, Option.some({ environment, home }))
    }
  // None for a draft whose file could not be checked, as in a cold sandbox, an offline machine or one that stopped
  // answering.
  const resolved = yield* Effect.forEach(
    drafts,
    (draft) => {
      if (draft.target) {
        if (!allowCrossEnv) return Effect.succeed(Option.some(undefined))
        const target = targets.get(draft.target.environment)!
        if (Option.isNone(target)) return Effect.succeed(Option.none())
        const ready = Option.getOrUndefined(target)
        if (!ready) return Effect.succeed(Option.some(undefined))
        return EnvironmentPath.resolvePrefixed({
          machine: draft.target.environment,
          written: draft.target.written,
          text: `${draft.target.environment}:${draft.target.written}`,
          rules: ready.environment.path,
          home: Effect.succeed(ready.home),
          rejectWindowsShare: true,
        }).pipe(
          Effect.flatMap((absolute) => findFile(ready.environment, [absolute], draft.type, draft.mime)),
          Effect.catchTags({
            "Machine.WindowsShareNotAllowed": () => Effect.succeed(Option.some(undefined)),
            "Machine.NotAbsolute": () => Effect.succeed(Option.some(undefined)),
          }),
        )
      }
      if (!draft.candidates) return Effect.succeed(Option.some(undefined))
      if (!place.environment) return Effect.succeed(Option.none())
      return findFile(place.environment, draft.candidates, draft.type, draft.mime)
    },
    { concurrency: 8 },
  )
  const keys = new Set<string>()
  const rows = drafts.flatMap((draft, index): Insert[] => {
    const found = resolved[index]!
    // Unchecked, a row that names a file keeps what it had, and one with bytes of its own shows them meanwhile.
    if (Option.isNone(found) && !draft.hash) return []
    const file = Option.getOrUndefined(found)
    const blob = draft.hash ? blobs.get(draft.hash) : undefined
    // A file's appearances share its environment and path, whatever bytes each showed.
    const key = file ? `file:${file.environmentID}:${file.path}` : draft.hash ? `sha256:${draft.hash}` : undefined
    // A file that is not there shows nothing, and a file the message shows twice shows once.
    if (!key || keys.has(key)) return []
    keys.add(key)
    // Code Mode matches returned files to reads by the full input path. Shorten it only for display.
    const name = draft.source === "tool" && draft.name ? pathFlavor(place.directory).basename(draft.name) : draft.name
    return [
      {
        id: `${message.id}:${draft.slot}`,
        session_id: sessionID,
        message_id: message.id,
        seq: row.seq,
        position: draft.position,
        call_id: draft.callID ?? null,
        source: draft.source,
        type: draft.type,
        mime: draft.mime,
        name: name ?? (file ? pathFlavor(file.path).basename(file.path) : null),
        key,
        blob_id: blob?.id ?? null,
        path: file?.path ?? null,
        environment_id: file ? file.environmentID : null,
        // The bytes it showed when the message holds them, whether or not they are stored as a blob; else the file's.
        bytes: blob?.bytes ?? draft.bytes ?? file?.bytes ?? null,
        width: blob?.width ?? draft.width ?? file?.width ?? null,
        height: blob?.height ?? draft.height ?? file?.height ?? null,
        duration_ms: blob?.duration_ms ?? draft.durationMs ?? file?.durationMs ?? null,
        text: draft.text ?? null,
        time_created: row.time_created,
      },
    ]
  })
  // Without a home, even a completed tool or reply naming ~/… can produce no candidates.
  const pendingHome =
    message.type === "assistant" && (!place.environment || (place.environment.home && place.home === undefined))
  return { rows, checked: !pendingHome && resolved.every(Option.isSome) }
})

type Blob = Pick<
  typeof BlobV2Table.$inferSelect,
  "id" | "hash" | "bytes" | "width" | "height" | "duration_ms" | "session_id"
>

/** The blob holding each hash's bytes that a message still references, the session's own first. */
const blobsOf = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID, hashes: string[]) {
  const pages = yield* Effect.forEach(DatabaseBatch.batches(hashes, 1, 1), (batch) =>
    db
      .select({
        id: BlobV2Table.id,
        hash: BlobV2Table.hash,
        bytes: BlobV2Table.bytes,
        width: BlobV2Table.width,
        height: BlobV2Table.height,
        duration_ms: BlobV2Table.duration_ms,
        session_id: BlobV2Table.session_id,
      })
      .from(BlobV2Table)
      .where(
        and(
          inArray(BlobV2Table.hash, batch as Array<typeof BlobV2Table.$inferSelect.hash>),
          sql`exists (select 1 from ${BlobRefTable} where ${BlobRefTable.blob_id} = ${BlobV2Table.id} and ${BlobRefTable.session_id} = ${sessionID})`,
        ),
      )
      .orderBy(asc(BlobV2Table.time_created))
      .all()
      .pipe(Effect.orDie),
  )
  const found = new Map<string, Blob>()
  for (const row of pages.flat()) {
    const current = found.get(row.hash)
    if (!current || (current.session_id !== sessionID && row.session_id === sessionID)) found.set(row.hash, row)
  }
  return found
})

/**
 * The first candidate that is a file in the session's environment, with its size and what its header says, or none
 * when the environment could not say: it failed, or took longer than {@link CHECK_TIMEOUT}. A document has no
 * dimensions, and an empty file no header, so neither is probed: the read would only cost I/O.
 */
const findFile = (
  environment: Environment.Interface,
  candidates: ReadonlyArray<string>,
  type: SessionAsset.Type,
  mime: string,
) =>
  Effect.gen(function* () {
    for (const candidate of candidates) {
      const info = yield* fileInfo(environment, candidate)
      if (info?.type !== "file") continue
      if (type === "document" || info.size === 0)
        return { environmentID: environment.id, path: candidate, bytes: info.size }
      const probed = yield* probeFile(environment, candidate, info.size, mime)
      return {
        environmentID: environment.id,
        path: candidate,
        bytes: info.size,
        width: probed?.width,
        height: probed?.height,
        durationMs: probed?.durationMs,
      }
    }
    return undefined
  }).pipe(
    Effect.timeout(CHECK_TIMEOUT),
    Effect.map(Option.some),
    Effect.catchTags({
      "Environment.Failed": () => Effect.succeed(Option.none()),
      TimeoutError: () => Effect.succeed(Option.none()),
    }),
  )

// Follows a final symlink. A path that is missing, not a file, or that the environment refuses, as one too long,
// unreadable or looping, names no file there, and the next candidate is tried. A dropped link or an environment that
// can't take work fails: then nothing is known.
const fileInfo = (environment: Environment.Interface, path: string) =>
  environment.files.stat(path).pipe(
    Effect.flatMap((info) =>
      info.type === "symlink"
        ? environment.files.read(path, { offset: 0, length: 0 }).pipe(Effect.map((read) => read.info))
        : Effect.succeed(info),
    ),
    Effect.catchTags({
      "Environment.NotFound": () => Effect.succeed(undefined),
      "Environment.WrongKind": () => Effect.succeed(undefined),
      "Environment.Failed": (error) =>
        error.transient !== true && environment.available ? Effect.succeed(undefined) : Effect.fail(error),
    }),
  )

/**
 * What a file's header, and for some formats its tail, say about it. Reads at most {@link MediaProbe.PROBE_HEAD_BYTES},
 * and only a local file whose header asks for it gets its tail read too, so a large remote file is never pulled. A read
 * that fails says nothing: probing must never make a file look missing.
 */
const probeFile = (environment: Environment.Interface, path: string, size: number, mime: string) =>
  Effect.gen(function* () {
    const head = yield* readBytes(environment.files, path, 0, Math.min(size, MediaProbe.PROBE_HEAD_BYTES))
    if (!head) return undefined
    const tailLen = Math.min(size - head.byteLength, MediaProbe.PROBE_TAIL_BYTES)
    const tail =
      environment.local && size > head.byteLength && tailLen > 0 && MediaProbe.needsTail(head, mime)
        ? yield* readBytes(environment.files, path, size - tailLen, tailLen)
        : undefined
    return MediaProbe.probe(head, { mime, tail, totalBytes: size })
  }).pipe(
    // Its own short timeout: a slow read says nothing about the file instead of timing out the whole check.
    Effect.timeout("2 seconds"),
    Effect.orElseSucceed(() => undefined),
  )

const readBytes = (files: Environment.Interface["files"], path: string, offset: number, length: number) =>
  files.read(path, { offset, length }).pipe(
    Effect.map((read) => read.bytes),
    Effect.orElseSucceed(() => undefined),
  )

/** Where a completed copy or move wrote, from its input or its output. */
function transferTarget(input: Readonly<Record<string, unknown>>, state: SessionMessage.ToolStateCompleted) {
  if (typeof input.to === "string") return input.to
  const output = "output" in state ? state.output : undefined
  if (typeof output === "string") return output
  if (typeof output !== "object" || output === null || !("to" in output) || typeof output.to !== "string") return
  return output.to
}

/** One asset a message shows, before its bytes or file are looked up. */
interface Draft {
  readonly slot: string
  /** Where it is in its message, from its part's index and its own within the part, so it never moves. */
  readonly position: number
  readonly source: SessionAsset.Source
  readonly type: SessionAsset.Type
  readonly mime: string
  readonly name?: string
  readonly callID?: string
  /** The SHA-256 of its bytes, stored or inline. */
  readonly hash?: string
  readonly bytes?: number
  /** What its inline bytes say, when the message holds them. */
  readonly width?: number
  readonly height?: number
  readonly durationMs?: number
  /** The paths it may be at, most likely first. */
  readonly candidates?: ReadonlyArray<string>
  /** The environment and path it was written at, when it names another machine or workspace. */
  readonly target?: { readonly environment: Environment.ID; readonly written: string }
  /** How a reply named it, as written. */
  readonly text?: string
}

/** The environment and path a prefixed path names, as `linux:/work/a.png` or `local:~/a.png`. */
function parseTarget(value: string) {
  const parsed = EnvironmentPath.parse(value)
  return parsed ? { environment: parsed.environment, written: parsed.path } : undefined
}

// A part holds fewer items than this.
const SLOTS = 1_000_000
const ordinal = (part: number, item: number) => part * SLOTS + item

const GENERATORS = ["generate_image", "experimental_image_generate", "generate_video", "experimental_video_generate"]

/** The assets a message shows, in order. Reads nothing: bytes, blobs and files are looked up afterwards. */
export function extract(message: SessionMessage.Info | SessionStored.User, directory: string, home?: string): Draft[] {
  const flavor = pathFlavor(directory)
  // A UNC path, a device path or a protocol-relative URL names another host, which a check would contact, whatever
  // named it: only the session's own folder may be on one. What is left with no path and no bytes shows nothing.
  const reachable = (file: string) => {
    if (!networkPath(file)) return true
    const relative = flavor.relative(directory, file)
    return networkPath(directory) && !relative.startsWith("..") && !flavor.isAbsolute(relative)
  }
  return draftsOf(message, directory, home).flatMap((draft): Draft[] => {
    if (!draft.candidates) return [draft]
    const candidates = draft.candidates.filter(reachable)
    if (candidates.length > 0) return [{ ...draft, candidates }]
    // Its bytes still show, and as it names no file there is nothing to check.
    return draft.hash ? [{ ...draft, candidates: undefined }] : []
  })
}

const nestedFile = Schema.is(
  Schema.Struct({
    tool: Schema.Literals(["read", "write"]),
    status: Schema.Literal("completed"),
    input: Schema.Struct({ path: Schema.String }),
  }),
)

const nestedTransfer = Schema.is(
  Schema.Struct({
    tool: Schema.Literals(["machine.copy", "machine.move", "machine_copy", "machine_move"]),
    status: Schema.Literal("completed"),
    input: Schema.Struct({ to: Schema.String }),
  }),
)

/** The tools that write a file where they were told, so the file it wrote is an asset. */
const TRANSFERS: ReadonlySet<string> = new Set(["machine.copy", "machine.move", "machine_copy", "machine_move"])

function draftsOf(message: SessionMessage.Info | SessionStored.User, directory: string, home?: string): Draft[] {
  if (message.type === "user")
    return [
      ...(message.files ?? []).flatMap((file, index): Draft[] => {
        const type = assetType(file.mime, file.name)
        if (!type) return []
        const bytes = "uri" in file ? undefined : Buffer.from(file.data, "base64")
        // A document has no dimensions to find, so its bytes are never probed.
        const probed = bytes && type !== "document" ? MediaProbe.probe(bytes, { mime: file.mime }) : undefined
        // The file it was read from, while it is still there, gives it the file's key, as a reply naming it later has.
        const from = file.source.type === "uri" ? localFile(file.source.uri, directory) : undefined
        return [
          {
            slot: `file:${index}`,
            position: ordinal(0, index),
            source: "user",
            type,
            mime: file.mime,
            name: file.name,
            hash: "uri" in file ? SessionStored.refHash(file.uri) : sha256(bytes!),
            bytes: bytes?.length,
            width: probed?.width,
            height: probed?.height,
            durationMs: probed?.durationMs,
            ...(from ? { candidates: [from] } : {}),
          },
        ]
      }),
      ...attachments(message.metadata, directory),
    ]
  if (message.type === "synthetic") return generated(message.text, message.metadata)
  if (message.type !== "assistant") return []
  const flavor = pathFlavor(directory)
  // A machine-qualified path is never a relative path on this machine.
  const resolve = (name: string) => {
    if (EnvironmentPath.isHomePath(name, flavor)) return home ? flavor.join(home, name.slice(1)) : undefined
    if (EnvironmentPath.parse(name) || name.includes("://")) return undefined
    return flavor.resolve(directory, name)
  }
  const tools = message.content.flatMap((part, at): Draft[] => {
    // A failed call's output isn't something the session made.
    if (part.type !== "tool" || part.state.status !== "completed") return []
    const input = part.state.input
    const named = [input.path, input.filePath, input.file_path].find(
      (value): value is string => typeof value === "string",
    )
    const source: SessionAsset.Source = GENERATORS.includes(part.name) ? "generated" : "tool"
    const content = part.state.content ?? []
    // Code Mode flattens file results onto execute. Read preserves its input path in the file name, so join
    // by that name, never by the order parallel calls completed.
    const calls = part.name === "execute" ? part.state.metadata?.toolCalls : undefined
    const nested = Array.isArray(calls)
      ? calls.flatMap((call, index) => (nestedFile(call) ? [{ call, index }] : []))
      : []
    const nestedTransfers = Array.isArray(calls)
      ? calls.flatMap((call, index) => (nestedTransfer(call) ? [{ call, index }] : []))
      : []
    const reads = new Set(nested.flatMap(({ call }) => (call.tool === "read" ? [call.input.path] : [])))
    const directRead = part.name === "read" ? named : undefined
    const files = content.flatMap((item, index): Draft[] => {
      if (item.type !== "file") return []
      const type = assetType(item.mime, item.name)
      if (!type) return []
      const common = {
        slot: `tool:${part.id}:${index}`,
        position: ordinal(at, index),
        source,
        type,
        mime: item.mime,
        name: item.name,
        callID: part.id,
      }
      // What `read` shows is a file: its appearances share the file's key, and it stays current.
      const readPath = item.name && reads.has(item.name) ? item.name : directRead
      const target = readPath ? parseTarget(readPath) : undefined
      const resolved = target || !readPath ? undefined : resolve(readPath)
      const read = target ? { target } : resolved ? { candidates: [resolved] } : {}
      // Any tool may return a URI, so a malformed `media:` one falls through to name nothing.
      if (Schema.is(SessionStored.Ref)(item.uri)) return [{ ...common, ...read, hash: SessionStored.refHash(item.uri) }]
      const data = /^data:[^,]*;base64,(.+)$/s.exec(item.uri)?.[1]
      if (data) {
        const bytes = Buffer.from(data, "base64")
        const probed = type === "document" ? undefined : MediaProbe.probe(bytes, { mime: item.mime })
        return [
          {
            ...common,
            ...read,
            hash: sha256(bytes),
            bytes: bytes.length,
            width: probed?.width,
            height: probed?.height,
            durationMs: probed?.durationMs,
          },
        ]
      }
      const file = localFile(item.uri, directory)
      return file ? [{ ...common, candidates: [file] }] : []
    })
    // A document read as text has no file item; the completed call is its only record.
    const pathDraft = (tool: "read" | "write", path: string, index?: number): Draft[] => {
      const target = parseTarget(path)
      const rules = target ? pathFlavor(target.written) : flavor
      const mime = assetMime(target ? target.written : path, rules)
      if (!mime) return []
      const type = assetType(mime)
      if (!type || (tool === "read" && type !== "document")) return []
      const resolved = target ? undefined : resolve(path)
      if (!target && !resolved) return []
      const slot = `${tool === "read" ? "read" : "written"}:${part.id}`
      return [
        {
          slot: index === undefined ? slot : `${slot}:${index}`,
          position: ordinal(at, content.length + (index ?? 0)),
          source: tool === "read" ? "tool" : "written",
          type,
          mime,
          callID: part.id,
          ...(target ? { target } : { candidates: [resolved!] }),
        },
      ]
    }
    const transferDraft = (to: string, callID: string, index?: number): Draft[] => {
      const target = parseTarget(to)
      const rules = target ? pathFlavor(target.written) : flavor
      const mime = assetMime(target ? target.written : to, rules)
      if (!mime) return []
      const type = assetType(mime)
      if (!type) return []
      const resolved = target ? undefined : resolve(to)
      if (!target && !resolved) return []
      const slot = `written:${callID}`
      return [
        {
          slot: index === undefined ? slot : `${slot}:${index}`,
          position: ordinal(at, content.length + (index ?? 0)),
          source: "written",
          type,
          mime,
          callID,
          ...(target ? { target } : { candidates: [resolved!] }),
        },
      ]
    }
    if (part.name === "execute") {
      const returned = new Set(files.map((file) => file.name))
      return [
        ...files,
        ...nested.flatMap(({ call, index }) => {
          if (call.tool === "read" && returned.has(call.input.path)) return []
          return pathDraft(call.tool, call.input.path, index)
        }),
        ...nestedTransfers.flatMap(({ call, index }) => transferDraft(call.input.to, part.id, index)),
      ]
    }
    if (TRANSFERS.has(part.name)) {
      const to = transferTarget(input, part.state)
      return to ? [...files, ...transferDraft(to, part.id)] : files
    }
    if (named && part.name === "write") return [...files, ...pathDraft("write", named)]
    if (named && part.name === "read" && !files.length) return pathDraft("read", named)
    return files
  })
  // A reply is read once it is finished, not while it streams.
  if (message.time.completed === undefined) return tools
  const texts = message.content.flatMap((part, at) => (part.type === "text" ? [{ text: part.text, at }] : []))
  const replies = mentionedReplyAssets(
    texts.map((part) => part.text),
    directory,
    home,
  ).flatMap((mentions, part) =>
    mentions.flatMap((mention, index): Draft[] => {
      if (mention.kind === "local")
        return [
          {
            slot: `text:${part}:${index}`,
            position: ordinal(texts[part]!.at, index),
            source: "reply",
            type: assetType(mention.mime)!,
            mime: mention.mime,
            candidates: mention.candidates,
            text: mention.text,
          },
        ]
      // A name `parse` reads back is a machine, a workspace or `local`; anything else is not an environment.
      const parsed = EnvironmentPath.parse(`${mention.environment}:${mention.path}`)
      if (!parsed) return []
      return [
        {
          slot: `text:${part}:${index}`,
          position: ordinal(texts[part]!.at, index),
          source: "reply",
          type: assetType(mention.mime)!,
          mime: mention.mime,
          target: { environment: parsed.environment, written: parsed.path },
          text: mention.text,
        },
      ]
    }),
  )
  return [...tools, ...replies]
}

// Desktop sends a file the model can't take inline, as a video or one over 20 MB, as a path on the server, listed in
// the message's metadata. A malformed entry is skipped rather than the rest.
const decodeAttachments = Schema.decodeUnknownOption(Schema.Struct({ attachments: Schema.Array(Schema.Unknown) }))
const decodeAttachment = Schema.decodeUnknownOption(
  Schema.Struct({ name: Schema.String, mime: Schema.String, path: Schema.String }),
)

function attachments(metadata: unknown, directory: string): Draft[] {
  const listed = Option.getOrUndefined(decodeAttachments(metadata))?.attachments ?? []
  return listed.flatMap((entry, index): Draft[] => {
    const attachment = Option.getOrUndefined(decodeAttachment(entry))
    if (!attachment) return []
    // Desktop normalizes text-like path attachments to text/plain, including RTF and SVG.
    const named = attachment.mime === "text/plain" ? assetMime(attachment.name) : undefined
    const mime = named === "application/rtf" || named === "image/svg+xml" ? named : attachment.mime
    const type = assetType(mime, attachment.name)
    if (!type) return []
    const target = parseTarget(attachment.path)
    return [
      {
        slot: `attachment:${index}`,
        position: ordinal(1, index),
        source: "user",
        type,
        mime,
        name: attachment.name,
        ...(target ? { target } : { candidates: [pathFlavor(directory).resolve(directory, attachment.path)] }),
      },
    ]
  })
}

// A notice names the saved files, server paths: `Saved image: <path> (<model>).`, `Saved 2 images: <path>, <path>
// (<model>).`, `Saved 1 of 2 images: <path> (<model>); stopped at …`, `Saved video: <path>.` or `Saved 2 videos: <path>,
// <path>.`
function generated(text: string, metadata: Readonly<Record<string, unknown>> | undefined): Draft[] {
  if (!GENERATORS.includes(String(metadata?.source)) || metadata?.state !== "completed") return []
  const images = /Saved (?:image|\d+(?: of \d+)? images): (.+?) \([^()\r\n]+\)(?:\.$|; stopped at )/m
    .exec(text)?.[1]
    ?.split(", ")
  const videos = /Saved (?:video|\d+ videos): (.+)\.$/m.exec(text)?.[1]?.split(", ")
  return (images ?? videos ?? [])
    .filter((file) => /^(?:\/|[a-z]:[\\/])/i.test(file))
    .flatMap((file, index): Draft[] => {
      // Only media is generated: a name with another extension is taken for what the notice says it saved.
      const named = assetMime(file, pathFlavor(file))
      const mime = named && assetType(named) !== "document" ? named : images ? "image/png" : "video/mp4"
      return [
        {
          slot: `generated:${index}`,
          position: ordinal(0, index),
          source: "generated",
          type: assetType(mime)!,
          mime,
          candidates: [file],
        },
      ]
    })
}

// A `file:` URL's path in the server's own flavor, so it keys the same file as a path written out does.
function localFile(uri: string, directory: string) {
  const file = /^file:/i.test(uri) ? fileURLPath(uri) : undefined
  return file === undefined ? undefined : pathFlavor(directory).resolve(directory, file)
}

const sha256 = (bytes: Uint8Array) => createHash("sha256").update(bytes).digest("hex")

const fileContent = (data: SQLiteColumn) => sql`instr(${data}, '"type":"file"')`
// Direct calls use name; Code Mode keeps nested calls in metadata.toolCalls with a tool field.
const writeCall = (data: SQLiteColumn) => sql`(instr(${data}, '"name":"write"') or instr(${data}, '"tool":"write"'))`
const readCall = (data: SQLiteColumn) => sql`(instr(${data}, '"name":"read"') or instr(${data}, '"tool":"read"'))`
const transferCall = (data: SQLiteColumn) =>
  sql`(instr(${data}, '"name":"machine_copy"') or instr(${data}, '"name":"machine_move"') or instr(${data}, '"tool":"machine.copy"') or instr(${data}, '"tool":"machine.move"') or instr(${data}, '"tool":"machine_copy"') or instr(${data}, '"tool":"machine_move"'))`
// LIKE folds ASCII case, as `.PNG` counts too. The extensions are constants written into the statement, so it binds
// none of them.
const namesMedia = (data: SQLiteColumn): SQL =>
  or(...Object.keys(ASSET_EXTENSIONS).map((extension) => sql`${data} like ${sql.raw(`'%${extension}%'`)}`))!

/** The base64 bytes an asset's message still holds inline for its slot, if it holds any. */
function inlineBytes(message: SessionMessage.MediaInfo, asset: SessionAsset.Info) {
  const prefix = `${asset.messageID}:`
  if (!asset.id.startsWith(prefix)) return undefined
  const slot = asset.id.slice(prefix.length)
  if (slot.startsWith("file:")) return userFileBytes(message, slot)
  if (slot.startsWith("tool:")) return toolFileBytes(message, slot)
  return undefined
}

function userFileBytes(message: SessionMessage.MediaInfo, slot: string) {
  if (message.type !== "user") return undefined
  const index = Number(slot.slice("file:".length))
  const file = Number.isInteger(index) ? message.files?.[index] : undefined
  if (!file || !("data" in file)) return undefined
  return Buffer.from(file.data, "base64")
}

function toolFileBytes(message: SessionMessage.MediaInfo, slot: string) {
  if (message.type !== "assistant") return undefined
  const separator = slot.lastIndexOf(":")
  if (separator <= "tool:".length) return undefined
  const callID = slot.slice("tool:".length, separator)
  const index = Number(slot.slice(separator + 1))
  if (!Number.isInteger(index)) return undefined
  const part = message.content.find(
    (part): part is SessionMessage.AssistantTool & { readonly state: SessionMessage.ToolStateCompleted } =>
      part.type === "tool" && part.id === callID && part.state.status === "completed",
  )
  if (!part) return undefined
  const item = part.state.content[index]
  if (item?.type !== "file") return undefined
  const match = /^data:[^,]*;base64,([\s\S]*)$/i.exec(item.uri)
  return match ? Buffer.from(match[1]!, "base64") : undefined
}

function toInfo(row: Row): SessionAsset.Info {
  return {
    id: row.id,
    sessionID: row.session_id,
    messageID: row.message_id,
    callID: row.call_id ?? undefined,
    source: row.source,
    type: row.type,
    mime: row.mime,
    name: row.name ?? undefined,
    key: row.key,
    blobID: row.blob_id ?? undefined,
    path: row.path ?? undefined,
    environmentID: row.environment_id ?? undefined,
    bytes: row.bytes ?? undefined,
    size: row.width !== null && row.height !== null ? { width: row.width, height: row.height } : undefined,
    durationMs: row.duration_ms ?? undefined,
    text: row.text ?? undefined,
    time: { created: row.time_created, updated: row.time_updated },
  }
}
