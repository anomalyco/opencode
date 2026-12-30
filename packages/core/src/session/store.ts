export * as SessionStore from "./store.js"

import { and, asc, desc, eq, gt, inArray, isNotNull, isNull, lt, ne, or, sql, type SQL } from "drizzle-orm"
import { Clock, Context, Effect, Layer, Option, Schema } from "effect"
import { Model } from "@opencode/schema/model"
import { Project } from "@opencode/schema/project"
import { Workspace } from "@opencode/schema/workspace"
import { AbsolutePath, PositiveInt, RelativePath } from "@opencode/schema/schema"
import { Database } from "../database/database.js"
import { ProjectTable } from "../project/sql.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { SessionHistory } from "./history.js"
import { MessageDecodeError } from "./error.js"
import { SessionMessage } from "./message.js"
import { Session } from "@opencode/schema/session"
import { ExecutionProcessTable, SessionMessageTable, SessionTable } from "./sql.js"
import { JobTable } from "../job/sql.js"
import { fromRow } from "./info.js"
import { SessionSide } from "./side.js"
import { LiveText } from "./runner/live-text.js"
import { LiveToolMetadata } from "./runner/live-tool-metadata.js"

const ListInputBase = {
  workspaceID: Workspace.ID.pipe(Schema.optional),
  search: Schema.String.pipe(Schema.optional),
  limit: PositiveInt.pipe(Schema.optional),
  order: Schema.Literals(["asc", "desc"]).pipe(Schema.optional),
  parentID: Schema.NullOr(Session.ID).pipe(Schema.optional),
  archived: Schema.Boolean.pipe(Schema.optional),
  anchor: Session.ListAnchor.pipe(Schema.optional),
}

const ListDirectoryInput = Schema.Struct({
  ...ListInputBase,
  directory: AbsolutePath,
})

const ListProjectInput = Schema.Struct({
  ...ListInputBase,
  project: Project.ID,
  subpath: RelativePath.pipe(Schema.optional),
})

const ListAllInput = Schema.Struct(ListInputBase)

export const ListInput = Schema.Union([ListDirectoryInput, ListProjectInput, ListAllInput])
export type ListInput = typeof ListInput.Type

export type MessagesInput = {
  sessionID: Session.ID
  limit?: number
  order?: "asc" | "desc"
  type?: SessionMessage.Type
  cursor?: {
    id: SessionMessage.ID
    direction: "previous" | "next"
  }
}

export interface Owner {
  readonly id: string
  readonly generation: number
  readonly managed: boolean
  readonly heartbeatTtlMs: number
  /** Disable background heartbeat timers in single-tenant hibernatable runtimes (e.g. Durable Objects). */
  readonly heartbeat?: boolean
}

export class OwnerUnavailable extends Schema.TaggedError<OwnerUnavailable>()("Session.OwnerUnavailable", {
  sessionID: Schema.String,
  ownerID: Schema.String,
}) {}

