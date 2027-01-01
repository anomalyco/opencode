export * as SessionStore from "./store.js"

import { and, asc, desc, eq, gt, inArray, isNotNull, isNull, lt, or, sql, type SQL } from "drizzle-orm"
import { Context, Effect, Layer, Option, Schema } from "effect"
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
import { SessionMessageTable, SessionPartTable, SessionTable } from "./sql.js"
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
   * bound. Filters in SQL so only the matching row is decoded and hydrated.
   */
  readonly lastAssistantAfter: (input: {
    readonly sessionID: Session.ID
    readonly afterSeq?: number
  }) => Effect.Effect<SessionMessage.Assistant | undefined, MessageDecodeError>
  /**
   * The final completed, error-free assistant message of each turn above the
   * sequence bound, oldest first. Several turns can share one idle marker.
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
   * and their subtrees are left alone. Returns the abandoned Session IDs that had state to clear or
   * own Job rows.
   */
  readonly abandonSubtrees: (input: {
    readonly marker?: string
    readonly keep?: ReadonlySet<Session.ID>
  }) => Effect.Effect<ReadonlyArray<Session.ID>>
  /**
   * Durably counts one more resume of an orphaned claim, returning the new
   * total — or undefined when the Session no longer exists.
   */
  readonly countResume: (sessionID: Session.ID) => Effect.Effect<number | undefined>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/SessionStore") {}

export function turnFinalAssistants(messages: ReadonlyArray<SessionMessage.Info>) {
  const finals: SessionMessage.Assistant[] = []
  let last: SessionMessage.Assistant | undefined
  const flush = () => {
    if (last?.time.completed !== undefined && last.error === undefined) finals.push(last)
    last = undefined
  }
  for (const message of messages) {
    if (message.type === "idle") flush()
    if (message.type !== "assistant") continue
    last = message
    // A queued shell result can start another turn before idle. A stop with a
    // local tool call still needs a continuation, so keep its narration pending.
    if (message.finish === "stop" && !message.content.some((part) => part.type === "tool" && !part.executed)) flush()
  }
  flush()
  return finals
}

const decodeModelRef = Schema.decodeUnknownOption(Schema.fromJsonString(Model.Ref))

// json_type distinguishes a missing error key from a JSON null, which is not a valid error-free row.
const completedAssistant = and(
  sql`json_extract(${SessionMessageTable.data}, '$.time.completed') IS NOT NULL`,
  sql`json_type(${SessionMessageTable.data}, '$.error') IS NULL`,
)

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
        const row = yield* db
          .select()
          .from(SessionMessageTable)
          .where(
            and(
              eq(SessionMessageTable.session_id, input.sessionID),
              eq(SessionMessageTable.type, "assistant"),
              input.afterSeq === undefined ? undefined : gt(SessionMessageTable.seq, input.afterSeq),
              completedAssistant,
            ),
          )
          .orderBy(desc(SessionMessageTable.seq))
          .limit(1)
          .get()
          .pipe(Effect.orDie)
        if (!row) return undefined
        const [message] = yield* SessionHistory.decodeMessageRows(db, [row])
        return message?.type === "assistant" ? message : undefined
      }),
      turnFinalAssistantsAfter: Effect.fn("SessionStore.turnFinalAssistantsAfter")(function* (input) {
        // Match turnFinalAssistants without hydrating intermediate steps. Local
        // tool calls can live in session_part or in legacy inline content.
        const headers = yield* db
          .select({
            id: SessionMessageTable.id,
            type: SessionMessageTable.type,
            stop: sql<number>`CASE WHEN json_extract(${SessionMessageTable.data}, '$.finish') = 'stop' THEN
              NOT EXISTS (
                SELECT 1 FROM ${SessionPartTable} AS p
                WHERE p.message_id = ${SessionMessageTable.id} AND p.type = 'tool'
                  AND json_extract(p.data, '$.executed') IS NOT 1
              ) AND NOT EXISTS (
                SELECT 1 FROM json_each(${SessionMessageTable.data}, '$.content') AS c
                WHERE json_extract(c.value, '$.type') = 'tool' AND json_extract(c.value, '$.executed') IS NOT 1
              )
            ELSE 0 END`,
          })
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
        const ids = headers.flatMap((row, index) =>
          row.type === "assistant" && (row.stop || headers[index + 1]?.type !== "assistant") ? [row.id] : [],
        )
        if (ids.length === 0) return []
        const rows = yield* db
          .select()
          .from(SessionMessageTable)
          .where(
            and(
              sql`${SessionMessageTable.id} IN (SELECT value FROM json_each(${JSON.stringify(ids)}))`,
              completedAssistant,
            ),
          )
          .orderBy(asc(SessionMessageTable.seq))
          .all()
          .pipe(Effect.orDie)
        if (rows.length === 0) return []
        const messages = yield* SessionHistory.decodeMessageRows(db, rows)
        return messages.filter((message): message is SessionMessage.Assistant => message.type === "assistant")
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
      release: Effect.fn("SessionStore.release")(function* (sessionID) {
        yield* db
          .update(SessionTable)
          .set({ time_suspended: null, resume_attempts: 0, time_updated: sql`${SessionTable.time_updated}` })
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
              // One JSON parameter, so a large `keep` never meets SQLite's bind-variable limit.
              const keep = JSON.stringify([...(input.keep ?? [])])
              // Every Code Mode worker (agent() or agents.start() child) not in `keep` is dead after a
              // restart, idle or not: its script and handle died with the previous process, so nothing
              // under it may revive it.
              // Only Sessions with state to clear or reports owed to them count as abandoned: a
              // long-finished agent() child is left untouched. Both writes below only touch this
              // subset of dead_tree, so evaluate the recursive CTE once and reuse the IDs.
              const rows = yield* db.all<{ id: Session.ID }>(sql`
                WITH RECURSIVE dead_tree(id) AS (
                  SELECT s.id FROM ${SessionTable} AS s
                  WHERE NOT EXISTS (SELECT 1 FROM json_each(${keep}) AS k WHERE k.value = s.id)
                    AND ((s.parent_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM ${SessionTable} AS p WHERE p.id = s.parent_id))
                      ${markerRoot})
                  UNION
                  SELECT child.id FROM ${SessionTable} AS child JOIN dead_tree ON child.parent_id = dead_tree.id
                  WHERE NOT EXISTS (SELECT 1 FROM json_each(${keep}) AS k WHERE k.value = child.id)
                )
                SELECT s.id FROM ${SessionTable} AS s
                WHERE s.id IN (SELECT id FROM dead_tree)
                  AND (s.time_suspended IS NOT NULL OR s.resume_attempts <> 0 OR s.doorbell = 1
                    OR s.id IN (SELECT session_id FROM ${JobTable})
                    OR s.id IN (SELECT child_session_id FROM ${JobTable}))
              `)
              const ids = rows.map((row) => row.id)
              if (ids.length === 0) return ids
              const abandoned = JSON.stringify(ids)
              yield* db.run(sql`
                UPDATE ${SessionTable}
                SET time_suspended = NULL, resume_attempts = 0, doorbell = 0, time_updated = time_updated
                WHERE id IN (SELECT value FROM json_each(${abandoned}))
                  AND (time_suspended IS NOT NULL OR resume_attempts <> 0 OR doorbell = 1)
              `)
              yield* db.run(sql`
                DELETE FROM ${JobTable}
                WHERE status = 'running'
                  AND (session_id IN (SELECT value FROM json_each(${abandoned}))
                    OR child_session_id IN (SELECT value FROM json_each(${abandoned})))
              `)
              return ids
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