export interface Interface {
  readonly get: (sessionID: Session.ID) => Effect.Effect<Session.Info | undefined>
  readonly listSides: (sessionID: Session.ID) => Effect.Effect<Session.Info[]>
  readonly sideParent: (sessionID: Session.ID) => Effect.Effect<Session.ID | undefined>
  readonly list: (input?: ListInput) => Effect.Effect<Session.Info[]>
  readonly messages: (input: MessagesInput) => Effect.Effect<SessionMessage.Info[], MessageDecodeError>
  readonly context: (sessionID: Session.ID) => Effect.Effect<SessionMessage.Info[], MessageDecodeError>
  /** The model the Session's latest assistant message ran on, read without loading the message. */
  readonly lastModel: (sessionID: Session.ID) => Effect.Effect<Model.Ref | undefined>
  /**
   * The newest completed, error-free assistant message above the sequence
   * bound. Reads newest-first in pages so a long run of incomplete steps does
   * not decode the whole history.
   */
  readonly lastAssistantAfter: (input: {
    readonly sessionID: Session.ID
    readonly afterSeq?: number
  }) => Effect.Effect<SessionMessage.Assistant | undefined, MessageDecodeError>
  /**
   * The final completed, error-free assistant message of each turn (idle-delimited)
   * above the sequence bound, oldest first. Intermediate tool-calling narration in a
   * turn is skipped. Switching to every assistant message is a one-line change in the
   * reducer below.
   */
  readonly turnFinalAssistantsAfter: (input: {
    readonly sessionID: Session.ID
    readonly afterSeq?: number
  }) => Effect.Effect<ReadonlyArray<SessionMessage.Assistant>, MessageDecodeError>
  readonly message: (
    messageID: SessionMessage.ID,
  ) => Effect.Effect<{ readonly sessionID: Session.ID; readonly message: SessionMessage.Info } | undefined>
  /** {@link Interface.messages} for clients that fetch media themselves: files stored in `blob` stay `media:` refs. */
  readonly messagesWithRefs: (input: MessagesInput) => Effect.Effect<SessionMessage.MediaInfo[], MessageDecodeError>
  /** {@link Interface.message} for clients that fetch media themselves. */
  readonly messageWithRefs: (
    messageID: SessionMessage.ID,
  ) => Effect.Effect<{ readonly sessionID: Session.ID; readonly message: SessionMessage.MediaInfo } | undefined>
  /**
   * Sessions holding an execution claim, including directly driven children.
   */
  readonly listSuspended: () => Effect.Effect<ReadonlyArray<Session.ID>>
  /**
   * Records the execution claim: the durable write-ahead intent that a turn is
   * (or was) in flight. Set when execution starts; a claim that survives to the
   * next boot marks a turn that never completed — its process crashed or shut
   * down mid-turn.
   */
  readonly claim: (sessionID: Session.ID) => Effect.Effect<void>
  /** Acquires a fenced claim or rejects a live foreign owner with an explicit conflict. */
  readonly claimOwned: (sessionID: Session.ID, owner: Owner) => Effect.Effect<number, OwnerUnavailable>
  /** Releases only the caller's current owner and claim generation. */
  readonly releaseOwned: (sessionID: Session.ID, owner: Owner, claimGeneration?: number) => Effect.Effect<boolean>
  /** Drops claim, resume accounting, and doorbell only for the caller's current owner and generation. */
  readonly abandonOwned: (sessionID: Session.ID, owner: Owner, claimGeneration?: number) => Effect.Effect<boolean>
  readonly registerOwner: (owner: Owner) => Effect.Effect<void>
  readonly heartbeatOwner: (owner: Owner) => Effect.Effect<void>
  readonly ownerLive: (ownerID: string, generation: number) => Effect.Effect<boolean>
  /** Undefined when no process registration exists, allowing legacy claim-heartbeat fallback. */
  readonly ownerLiveness: (ownerID: string, generation: number) => Effect.Effect<boolean | undefined>
  readonly assertOwned: (
    sessionID: Session.ID,
    owner: Owner,
    claimGeneration?: number,
  ) => Effect.Effect<void, OwnerUnavailable>
  /** Allows a normally released claim to finish background work, but rejects successors and retirement. */
  readonly assertOwnedOrIdle: (
    sessionID: Session.ID,
    owner: Owner,
    claimGeneration?: number,
  ) => Effect.Effect<void, OwnerUnavailable>
  readonly countResumeOwned: (
    sessionID: Session.ID,
    owner: Owner,
  ) => Effect.Effect<{ readonly attempts: number; readonly generation: number } | undefined, OwnerUnavailable>
  /**
   * Releases the claim and resets resume accounting. Terminal events call this on commit. The
   * doorbell is left alone: work recorded during settlement still needs a successor.
   */
  readonly release: (sessionID: Session.ID) => Effect.Effect<void>
  /**
   * Abandons every Session nobody will drain again, with its whole subtree: children whose parent
   * was deleted, and Code Mode workers (`agent()` and `agents.start()` children), idle or not,
   * whose script died with the previous process (marked by `agentMarker`, the metadata key whose
   * `childID` names the Session itself). Callers keep the workers they still hold open. Clears their claims and
   * doorbells and deletes the still-running Job rows they own or are, so no Job resume revives
   * them; settled reports stay for the caller to deliver without waking anyone. Sessions in `keep`
   * (and, when `owner` is supplied, any Session currently held by a live foreign owner) and their
   * subtrees are left alone. Returns the abandoned Session IDs that had state to clear or own Job rows.
   */
  readonly abandonSubtrees: (input: {
    readonly marker?: string
    readonly keep?: ReadonlySet<Session.ID>
    readonly owner?: Owner
    readonly dryRun?: boolean
  }) => Effect.Effect<ReadonlyArray<Session.ID>>
  /**
   * Durably counts one more resume of an orphaned claim, returning the new
   * total — or undefined when the Session no longer exists.
   */
  readonly countResume: (sessionID: Session.ID) => Effect.Effect<number | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionStore") {}

const decodeModelRef = Schema.decodeUnknownOption(Schema.fromJsonString(Model.Ref))

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const { db } = yield* Database.Service

    /** One page of a session's message rows, oldest first within the page when paging backwards. */
    const messageRows = Effect.fnUntraced(function* (input: MessagesInput) {
      const direction = input.cursor?.direction ?? "next"
      const requestedOrder = input.order ?? "desc"
      const order = direction === "previous" ? (requestedOrder === "asc" ? "desc" : "asc") : requestedOrder
      const anchor = input.cursor
        ? yield* db
            .select({ seq: SessionMessageTable.seq })
            .from(SessionMessageTable)
            .where(
              and(eq(SessionMessageTable.session_id, input.sessionID), eq(SessionMessageTable.id, input.cursor.id)),
            )
            .get()
            .pipe(Effect.orDie)
        : undefined
      if (input.cursor && !anchor) return []
      const boundary = anchor
        ? order === "asc"
          ? gt(SessionMessageTable.seq, anchor.seq)
          : lt(SessionMessageTable.seq, anchor.seq)
        : undefined
      const query = db
        .select()
        .from(SessionMessageTable)
        .where(
          and(
            eq(SessionMessageTable.session_id, input.sessionID),
            boundary,
            input.type === undefined ? undefined : eq(SessionMessageTable.type, input.type),
          ),
        )
        .orderBy(order === "asc" ? asc(SessionMessageTable.seq) : desc(SessionMessageTable.seq))
      const rows = yield* (input.limit === undefined ? query.all() : query.limit(input.limit).all()).pipe(Effect.orDie)
      return direction === "previous" ? rows.toReversed() : rows
    })

    const messageRow = (messageID: SessionMessage.ID) =>
      db.select().from(SessionMessageTable).where(eq(SessionMessageTable.id, messageID)).get().pipe(Effect.orDie)

    const processLive = Effect.fnUntraced(function* (ownerID: string, generation: number) {
      const row = yield* db
        .select()
        .from(ExecutionProcessTable)
        .where(eq(ExecutionProcessTable.id, ownerID))
        .get()
        .pipe(Effect.orDie)
      if (!row) return undefined
      if (generation !== 0 && row.generation !== generation) return false
      const now = yield* Clock.currentTimeMillis
      return row.retired_at === null && row.heartbeat_expires_at > now
    })

    const ownerLive = (ownerID: string, generation: number) =>
      processLive(ownerID, generation).pipe(Effect.map((live) => live ?? false))

    const claimOwned = (sessionID: Session.ID, owner: Owner, attempt = 0): Effect.Effect<number, OwnerUnavailable> =>
      Effect.gen(function* () {
        if (attempt >= 3) return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        if ((yield* processLive(owner.id, owner.generation)) === false)
          return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        const row = yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get().pipe(Effect.orDie)
        if (!row) return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        const now = yield* Clock.currentTimeMillis
        const heartbeat = now + owner.heartbeatTtlMs
        const currentGeneration = row.execution_generation ?? 0
        const registeredLive = row.execution_owner
          ? yield* processLive(row.execution_owner, row.execution_owner_generation ?? 0)
          : undefined
        const sameOwner = row.execution_owner === owner.id && row.execution_owner_generation === owner.generation
        if (sameOwner && registeredLive !== false) {
          const renewed = yield* db
            .update(SessionTable)
            .set({
              time_suspended: row.time_suspended ?? now,
              execution_heartbeat_expires_at: heartbeat,
              time_updated: sql`${SessionTable.time_updated}`,
            })
            .where(
              and(
                eq(SessionTable.id, sessionID),
                eq(SessionTable.execution_owner, owner.id),
                eq(SessionTable.execution_owner_generation, owner.generation),
                eq(SessionTable.execution_generation, currentGeneration),
              ),
            )
            .returning({ generation: SessionTable.execution_generation })
            .get()
            .pipe(Effect.orDie)
          if (renewed) return renewed.generation!
        } else {
          const heartbeatLive = (row.execution_heartbeat_expires_at ?? 0) > now
          if (row.execution_owner && (registeredLive ?? heartbeatLive))
            return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        }

        const nextGeneration = currentGeneration + 1
        const acquired = yield* db
          .update(SessionTable)
          .set({
            time_suspended: now,
            execution_owner: owner.id,
            execution_owner_generation: owner.generation,
            execution_generation: nextGeneration,
            execution_heartbeat_expires_at: heartbeat,
            time_updated: sql`${SessionTable.time_updated}`,
          })
          .where(
            and(
              eq(SessionTable.id, sessionID),
              row.execution_generation === null
                ? isNull(SessionTable.execution_generation)
                : eq(SessionTable.execution_generation, row.execution_generation),
              row.execution_owner === null
                ? isNull(SessionTable.execution_owner)
                : eq(SessionTable.execution_owner, row.execution_owner),
              row.execution_owner_generation === null
                ? isNull(SessionTable.execution_owner_generation)
                : eq(SessionTable.execution_owner_generation, row.execution_owner_generation),
            ),
          )
          .returning({ generation: SessionTable.execution_generation })
          .get()
          .pipe(Effect.orDie)
        if (acquired) return acquired.generation!
        return yield* claimOwned(sessionID, owner, attempt + 1)
      })

    const registerOwner = Effect.fnUntraced(function* (owner: Owner) {
      return yield* db
        .transaction((tx) =>
          Effect.gen(function* () {
            const now = yield* Clock.currentTimeMillis
            const existing = yield* tx
              .select()
              .from(ExecutionProcessTable)
              .where(eq(ExecutionProcessTable.id, owner.id))
              .get()
              .pipe(Effect.orDie)
            // A stale registration cannot clear retirement or replace a newer
            // process generation. Treat it as a no-op, never as new liveness.
            if (existing && existing.generation >= owner.generation) {
              if (existing.retired_at !== null || existing.generation > owner.generation) return
              return yield* tx
                .update(ExecutionProcessTable)
                .set({ heartbeat_expires_at: now + owner.heartbeatTtlMs })
                .where(eq(ExecutionProcessTable.id, owner.id))
                .run()
                .pipe(Effect.orDie)
            }
            if (owner.managed) {
              yield* tx
                .update(ExecutionProcessTable)
                .set({ retired_at: now })
                .where(
                  and(
                    eq(ExecutionProcessTable.managed, true),
                    ne(ExecutionProcessTable.id, owner.id),
                    isNull(ExecutionProcessTable.retired_at),
                  ),
                )
                .run()
                .pipe(Effect.orDie)
            }
            yield* tx
              .insert(ExecutionProcessTable)
              .values({
                id: owner.id,
                generation: owner.generation,
                managed: owner.managed,
                heartbeat_expires_at: now + owner.heartbeatTtlMs,
                retired_at: null,
              })
              .onConflictDoUpdate({
                target: ExecutionProcessTable.id,
                set: {
                  generation: owner.generation,
                  managed: owner.managed,
                  heartbeat_expires_at: now + owner.heartbeatTtlMs,
                  retired_at: null,
                },
              })
              .run()
              .pipe(Effect.orDie)
          }),
        )
        .pipe(Effect.orDie)
    })

    const heartbeatOwner = Effect.fnUntraced(function* (owner: Owner) {
      const now = yield* Clock.currentTimeMillis
      const heartbeat = now + owner.heartbeatTtlMs
      const renewed = yield* db
        .update(ExecutionProcessTable)
        .set({ heartbeat_expires_at: heartbeat })
        .where(
          and(
            eq(ExecutionProcessTable.id, owner.id),
            eq(ExecutionProcessTable.generation, owner.generation),
            isNull(ExecutionProcessTable.retired_at),
          ),
        )
        .returning({ id: ExecutionProcessTable.id })
        .get()
        .pipe(Effect.orDie)
      if (!renewed) return
      yield* db
        .update(SessionTable)
        .set({ execution_heartbeat_expires_at: heartbeat, time_updated: sql`${SessionTable.time_updated}` })
        .where(
          and(
            eq(SessionTable.execution_owner, owner.id),
            eq(SessionTable.execution_owner_generation, owner.generation),
            isNotNull(SessionTable.time_suspended),
          ),
        )
        .run()
        .pipe(Effect.orDie)
    })

    const releaseOwned = (sessionID: Session.ID, owner: Owner, claimGeneration?: number): Effect.Effect<boolean> =>
      Effect.gen(function* () {
        const released = yield* db
          .update(SessionTable)
          .set({
            time_suspended: null,
            resume_attempts: 0,
            execution_owner: null,
            execution_owner_generation: null,
            execution_heartbeat_expires_at: null,
            time_updated: sql`${SessionTable.time_updated}`,
          })
          .where(
            and(
              eq(SessionTable.id, sessionID),
              eq(SessionTable.execution_owner, owner.id),
              eq(SessionTable.execution_owner_generation, owner.generation),
              claimGeneration === undefined ? undefined : eq(SessionTable.execution_generation, claimGeneration),
            ),
          )
          .returning({ owner: SessionTable.execution_owner })
          .get()
          .pipe(Effect.orDie)
        return released !== undefined
      })

    const abandonOwned = (sessionID: Session.ID, owner: Owner, claimGeneration?: number): Effect.Effect<boolean> =>
      Effect.gen(function* () {
        const abandoned = yield* db
          .update(SessionTable)
          .set({
            time_suspended: null,
            resume_attempts: 0,
            doorbell: false,
            execution_owner: null,
            execution_owner_generation: null,
            execution_heartbeat_expires_at: null,
            time_updated: sql`${SessionTable.time_updated}`,
          })
          .where(
            and(
              eq(SessionTable.id, sessionID),
              eq(SessionTable.execution_owner, owner.id),
              eq(SessionTable.execution_owner_generation, owner.generation),
              claimGeneration === undefined ? undefined : eq(SessionTable.execution_generation, claimGeneration),
            ),
          )
          .returning({ owner: SessionTable.execution_owner })
          .get()
          .pipe(Effect.orDie)
        return abandoned !== undefined
      })

    return Service.of({
      get: Effect.fnUntraced(function* (sessionID) {
        const row = yield* db.select().from(SessionTable).where(eq(SessionTable.id, sessionID)).get().pipe(Effect.orDie)
        return row ? fromRow(row) : undefined
      }),
      listSides: Effect.fnUntraced(function* (sessionID) {
        const rows = yield* db
          .select()
          .from(SessionTable)
          .where(
            and(
              eq(SessionTable.fork_session_id, sessionID),
              sql`json_type(${SessionTable.metadata}, ${SessionSide.METADATA_PATH}) = 'true'`,
            ),
          )
          .orderBy(desc(SessionTable.time_updated), desc(SessionTable.id))
          .all()
          .pipe(Effect.orDie)
        return rows.map(fromRow)
      }),
      sideParent: Effect.fnUntraced(function* (sessionID) {
        const row = yield* db
          .select({ parent: SessionTable.fork_session_id })
          .from(SessionTable)
          .where(
            and(
              eq(SessionTable.id, sessionID),
              sql`json_type(${SessionTable.metadata}, ${SessionSide.METADATA_PATH}) = 'true'`,
            ),
          )
          .get()
          .pipe(Effect.orDie)
        return row?.parent ?? undefined
      }),
      list: Effect.fn("SessionStore.list")(function* (input = {}) {
        const direction = input.anchor?.direction ?? "next"
        const requestedOrder = input.order ?? "desc"
        const order = direction === "previous" ? (requestedOrder === "asc" ? "desc" : "asc") : requestedOrder
        const sortColumn = SessionTable.time_updated
        // Only forks can be side threads, so short-circuit before inspecting metadata JSON.
        const conditions: SQL[] = [
          sql`(${SessionTable.fork_session_id} IS NULL OR ${SessionTable.metadata} IS NULL OR json_type(${SessionTable.metadata}, ${SessionSide.METADATA_PATH}) IS NOT 'true')`,
        ]
        if ("directory" in input) conditions.push(eq(SessionTable.directory, input.directory))
        if (input.workspaceID) conditions.push(eq(SessionTable.workspace_id, input.workspaceID))
        if ("project" in input) conditions.push(eq(SessionTable.project_id, input.project))
        if ("project" in input && input.subpath !== undefined) {
          const exact = eq(SessionTable.path, input.subpath)
          // V1 could leave path unset. Only the project's own directory proves that such a row is at the root.
          const root =
            input.subpath === ""
              ? db
                  .select({ worktree: ProjectTable.worktree })
                  .from(ProjectTable)
                  .where(eq(ProjectTable.id, input.project))
              : undefined
          conditions.push(root ? or(exact, and(isNull(SessionTable.path), eq(SessionTable.directory, root)))! : exact)
        }
        if (input.search) conditions.push(sql`${SessionTable.title} GLOB ${titlePattern(input.search)}`)
        if (input.parentID !== undefined)
          conditions.push(
            input.parentID === null ? isNull(SessionTable.parent_id) : eq(SessionTable.parent_id, input.parentID),
          )
        if (input.archived !== undefined)
          conditions.push(input.archived ? isNotNull(SessionTable.time_archived) : isNull(SessionTable.time_archived))
        if (input.anchor) {
          conditions.push(
            order === "asc"
              ? or(
                  gt(sortColumn, input.anchor.time),
                  and(eq(sortColumn, input.anchor.time), gt(SessionTable.id, input.anchor.id)),
                )!
              : or(
                  lt(sortColumn, input.anchor.time),
                  and(eq(sortColumn, input.anchor.time), lt(SessionTable.id, input.anchor.id)),
                )!,
          )
        }
        const query = db
          .select()
          .from(SessionTable)
          .where(and(...conditions))
          .orderBy(
            order === "asc" ? asc(sortColumn) : desc(sortColumn),
            order === "asc" ? asc(SessionTable.id) : desc(SessionTable.id),
          )
        const rows = yield* (input.limit === undefined ? query.all() : query.limit(input.limit).all()).pipe(
          Effect.orDie,
        )
        return (direction === "previous" ? rows.toReversed() : rows).map((row) => fromRow(row))
      }),
      messages: Effect.fn("SessionStore.messages")(function* (input) {
        return (yield* SessionHistory.decodeMessageRows(db, yield* messageRows(input))).map((message) =>
          LiveText.overlay(LiveToolMetadata.overlay(message)),
        )
      }),
      messagesWithRefs: Effect.fn("SessionStore.messagesWithRefs")(function* (input) {
        return (yield* SessionHistory.decodeMessageRowsWithRefs(db, yield* messageRows(input))).map((message) =>
          LiveText.overlay(LiveToolMetadata.overlay(message)),
        )
      }),
      context: Effect.fn("SessionStore.context")((sessionID) => SessionHistory.load(db, sessionID, "latest")),
      lastModel: Effect.fn("SessionStore.lastModel")(function* (sessionID) {
        const row = yield* db
          .select({ model: sql<string | null>`json_extract(${SessionMessageTable.data}, '$.model')` })
          .from(SessionMessageTable)
          .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "assistant")))
          .orderBy(desc(SessionMessageTable.seq))
          .limit(1)
          .get()
          .pipe(Effect.orDie)
        return row?.model ? Option.getOrUndefined(decodeModelRef(row.model)) : undefined
      }),
      lastAssistantAfter: Effect.fn("SessionStore.lastAssistantAfter")(function* (input) {
        let cursorSeq: number | undefined
        while (true) {
          const rows = yield* db
            .select()
            .from(SessionMessageTable)
            .where(
              and(
                eq(SessionMessageTable.session_id, input.sessionID),
                eq(SessionMessageTable.type, "assistant"),
                input.afterSeq === undefined ? undefined : gt(SessionMessageTable.seq, input.afterSeq),
                cursorSeq === undefined ? undefined : lt(SessionMessageTable.seq, cursorSeq),
              ),
            )
            .orderBy(desc(SessionMessageTable.seq))
            .limit(20)
            .all()
            .pipe(Effect.orDie)
          for (const message of yield* SessionHistory.decodeMessageRows(db, rows)) {
            if (message.type === "assistant" && message.time.completed !== undefined && message.error === undefined)
              return message
          }
          if (rows.length < 20) return undefined
          cursorSeq = rows[rows.length - 1]!.seq
        }
      }),
      turnFinalAssistantsAfter: Effect.fn("SessionStore.turnFinalAssistantsAfter")(function* (input) {
        const rows = yield* db
          .select()
          .from(SessionMessageTable)
          .where(
            and(
              eq(SessionMessageTable.session_id, input.sessionID),
              inArray(SessionMessageTable.type, ["assistant", "idle"]),
              input.afterSeq === undefined ? undefined : gt(SessionMessageTable.seq, input.afterSeq),
            ),
          )
          .orderBy(asc(SessionMessageTable.seq))
          .all()
          .pipe(Effect.orDie)
        const messages = yield* SessionHistory.decodeMessageRows(db, rows)
        const finals: SessionMessage.Assistant[] = []
        let last: SessionMessage.Assistant | undefined
        for (const message of messages) {
          if (message.type === "assistant") {
            last = message
            continue
          }
          if (message.type !== "idle") continue
          if (last?.time.completed !== undefined && last.error === undefined) finals.push(last)
          last = undefined
        }
        if (last?.time.completed !== undefined && last.error === undefined) finals.push(last)
        return finals
      }),
      message: Effect.fn("SessionStore.message")(function* (messageID) {
        const row = yield* messageRow(messageID)
        if (!row) return undefined
        const [message] = yield* SessionHistory.decodeMessageRows(db, [row]).pipe(Effect.orDie)
        return message && { sessionID: row.session_id, message: LiveText.overlay(LiveToolMetadata.overlay(message)) }
      }),
      messageWithRefs: Effect.fn("SessionStore.messageWithRefs")(function* (messageID) {
        const row = yield* messageRow(messageID)
        if (!row) return undefined
        const [message] = yield* SessionHistory.decodeMessageRowsWithRefs(db, [row]).pipe(Effect.orDie)
        return message && { sessionID: row.session_id, message: LiveText.overlay(LiveToolMetadata.overlay(message)) }
      }),
      listSuspended: Effect.fn("SessionStore.listSuspended")(function* () {
        return yield* db
          .select({ sessionID: SessionTable.id })
          .from(SessionTable)
          .where(isNotNull(SessionTable.time_suspended))
          .all()
          .pipe(
            Effect.orDie,
            Effect.map((rows) => rows.map((row) => row.sessionID)),
          )
      }),
      claim: Effect.fn("SessionStore.claim")(function* (sessionID) {
        // The null guard makes re-claiming a still-claimed Session a zero-row
        // no-op (a resumed turn re-claims through the same started hook).
        // Claim bookkeeping never counts as user activity: time_updated is
        // pinned so session ordering only moves on real changes.
        yield* db
          .update(SessionTable)
          .set({ time_suspended: Date.now(), time_updated: sql`${SessionTable.time_updated}` })
          .where(and(eq(SessionTable.id, sessionID), isNull(SessionTable.time_suspended)))
          .run()
          .pipe(Effect.orDie)
      }),
      claimOwned: Effect.fn("SessionStore.claimOwned")(claimOwned),
      releaseOwned: Effect.fn("SessionStore.releaseOwned")(releaseOwned),
      abandonOwned: Effect.fn("SessionStore.abandonOwned")(abandonOwned),
      registerOwner: Effect.fn("SessionStore.registerOwner")(registerOwner),
      heartbeatOwner: Effect.fn("SessionStore.heartbeatOwner")(heartbeatOwner),
      ownerLive: Effect.fn("SessionStore.ownerLive")(ownerLive),
      ownerLiveness: Effect.fn("SessionStore.ownerLiveness")(processLive),
      assertOwned: Effect.fn("SessionStore.assertOwned")(function* (sessionID, owner, claimGeneration) {
        const processCurrentlyLive = yield* processLive(owner.id, owner.generation)
        if (processCurrentlyLive === false) return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        const row = yield* db
          .select({
            owner: SessionTable.execution_owner,
            ownerGeneration: SessionTable.execution_owner_generation,
            generation: SessionTable.execution_generation,
            heartbeat: SessionTable.execution_heartbeat_expires_at,
          })
          .from(SessionTable)
          .where(eq(SessionTable.id, sessionID))
          .get()
          .pipe(Effect.orDie)
        const now = yield* Clock.currentTimeMillis
        if (
          !row ||
          row.owner !== owner.id ||
          row.ownerGeneration !== owner.generation ||
          (claimGeneration !== undefined && row.generation !== claimGeneration) ||
          ((row.heartbeat ?? 0) <= now && processCurrentlyLive !== true)
        ) {
          return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        }
      }),
      assertOwnedOrIdle: Effect.fn("SessionStore.assertOwnedOrIdle")(function* (sessionID, owner, claimGeneration) {
        const processCurrentlyLive = yield* processLive(owner.id, owner.generation)
        if (processCurrentlyLive === false) return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        const row = yield* db
          .select({
            owner: SessionTable.execution_owner,
            ownerGeneration: SessionTable.execution_owner_generation,
            generation: SessionTable.execution_generation,
            heartbeat: SessionTable.execution_heartbeat_expires_at,
          })
          .from(SessionTable)
          .where(eq(SessionTable.id, sessionID))
          .get()
          .pipe(Effect.orDie)
        if (!row || (claimGeneration !== undefined && row.generation !== claimGeneration)) {
          return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        }
        if (row.owner === null) return
        const now = yield* Clock.currentTimeMillis
        if (
          row.owner !== owner.id ||
          row.ownerGeneration !== owner.generation ||
          ((row.heartbeat ?? 0) <= now && processCurrentlyLive !== true)
        ) {
          return yield* new OwnerUnavailable({ sessionID, ownerID: owner.id })
        }
      }),
      countResumeOwned: Effect.fn("SessionStore.countResumeOwned")(function* (sessionID, owner) {
        const generation = yield* claimOwned(sessionID, owner)
        const row = yield* db
          .update(SessionTable)
          .set({
            resume_attempts: sql`${SessionTable.resume_attempts} + 1`,
            time_updated: sql`${SessionTable.time_updated}`,
          })
          .where(
            and(
              eq(SessionTable.id, sessionID),
              eq(SessionTable.execution_owner, owner.id),
              eq(SessionTable.execution_owner_generation, owner.generation),
              eq(SessionTable.execution_generation, generation),
            ),
          )
          .returning({ attempts: SessionTable.resume_attempts })
          .get()
          .pipe(Effect.orDie)
        return row ? { attempts: row.attempts, generation } : undefined
      }),
      release: Effect.fn("SessionStore.release")(function* (sessionID) {
        yield* db
          .update(SessionTable)
          .set({
            time_suspended: null,
            resume_attempts: 0,
            execution_owner: null,
            execution_owner_generation: null,
            execution_heartbeat_expires_at: null,
            time_updated: sql`${SessionTable.time_updated}`,
          })
          .where(eq(SessionTable.id, sessionID))
          .run()
          .pipe(Effect.orDie)
      }),
      abandonSubtrees: Effect.fn("SessionStore.abandonSubtrees")((input) =>
        db
          .transaction(() =>
            Effect.gen(function* () {
              const markerPath = input.marker === undefined ? undefined : `$.${input.marker}.childID`
              const structuredPath = input.marker === undefined ? undefined : `$.${input.marker}.structured`
              const markerRoot =
                markerPath === undefined || structuredPath === undefined
                  ? sql``
                  : sql`
                      OR (
                        (CASE WHEN json_valid(s.metadata) THEN json_extract(s.metadata, ${markerPath}) END) = s.id
                        AND (CASE WHEN json_valid(s.metadata) THEN json_type(s.metadata, ${structuredPath}) END) IN ('true', 'false')
                      )`
              const protectedIDs = new Set<Session.ID>(input.keep ?? [])
              if (input.owner) {
                const now = yield* Clock.currentTimeMillis
                const claimed = yield* db
                  .select({
                    id: SessionTable.id,
                    owner: SessionTable.execution_owner,
                    ownerGeneration: SessionTable.execution_owner_generation,
                    heartbeat: SessionTable.execution_heartbeat_expires_at,
                  })
                  .from(SessionTable)
                  .where(isNotNull(SessionTable.execution_owner))
                  .all()
                  .pipe(Effect.orDie)
                for (const row of claimed) {
                  if (!row.owner || row.owner === input.owner.id) continue
                  const registered = yield* processLive(row.owner, row.ownerGeneration ?? 0)
                  if (registered ?? (row.heartbeat ?? 0) > now) protectedIDs.add(row.id)
                }
              }
              // One JSON parameter, so a large `keep` never meets SQLite's bind-variable limit.
              const keep = JSON.stringify([...protectedIDs])
              // Every Code Mode worker (agent() or agents.start() child) not in `keep` is dead after a
              // restart, idle or not: its script and handle died with the previous process, so nothing
              // under it may revive it.
              const tree = sql`
                WITH RECURSIVE dead_tree(id) AS (
                  SELECT s.id FROM ${SessionTable} AS s
                  WHERE NOT EXISTS (SELECT 1 FROM json_each(${keep}) AS k WHERE k.value = s.id)
                    AND ((s.parent_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM ${SessionTable} AS p WHERE p.id = s.parent_id))
                      ${markerRoot})
                  UNION
                  SELECT child.id FROM ${SessionTable} AS child JOIN dead_tree ON child.parent_id = dead_tree.id
                  WHERE NOT EXISTS (SELECT 1 FROM json_each(${keep}) AS k WHERE k.value = child.id)
                )
              `
              // Only Sessions with state to clear or reports owed to them count as abandoned: a
              // long-finished agent() child is left untouched.
              const rows = yield* db.all<{ id: Session.ID }>(sql`
                ${tree}
                SELECT s.id FROM ${SessionTable} AS s
                WHERE s.id IN (SELECT id FROM dead_tree)
                  AND (s.time_suspended IS NOT NULL OR s.resume_attempts <> 0 OR s.doorbell = 1
                    OR s.id IN (SELECT session_id FROM ${JobTable})
                    OR s.id IN (SELECT child_session_id FROM ${JobTable}))
              `)
              if (input.dryRun) return rows.map((row) => row.id)
              yield* db.run(sql`
                ${tree}
                UPDATE ${SessionTable}
                SET time_suspended = NULL,
                    resume_attempts = 0,
                    doorbell = 0,
                    execution_owner = NULL,
                    execution_owner_generation = NULL,
                    execution_heartbeat_expires_at = NULL,
                    time_updated = time_updated
                WHERE id IN (SELECT id FROM dead_tree)
                  AND (time_suspended IS NOT NULL OR resume_attempts <> 0 OR doorbell = 1 OR execution_owner IS NOT NULL)
              `)
              yield* db.run(sql`
                ${tree}
                DELETE FROM ${JobTable}
                WHERE status = 'running'
                  AND (session_id IN (SELECT id FROM dead_tree) OR child_session_id IN (SELECT id FROM dead_tree))
              `)
              return rows.map((row) => row.id)
            }),
          )
          .pipe(Effect.orDie),
      ),
      countResume: Effect.fn("SessionStore.countResume")(function* (sessionID) {
        const row = yield* db
          .update(SessionTable)
          .set({
            resume_attempts: sql`${SessionTable.resume_attempts} + 1`,
            time_updated: sql`${SessionTable.time_updated}`,
          })
          .where(eq(SessionTable.id, sessionID))
          .returning({ attempts: SessionTable.resume_attempts })
          .get()
          .pipe(Effect.orDie)
        return row?.attempts
      }),
    })
  }),
)

export const node = makeGlobalNode({ service: Service, layer, deps: [Database.node] })

// SQLite's LIKE folds case for ASCII only, and none of our drivers (bun, node, Durable Objects) ships ICU or lets us
// register a lowercase function everywhere. GLOB is case-sensitive but supports character classes, so each cased
// letter becomes a class of its single-character case forms ("т" -> "[тТ]"). The LIKE wildcards % and _ keep their
// meaning, and GLOB metacharacters are wrapped in a class so they stay literal as they were under LIKE.
function titlePattern(search: string) {
  const chars = Array.from(search, (char) => {
    if (char === "%") return "*"
    if (char === "_") return "?"
    const cases = new Set(
      [char, char.toLowerCase(), char.toUpperCase()].filter((form) => Array.from(form).length === 1),
    )
    if (cases.size > 1) return `[${[...cases].join("")}]`
    return "*?[".includes(char) ? `[${char}]` : char
  })
  return `*${chars.join("")}*`
}
