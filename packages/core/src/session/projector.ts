export * as SessionProjector from "./projector.js"

import { castDraft, produce, type WritableDraft } from "immer"
import { and, asc, desc, eq, gt, gte, inArray, isNull, lt, lte, or, sql, type SQL } from "drizzle-orm"
import { DateTime, Effect, Layer, Option, Schema, Stream } from "effect"
import path from "path"
import { Config } from "../config.js"
import { Database } from "../database/database.js"
import { DatabaseBatch } from "../database/batch.js"
import { Bus } from "../bus.js"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Model } from "@opencode/schema/model"
import { SessionCwdStore } from "./cwd-store.js"
import { SessionEvent } from "./event.js"
import { SessionMessage } from "./message.js"
import { SessionMessageUpdater } from "./message-updater.js"
import { SessionInbox } from "./inbox.js"
import { InstructionState } from "./instruction-state.js"
import { SessionBlob } from "./blob.js"
import { SessionInboxTable, SessionMessageTable, SessionPartTable, SessionTable, type SessionPartData } from "./sql.js"
import { SessionStored } from "./stored.js"
import { InstructionEntry } from "./instruction-entry.js"
import type { SQLiteUpdateSetSource } from "drizzle-orm/sqlite-core/query-builders/update"
import { Slug } from "../util/slug.js"
import { FSUtil } from "@opencode/util/fs-util"
import { Money } from "@opencode/schema/money"
import type { TokenUsage } from "@opencode/schema/token-usage"
import { Worktree } from "@opencode/schema/worktree"
import { Project } from "@opencode/schema/project"
import { AbsolutePath, RelativePath } from "../schema.js"
import type { SessionSchema } from "./schema.js"
import { SessionHistory } from "./history.js"
import { CodeModeRepl } from "../codemode/repl.js"
import { ProjectTable } from "../project/sql.js"
import { AutomationTable } from "../automation/sql.js"

type DatabaseService = Database.Interface["db"]
type MessageEvent = Exclude<
  SessionEvent.DurableEvent,
  typeof SessionEvent.Forked.Type | typeof SessionEvent.Deleted.Type
>

const encodeMessage = Schema.encodeSync(SessionMessage.Info)
const encodeStoredUser = Schema.encodeSync(SessionStored.User)

export class SessionAlreadyProjected extends Error {}

type Usage = {
  cost: number
  tokens: TokenUsage.Info
}

const ForkBatchSize = 500

const partRow = (
  sessionID: SessionSchema.ID,
  messageID: SessionMessage.ID,
  ordinal: number,
  data: SessionPartData,
  timeUpdated: number,
  timeCreated = timeUpdated,
): typeof SessionPartTable.$inferInsert => ({
  message_id: messageID,
  session_id: sessionID,
  ordinal,
  type: data.type,
  call_id: data.type === "tool" ? data.id : null,
  time_created: timeCreated,
  time_updated: timeUpdated,
  data,
})

const insertParts = (db: DatabaseService, rows: ReadonlyArray<typeof SessionPartTable.$inferInsert>) =>
  Effect.forEach(
    DatabaseBatch.insertBatches(SessionPartTable, rows),
    (batch) => db.insert(SessionPartTable).values(batch).run().pipe(Effect.orDie),
    { discard: true },
  )

const forkTitle = (value?: string) => {
  if (value === undefined) return
  const match = value.match(/^(.+) \(fork #(\d+)\)$/)
  if (match) return `${match[1]} (fork #${Number.parseInt(match[2], 10) + 1})`
  return `${value} (fork #1)`
}

function setSession(
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  values: SQLiteUpdateSetSource<typeof SessionTable>,
) {
  return db.update(SessionTable).set(values).where(eq(SessionTable.id, sessionID)).run().pipe(Effect.orDie)
}

function applyUsage(db: DatabaseService, sessionID: SessionSchema.ID, value: Usage, timeUpdated?: number) {
  return setSession(db, sessionID, {
    cost: sql`${SessionTable.cost} + ${value.cost}`,
    tokens_input: sql`${SessionTable.tokens_input} + ${value.tokens.input}`,
    tokens_output: sql`${SessionTable.tokens_output} + ${value.tokens.output}`,
    tokens_reasoning: sql`${SessionTable.tokens_reasoning} + ${value.tokens.reasoning}`,
    tokens_cache_read: sql`${SessionTable.tokens_cache_read} + ${value.tokens.cache.read}`,
    tokens_cache_write: sql`${SessionTable.tokens_cache_write} + ${value.tokens.cache.write}`,
    time_updated: timeUpdated ?? sql`${SessionTable.time_updated}`,
  })
}

function touch(db: DatabaseService, event: MessageEvent) {
  return setSession(db, event.data.sessionID, { time_updated: event.created })
}

const publishSessionUsage = Effect.fn("SessionProjector.publishUsage")(function* (
  db: DatabaseService,
  bus: Bus.Interface,
  sessionID: SessionSchema.ID,
) {
  const row = yield* db
    .select({
      cost: SessionTable.cost,
      input: SessionTable.tokens_input,
      output: SessionTable.tokens_output,
      reasoning: SessionTable.tokens_reasoning,
      cacheRead: SessionTable.tokens_cache_read,
      cacheWrite: SessionTable.tokens_cache_write,
    })
    .from(SessionTable)
    .where(eq(SessionTable.id, sessionID))
    .get()
    .pipe(Effect.orDie)
  if (!row) return
  yield* bus.publish(SessionEvent.UsageUpdated, {
    sessionID,
    cost: Money.USD.make(row.cost),
    tokens: {
      input: row.input,
      output: row.output,
      reasoning: row.reasoning,
      cache: { read: row.cacheRead, write: row.cacheWrite },
    },
  })
})

const projectFork = Effect.fn("SessionProjector.projectFork")(function* (
  db: DatabaseService,
  repl: CodeModeRepl.Interface,
  event: typeof SessionEvent.Forked.Type,
) {
  const parent = yield* db
    .select()
    .from(SessionTable)
    .where(eq(SessionTable.id, event.data.parentID))
    .get()
    .pipe(Effect.orDie)
  if (!parent) return yield* Effect.die(new Error(`Fork parent session not found: ${event.data.parentID}`))
  const boundary = yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, event.data.parentID),
        eq(SessionMessageTable.id, event.data.boundary.messageID),
      ),
    )
    .get()
    .pipe(Effect.orDie)
  if (!boundary)
    return yield* Effect.die(new Error(`Fork boundary message not found: ${event.data.boundary.messageID}`))
  const copied = yield* db
    .select({ seq: SessionMessageTable.seq })
    .from(SessionMessageTable)
    .where(
      and(
        eq(SessionMessageTable.session_id, event.data.parentID),
        event.data.boundary.type === "before"
          ? lt(SessionMessageTable.seq, boundary.seq)
          : lte(SessionMessageTable.seq, boundary.seq),
      ),
    )
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
  const copiedSeq = copied?.seq

  const stored = yield* db
    .insert(SessionTable)
    .values({
      id: event.data.sessionID,
      parent_id: null,
      fork_session_id: event.data.parentID,
      fork_boundary: event.data.boundary,
      project_id: parent.project_id,
      workspace_id: parent.workspace_id,
      slug: Slug.create(),
      directory: parent.directory,
      path: parent.path,
      title: forkTitle(parent.title ?? undefined),
      agent: parent.agent,
      model: parent.model,
      metadata: parent.metadata,
      permission: parent.permission,
      version: parent.version,
      cost: 0,
      tokens_input: 0,
      tokens_output: 0,
      tokens_reasoning: 0,
      tokens_cache_read: 0,
      tokens_cache_write: 0,
      time_created: event.created,
      time_updated: event.created,
    })
    .onConflictDoNothing()
    .returning({ sessionID: SessionTable.id })
    .get()
    .pipe(Effect.orDie)
  if (!stored) return yield* Effect.die(new SessionAlreadyProjected())

  if (event.data.instructionEntries)
    yield* InstructionEntry.initialize(db, event.data.sessionID, event.data.instructionEntries, event.created)

  const forkedID = (seq: number) => SessionMessage.ID.make(`${SessionMessage.ID.fromEvent(event.id)}_${seq}`)
  // The child stores the parent's inline media as blobs; the parent's rows are never rewritten.
  const media = yield* SessionBlob.ForkMedia
  let cursor = -1
  while (copiedSeq !== undefined) {
    const rows = yield* db
      .select()
      .from(SessionMessageTable)
      .where(
        and(
          eq(SessionMessageTable.session_id, event.data.parentID),
          gt(SessionMessageTable.seq, cursor),
          lt(SessionMessageTable.seq, copiedSeq + 1),
          // Terminal events for active projections stay on the parent, so forks copy only settled history.
          sql`${SessionMessageTable.type} != 'assistant' or json_extract(${SessionMessageTable.data}, '$.time.completed') is not null`,
          sql`${SessionMessageTable.type} != 'shell' or json_extract(${SessionMessageTable.data}, '$.status') != 'running'`,
          sql`${SessionMessageTable.type} != 'compaction' or json_extract(${SessionMessageTable.data}, '$.status') != 'running'`,
        ),
      )
      .orderBy(asc(SessionMessageTable.seq))
      .limit(ForkBatchSize)
      .all()
      .pipe(Effect.orDie)
    if (rows.length === 0) break

    const values = yield* Effect.forEach(rows, (row) =>
      Effect.gen(function* () {
        const copy = {
          id: forkedID(row.seq),
          session_id: event.data.sessionID,
          type: row.type,
          seq: row.seq,
          time_created: row.time_created,
          time_updated: row.time_updated,
          // Split parents' envelopes carry no content, so only unsplit parents' inline media moves here.
          data: media ? yield* SessionBlob.externalizeRow(row.data) : row.data,
        }
        // A fork owns neither the original session's subagents nor its background jobs, and a summary
        // references the first message it kept, which the fork copied under a new ID.
        if (row.type !== "compaction" || !row.data.metadata) return copy
        const hasLists = "subagents" in row.data.metadata || "background" in row.data.metadata
        const { subagents: _, background: ___, ...rest } = row.data.metadata
        const keepID = rest.keepID
        const kept = Schema.is(SessionMessage.ID)(keepID)
          ? yield* db
              .select({ seq: SessionMessageTable.seq })
              .from(SessionMessageTable)
              .where(and(eq(SessionMessageTable.session_id, event.data.parentID), eq(SessionMessageTable.id, keepID)))
              .get()
              .pipe(Effect.orDie)
          : undefined
        if (!kept && !hasLists) return copy
        const metadata = kept ? { ...rest, keepID: forkedID(kept.seq) } : rest
        const { metadata: __, ...data } = copy.data
        return {
          ...copy,
          data: Object.keys(metadata).length > 0 ? { ...data, metadata } : data,
        }
      }),
    )
    yield* Effect.forEach(
      DatabaseBatch.insertBatches(SessionMessageTable, values),
      (batch) => db.insert(SessionMessageTable).values(batch).run().pipe(Effect.orDie),
      { discard: true },
    )
    yield* Effect.forEach(
      values,
      (value) =>
        SessionBlob.recordRefs(
          db,
          { sessionID: event.data.sessionID, messageID: value.id, seq: value.seq },
          value.data,
        ),
      { discard: true },
    )

    const assistantRows = rows.filter((row) => row.type === "assistant")
    if (assistantRows.length > 0) {
      const idMap = new Map(assistantRows.map((row) => [row.id, forkedID(row.seq)]))
      const storedParts = yield* Effect.forEach(DatabaseBatch.batches([...idMap.keys()], 1, 1), (ids) =>
        db
          .select()
          .from(SessionPartTable)
          .where(and(eq(SessionPartTable.session_id, event.data.parentID), inArray(SessionPartTable.message_id, ids)))
          .orderBy(asc(SessionPartTable.message_id), asc(SessionPartTable.ordinal))
          .all()
          .pipe(Effect.orDie),
      ).pipe(Effect.map((batches) => batches.flat()))
      const partValues: Array<typeof SessionPartTable.$inferInsert> = yield* Effect.forEach(storedParts, (part) =>
        Effect.gen(function* () {
          const data = media ? SessionBlob.split(part.data) : undefined
          if (data?.moved) yield* SessionBlob.save(data.blobs)
          return {
            message_id: idMap.get(part.message_id)!,
            session_id: event.data.sessionID,
            ordinal: part.ordinal,
            type: part.type,
            call_id: part.call_id,
            time_created: part.time_created,
            time_updated: part.time_updated,
            data: data?.data ?? part.data,
          }
        }),
      )
      yield* insertParts(db, partValues)
      // Split parents' envelopes carry no content, so the parts' refs are recorded for each forked message here.
      const partsByMessage = Map.groupBy(partValues, (part) => part.message_id)
      yield* Effect.forEach(
        assistantRows,
        (row) => {
          const messageID = idMap.get(row.id)!
          const content = (partsByMessage.get(messageID) ?? []).map((part) => part.data)
          return SessionBlob.recordRefs(db, { sessionID: event.data.sessionID, messageID, seq: row.seq }, { content })
        },
        { discard: true },
      )
    }

    cursor = rows.at(-1)!.seq
  }
  if (copiedSeq !== undefined) yield* Bus.reserveSequence(db, event.data.sessionID, copiedSeq)
  yield* repl.fork(db, event.data.parentID, event.data.sessionID, copiedSeq)
  if (event.data.instructions) {
    // The parent's state through the copied history keeps the fork's prompt identical to the parent's, so it reuses the
    // parent's prompt cache. Before the parent's last compaction that state is gone; the newest values then supersede
    // every copied notice instead.
    const epoch = copiedSeq === undefined ? undefined : yield* InstructionState.at(db, event.data.parentID, copiedSeq)
    yield* epoch
      ? InstructionState.initialize(db, event.data.sessionID, epoch.epochStart, epoch.initial, epoch)
      : InstructionState.initialize(
          db,
          event.data.sessionID,
          Math.max(event.durable.seq, (copiedSeq ?? -1) + 1),
          event.data.instructions,
        )
  }
})

/**
 * Reads `experimental.part_rows` from the Config in scope on every call. Part rows are on unless a config sets it to
 * false, which keeps the whole-message write path as an escape hatch; without a Config they are on.
 */
const partRowsEnabled = Effect.gen(function* () {
  const config = yield* Effect.serviceOption(Config.Service)
  if (Option.isNone(config)) return true
  return Config.latest(yield* config.value.entries(), "experimental")?.part_rows !== false
})

type MessageRow = typeof SessionMessageTable.$inferSelect
type PartRow = typeof SessionPartTable.$inferSelect
type Writes = Pick<
  SessionMessageUpdater.Adapter,
  | "getCurrentAssistant"
  | "getLatestAssistant"
  | "getAssistant"
  | "updateAssistant"
  | "appendAssistantPart"
  | "updateAssistantPart"
  | "replaceAssistantParts"
  | "updateShell"
  | "updateCompaction"
>

function run(db: DatabaseService, event: MessageEvent) {
  return Effect.gen(function* () {
    const latestTyped = <T extends "shell" | "compaction">(type: T, predicate: SQL) =>
      db
        .select()
        .from(SessionMessageTable)
        .where(
          and(eq(SessionMessageTable.session_id, event.data.sessionID), eq(SessionMessageTable.type, type), predicate),
        )
        .orderBy(desc(SessionMessageTable.seq))
        .limit(1)
        .get()
        .pipe(
          Effect.orDie,
          Effect.map((row) => {
            if (!row) return
            const message = SessionHistory.decodeMessageRowSync(row)
            return message.type === type ? (message as Extract<SessionMessage.Info, { readonly type: T }>) : undefined
          }),
        )
    const writes = (yield* partRowsEnabled) ? partRowWrites(db, event) : messageWrites(db, event)
    const adapter: SessionMessageUpdater.Adapter = {
      ...writes,
      getAgent() {
        return db
          .select({ agent: SessionTable.agent })
          .from(SessionTable)
          .where(eq(SessionTable.id, event.data.sessionID))
          .get()
          .pipe(
            Effect.orDie,
            Effect.map((row) => row?.agent ?? undefined),
          )
      },
      getModel() {
        return db
          .select({ model: SessionTable.model })
          .from(SessionTable)
          .where(eq(SessionTable.id, event.data.sessionID))
          .get()
          .pipe(
            Effect.orDie,
            Effect.map((row) => (row?.model ? Schema.decodeUnknownSync(Model.Ref)(row.model) : undefined)),
          )
      },
      getLocation() {
        return db
          .select({
            directory: SessionTable.directory,
            workspaceID: SessionTable.workspace_id,
            projectID: SessionTable.project_id,
            subpath: SessionTable.path,
          })
          .from(SessionTable)
          .where(eq(SessionTable.id, event.data.sessionID))
          .get()
          .pipe(
            Effect.orDie,
            Effect.map((row) =>
              row
                ? {
                    location: {
                      directory: AbsolutePath.make(row.directory),
                      workspaceID: row.workspaceID ?? undefined,
                    },
                    projectID: row.projectID,
                    subpath: row.subpath === null ? undefined : RelativePath.make(row.subpath),
                  }
                : undefined,
            ),
          )
      },
      getShell: (shellID) =>
        latestTyped("shell", sql`json_extract(${SessionMessageTable.data}, '$.shellID') = ${shellID}`),
      getCompaction: () =>
        latestTyped("compaction", sql`json_extract(${SessionMessageTable.data}, '$.status') = 'running'`),
      appendMessage: (message) => insertMessage(db, event, message),
    }
    yield* SessionMessageUpdater.update(adapter, event)
  })
}

/** Assistant reads shared by both write paths; `decode` decides whether part rows are folded into `content`. */
function assistantReads(
  db: DatabaseService,
  event: MessageEvent,
  decode: (row: MessageRow) => Effect.Effect<SessionMessage.Info>,
): Pick<Writes, "getCurrentAssistant" | "getLatestAssistant" | "getAssistant"> {
  const latest = Effect.gen(function* () {
    const row = yield* db
      .select()
      .from(SessionMessageTable)
      .where(and(eq(SessionMessageTable.session_id, event.data.sessionID), eq(SessionMessageTable.type, "assistant")))
      .orderBy(desc(SessionMessageTable.seq))
      .limit(1)
      .get()
      .pipe(Effect.orDie)
    if (!row) return
    const message = yield* decode(row)
    return message.type === "assistant" ? message : undefined
  })
  return {
    getCurrentAssistant() {
      // A newer step supersedes stale incomplete rows; never resume an older assistant projection.
      return latest.pipe(Effect.map((message) => (message && !message.time.completed ? message : undefined)))
    },
    getLatestAssistant() {
      return latest
    },
    getAssistant(messageID) {
      return Effect.gen(function* () {
        const row = yield* db
          .select()
          .from(SessionMessageTable)
          .where(
            and(
              eq(SessionMessageTable.id, messageID),
              eq(SessionMessageTable.session_id, event.data.sessionID),
              eq(SessionMessageTable.type, "assistant"),
            ),
          )
          .get()
          .pipe(Effect.orDie)
        if (!row) return
        const message = yield* decode(row)
        return message.type === "assistant" ? message : undefined
      })
    },
  }
}

/**
 * The write path with `experimental.part_rows: false`, unchanged from before part rows were written: every assistant
 * event rewrites the whole message. A message whose parts already live in session_part (written with the flag on,
 * or by a newer release) is written into those rows, and its row keeps an empty envelope.
 */
function messageWrites(db: DatabaseService, event: MessageEvent): Writes {
  const partRows = (messageID: SessionMessage.ID) =>
    db
      .select()
      .from(SessionPartTable)
      .where(eq(SessionPartTable.message_id, messageID))
      .orderBy(asc(SessionPartTable.ordinal))
      .all()
      .pipe(Effect.orDie)
  // Writes `content` over a message's existing part rows, touching only the rows that changed.
  const writeParts = Effect.fnUntraced(function* (
    messageID: SessionMessage.ID,
    existing: ReadonlyArray<PartRow>,
    content: ReadonlyArray<SessionPartData>,
  ) {
    let next = (existing.at(-1)?.ordinal ?? -1) + 1
    for (const [index, part] of content.entries()) {
      const current = existing[index]
      if (current === undefined)
        yield* db
          .insert(SessionPartTable)
          .values(partRow(event.data.sessionID, messageID, next++, part, event.created))
          .run()
          .pipe(Effect.orDie)
      else if (JSON.stringify(current.data) !== JSON.stringify(part))
        yield* db
          .update(SessionPartTable)
          .set({
            type: part.type,
            call_id: part.type === "tool" ? part.id : null,
            data: part,
            time_updated: event.created,
          })
          .where(and(eq(SessionPartTable.message_id, messageID), eq(SessionPartTable.ordinal, current.ordinal)))
          .run()
          .pipe(Effect.orDie)
    }
    const stale = existing.slice(content.length).map((part) => part.ordinal)
    if (stale.length > 0)
      yield* db
        .delete(SessionPartTable)
        .where(and(eq(SessionPartTable.message_id, messageID), inArray(SessionPartTable.ordinal, stale)))
        .run()
        .pipe(Effect.orDie)
  })
  const updateMessage = Effect.fnUntraced(function* (message: SessionMessage.Info) {
    const stored = yield* SessionBlob.externalize(message)
    const { id: _, type, ...data } = encodeStored(stored)
    const parts = message.type === "assistant" && "content" in data ? yield* partRows(message.id) : []
    const updated = yield* db
      .update(SessionMessageTable)
      .set({
        type,
        time_created: DateTime.toEpochMillis(message.time.created),
        data: parts.length > 0 && "content" in data ? { ...data, content: [] } : data,
      })
      .where(and(eq(SessionMessageTable.id, message.id), eq(SessionMessageTable.session_id, event.data.sessionID)))
      .returning({ seq: SessionMessageTable.seq })
      .get()
      .pipe(Effect.orDie)
    if (!updated) return
    if (parts.length > 0 && "content" in data) yield* writeParts(message.id, parts, data.content)
    const owner = { sessionID: event.data.sessionID, messageID: message.id, seq: updated.seq }
    // Most updates only carry existing refs forward; a content rewrite may also drop some. `externalize` returns
    // the same message when it extracted nothing, so streaming updates skip the ref tables entirely.
    if (event.type === SessionEvent.MessageContentUpdated.type) yield* SessionBlob.syncRefs(db, owner, data)
    else if (stored !== message) yield* SessionBlob.recordRefs(db, owner, data)
  })
  const reads = assistantReads(db, event, (row) =>
    SessionHistory.withParts(db, [row]).pipe(
      Effect.map(([withParts = row]) => SessionHistory.decodeMessageRowSync(withParts)),
    ),
  )
  const editAssistant = (
    messageID: SessionMessage.ID,
    recipe: (draft: WritableDraft<SessionMessage.Assistant>) => void,
  ) =>
    Effect.gen(function* () {
      const assistant = yield* reads.getAssistant(messageID)
      if (!assistant) return
      yield* updateMessage(produce(assistant, recipe))
    })
  return {
    ...reads,
    updateAssistant: updateMessage,
    updateShell: updateMessage,
    updateCompaction: updateMessage,
    appendAssistantPart: (messageID, part) =>
      editAssistant(messageID, (draft) => {
        draft.content.push(castDraft(part))
      }),
    updateAssistantPart: (messageID, match, recipe) =>
      editAssistant(messageID, (draft) => {
        const found = draft.content.findLast(
          (
            item,
          ): item is WritableDraft<Extract<SessionMessage.AssistantContent, { readonly type: typeof match.type }>> =>
            item.type === match.type &&
            (match.callID === undefined || (item.type === "tool" && item.id === match.callID)) &&
            (!match.incompleteReasoning || (item.type === "reasoning" && !item.time?.completed)),
        )
        if (found) recipe(found)
      }),
    replaceAssistantParts: (messageID, parts) =>
      editAssistant(messageID, (draft) => {
        draft.content = castDraft([...parts])
      }),
  }
}

/** The default write path: each assistant part is its own session_part row. */
function partRowWrites(db: DatabaseService, event: MessageEvent): Writes {
  /**
   * The only place a legacy inline assistant row moves to session_part, called right before its parts are written.
   * `carry: false` drops the inline parts instead of copying them, for a write that replaces them all. Returns the
   * owner the message's part refs belong to.
   */
  const prepareAssistantParts = Effect.fnUntraced(function* (messageID: SessionMessage.ID, carry: boolean) {
    const row = yield* db
      .select({
        id: SessionMessageTable.id,
        seq: SessionMessageTable.seq,
        inlineCount: sql<number>`json_array_length(${SessionMessageTable.data}, '$.content')`,
      })
      .from(SessionMessageTable)
      .where(
        and(
          eq(SessionMessageTable.id, messageID),
          eq(SessionMessageTable.session_id, event.data.sessionID),
          eq(SessionMessageTable.type, "assistant"),
        ),
      )
      .get()
      .pipe(Effect.orDie)
    if (!row) return
    const full =
      row.inlineCount > 0
        ? yield* db
            .select()
            .from(SessionMessageTable)
            .where(eq(SessionMessageTable.id, messageID))
            .get()
            .pipe(Effect.orDie)
        : undefined
    const message = full ? SessionHistory.decodeMessageRowSync(full) : undefined
    if (full && message?.type === "assistant") {
      if (carry) {
        // An older build that wrote inline content while part rows existed leaves both shapes on one message.
        // Keep the rows and append the inline parts after them, so a downgrade and re-upgrade loses nothing.
        const last = yield* db
          .select({ ordinal: sql<number | null>`max(${SessionPartTable.ordinal})` })
          .from(SessionPartTable)
          .where(eq(SessionPartTable.message_id, messageID))
          .get()
          .pipe(Effect.orDie)
        const first = (last?.ordinal ?? -1) + 1
        const partRows = message.content.map((part, index) =>
          partRow(
            event.data.sessionID,
            messageID,
            first + index,
            SessionHistory.encodePart(part),
            event.created,
            full.time_created,
          ),
        )
        yield* insertParts(db, partRows)
      }
      const { id: _, type: __, ...data } = encodeMessage({ ...message, content: [] })
      yield* db
        .update(SessionMessageTable)
        .set({ data })
        .where(and(eq(SessionMessageTable.id, messageID), eq(SessionMessageTable.session_id, event.data.sessionID)))
        .run()
        .pipe(Effect.orDie)
    }
    return { sessionID: event.data.sessionID, messageID, seq: row.seq } satisfies SessionBlob.Owner
  })
  // Assistant content is written only by the part methods below, which also record its blob refs. Envelope updates
  // keep whatever content the row already holds: inline for a legacy row that was never split, [] once it was.
  // json_extract rather than `->`, which the system SQLite on macOS 12 (3.37) can't parse.
  const updateMessage = (message: SessionMessage.Info) => {
    const {
      id: _,
      type: __,
      ...data
    } = encodeMessage(message.type === "assistant" ? { ...message, content: [] } : message)
    return db
      .update(SessionMessageTable)
      .set({
        ...(event.type === SessionEvent.Step.Started.type
          ? { time_created: DateTime.toEpochMillis(message.time.created) }
          : {}),
        data:
          message.type === "assistant"
            ? sql`json_set(${JSON.stringify(data)}, '$.content', json(coalesce(json_extract(${SessionMessageTable.data}, '$.content'), '[]')))`
            : data,
      })
      .where(and(eq(SessionMessageTable.id, message.id), eq(SessionMessageTable.session_id, event.data.sessionID)))
      .run()
      .pipe(Effect.orDie)
  }
  const reads = assistantReads(db, event, (row) => Effect.sync(() => SessionHistory.decodeMessageRowSync(row)))
  return {
    ...reads,
    appendAssistantPart(messageID, part) {
      return Effect.gen(function* () {
        const owner = yield* prepareAssistantParts(messageID, true)
        if (!owner) return
        const data = SessionHistory.encodePart(yield* SessionBlob.externalizePart(part))
        const next = yield* db
          .select({ ordinal: sql<number>`coalesce(max(${SessionPartTable.ordinal}) + 1, 0)` })
          .from(SessionPartTable)
          .where(eq(SessionPartTable.message_id, messageID))
          .get()
          .pipe(Effect.orDie)
        yield* db
          .insert(SessionPartTable)
          .values(partRow(event.data.sessionID, messageID, next?.ordinal ?? 0, data, event.created))
          .run()
          .pipe(Effect.orDie)
        yield* SessionBlob.recordRefs(db, owner, { content: [data] })
      })
    },
    updateAssistantPart(messageID, match, recipe) {
      return Effect.gen(function* () {
        const owner = yield* prepareAssistantParts(messageID, true)
        if (!owner) return
        const row = yield* db
          .select()
          .from(SessionPartTable)
          .where(
            and(
              eq(SessionPartTable.message_id, messageID),
              eq(SessionPartTable.session_id, event.data.sessionID),
              eq(SessionPartTable.type, match.type),
              match.callID !== undefined ? eq(SessionPartTable.call_id, match.callID) : undefined,
              match.incompleteReasoning
                ? sql`json_extract(${SessionPartTable.data}, '$.time.completed') is null`
                : undefined,
            ),
          )
          .orderBy(desc(SessionPartTable.ordinal))
          .limit(1)
          .get()
          .pipe(Effect.orDie)
        if (!row) return

        const current = SessionHistory.decodePartRowSync(row) as Extract<
          SessionMessage.AssistantContent,
          { readonly type: typeof match.type }
        >
        const updated = produce(current, recipe)
        if (updated === current) return
        // `externalizePart` returns the same part when it moved nothing, so streaming updates skip the ref tables.
        const stored = yield* SessionBlob.externalizePart(updated)
        const data = SessionHistory.encodePart(stored)
        yield* db
          .update(SessionPartTable)
          .set({ data, time_updated: event.created })
          .where(and(eq(SessionPartTable.message_id, messageID), eq(SessionPartTable.ordinal, row.ordinal)))
          .run()
          .pipe(Effect.orDie)
        if (stored !== updated) yield* SessionBlob.recordRefs(db, owner, { content: [data] })
      })
    },
    replaceAssistantParts(messageID, parts) {
      return Effect.gen(function* () {
        const owner = yield* prepareAssistantParts(messageID, false)
        if (!owner) return
        yield* db.delete(SessionPartTable).where(eq(SessionPartTable.message_id, messageID)).run().pipe(Effect.orDie)
        const stored = yield* Effect.forEach(parts, (part) => SessionBlob.externalizePart(part))
        const partRows = stored.map((part, ordinal) =>
          partRow(event.data.sessionID, messageID, ordinal, SessionHistory.encodePart(part), event.created),
        )
        yield* insertParts(db, partRows)
        // A content rewrite may drop media, so refs the new parts no longer name are released.
        yield* SessionBlob.syncRefs(db, owner, { content: partRows.map((part) => part.data) })
      })
    },
    updateAssistant: updateMessage,
    updateShell: updateMessage,
    updateCompaction: updateMessage,
  }
}

const encodeStored = (message: SessionMessage.Info | SessionStored.User) =>
  message.type === "user" ? encodeStoredUser(message) : encodeMessage(message)

const insertMessage = Effect.fnUntraced(function* (
  db: DatabaseService,
  event: SessionEvent.DurableEvent,
  message: SessionMessage.Info | SessionStored.User,
) {
  const stored = yield* SessionBlob.externalize(message)
  const { id: _, type, ...data } = encodeStored(stored)
  const timeCreated = DateTime.toEpochMillis(message.time.created)
  // Assistant content goes to session_part rows; the message row keeps an empty envelope.
  const parts = stored.type === "assistant" ? stored.content : []
  yield* db
    .insert(SessionMessageTable)
    .values({
      id: message.id,
      session_id: event.data.sessionID,
      type,
      seq: event.durable.seq,
      time_created: timeCreated,
      data: "content" in data && parts.length > 0 ? { ...data, content: [] } : data,
    })
    .run()
    .pipe(Effect.orDie)
  const partRows = parts.map((part, ordinal) =>
    partRow(event.data.sessionID, message.id, ordinal, SessionHistory.encodePart(part), event.created, timeCreated),
  )
  yield* insertParts(db, partRows)
  yield* SessionBlob.recordRefs(
    db,
    { sessionID: event.data.sessionID, messageID: message.id, seq: event.durable.seq },
    data,
  )
})

type Terminal = {
  outcome: NonNullable<SessionSchema.Info["outcome"]>
  time: number
}

/** The newest terminal message, which owns the session summary. */
function latestTerminal(db: DatabaseService, sessionID: SessionSchema.ID) {
  return db
    .select({
      outcome: sql<NonNullable<SessionSchema.Info["outcome"]>>`json_extract(${SessionMessageTable.data}, '$.outcome')`,
      time: SessionMessageTable.time_created,
    })
    .from(SessionMessageTable)
    .where(and(eq(SessionMessageTable.session_id, sessionID), eq(SessionMessageTable.type, "idle")))
    .orderBy(desc(SessionMessageTable.seq))
    .limit(1)
    .get()
    .pipe(Effect.orDie)
}

/**
 * Summary columns derived from the newest surviving terminal message. A
 * committed revert removes terminal messages, so the summary has to follow
 * the newest one left instead of keeping the outcome it reverted away.
 */
function terminalSummary(terminal: Terminal | undefined, advance: boolean) {
  // A start after the last terminal is an execution still running, which a revert commit can land during.
  const running = sql`${SessionTable.time_busy} > coalesce(${SessionTable.time_idle}, -1)`
  if (!terminal)
    return {
      idle_outcome: null,
      time_idle: null,
      time_busy: sql`case when ${running} then ${SessionTable.time_busy} else null end`,
    }
  return {
    idle_outcome: terminal.outcome,
    // Unread uses a strict timestamp comparison, so a new terminal must advance even within one millisecond.
    time_idle: advance
      ? sql`max(${terminal.time}, coalesce(${SessionTable.time_idle} + 1, ${terminal.time}))`
      : terminal.time,
    // Otherwise a start after the newest terminal belonged to an execution whose messages no longer survive.
    time_busy: sql`case when ${running} then ${SessionTable.time_busy} else min(coalesce(${SessionTable.time_busy}, ${terminal.time}), ${terminal.time}) end`,
  }
}

function projectIdle(
  db: DatabaseService,
  event:
    | typeof SessionEvent.Execution.Succeeded.Type
    | typeof SessionEvent.Execution.Failed.Type
    | typeof SessionEvent.Execution.Interrupted.Type,
) {
  return Effect.gen(function* () {
    yield* run(db, event)
    if (event.type === SessionEvent.Execution.Interrupted.type && event.data.reason === "shutdown") return
    const terminal = yield* latestTerminal(db, event.data.sessionID)
    yield* setIdle(db, event.data.sessionID, terminal)
  })
}

export function setIdle(db: DatabaseService, sessionID: SessionSchema.ID, terminal: Terminal | undefined) {
  return setSession(db, sessionID, {
    ...terminalSummary(terminal, true),
    time_updated: sql`${SessionTable.time_updated}`,
  })
}

const layer = Layer.effectDiscard(
  Effect.gen(function* () {
    const bus = yield* Bus.Service
    const db = (yield* Database.Service).db
    const repl = yield* CodeModeRepl.Service
    // Sessions whose ownership came from the directory's previous resolution
    // follow its new identity. Location, transcript, instructions, and recency
    // are untouched: the session did not move, its directory got identified.
    yield* bus.project(Worktree.Event.Resolved, (event) =>
      Effect.gen(function* () {
        const candidates = [
          ...new Set(
            [event.data.previous, Project.ID.global, ...(event.data.adopted ?? [])].filter(
              (id) => id !== event.data.projectID,
            ),
          ),
        ]
        if (candidates.length === 0) return
        const rows = yield* db
          .select({
            id: SessionTable.id,
            directory: SessionTable.directory,
            projectID: SessionTable.project_id,
            canonical: ProjectTable.worktree,
          })
          .from(SessionTable)
          .innerJoin(ProjectTable, eq(SessionTable.project_id, ProjectTable.id))
          .where(
            and(
              inArray(SessionTable.project_id, candidates),
              isNull(SessionTable.workspace_id),
              or(
                event.data.adopted?.length ? inArray(SessionTable.project_id, event.data.adopted) : undefined,
                and(
                  gte(SessionTable.directory, event.data.directory),
                  lte(SessionTable.directory, AbsolutePath.make(event.data.directory + "\uffff")),
                ),
              ),
            ),
          )
          .all()
          .pipe(Effect.orDie)
        yield* Effect.forEach(
          rows,
          (row) => {
            const directory = event.data.adopted?.includes(row.projectID)
              ? row.canonical
              : AbsolutePath.make(path.resolve(row.directory))
            if (!FSUtil.contains(event.data.directory, directory)) return Effect.void
            return setSession(db, row.id, {
              project_id: event.data.projectID,
              path: RelativePath.make(path.relative(event.data.directory, directory).replaceAll("\\", "/")),
              // Self-assignment suppresses the column's $onUpdate: adoption is not activity.
              time_updated: sql`${SessionTable.time_updated}`,
            })
          },
          { discard: true },
        )
        // Automations follow the same way, or every run fails because its session moved to another project.
        const automations = yield* db
          .select({ id: AutomationTable.id, directory: AutomationTable.directory })
          .from(AutomationTable)
          .where(
            and(
              inArray(AutomationTable.project_id, candidates),
              gte(AutomationTable.directory, event.data.directory),
              lte(AutomationTable.directory, event.data.directory + "\uffff"),
            ),
          )
          .all()
          .pipe(Effect.orDie)
        const moved = automations
          .filter((row) => FSUtil.contains(event.data.directory, path.resolve(row.directory)))
          .map((row) => row.id)
        if (moved.length === 0) return
        yield* db
          .update(AutomationTable)
          .set({ project_id: event.data.projectID, time_updated: sql`${AutomationTable.time_updated}` })
          .where(inArray(AutomationTable.id, moved))
          .run()
          .pipe(Effect.orDie)
      }),
    )
    yield* Effect.forEach(
      SessionEvent.DurableDefinitions,
      (definition) => bus.project(definition, (event) => projectSession(db, repl, event)),
      { discard: true },
    )
    yield* bus.subscribe([SessionEvent.Step.Ended, SessionEvent.Step.Failed, SessionEvent.UsageRecorded]).pipe(
      Stream.runForEach((event) => {
        if (
          event.type === SessionEvent.Step.Failed.type &&
          (event.data.cost === undefined || event.data.tokens === undefined)
        )
          return Effect.void
        return publishSessionUsage(db, bus, event.data.sessionID)
      }),
      Effect.forkScoped({ startImmediately: true }),
    )
  }),
)

/**
 * Returns pending post-boundary inbox IDs belonging to subagents from surviving parent history so
 * committing a revert preserves their completion reports while discarding reports from reverted turns.
 */
const survivingSubagentInboxIDs = Effect.fnUntraced(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  boundarySeq: number,
  boundaryTimeCreated: number,
  postBoundaryInbox: ReadonlyArray<
    Pick<typeof SessionInboxTable.$inferSelect, "id" | "type" | "payload">
  >,
): Effect.fn.Return<ReadonlyArray<SessionMessage.ID>> {
  const reports: Array<{ id: SessionMessage.ID; childID: SessionSchema.ID }> = []
  for (const row of postBoundaryInbox) {
    if (row.type !== "synthetic" || !("metadata" in row.payload)) continue
    const metadata = row.payload.metadata
    if (
      metadata !== undefined &&
      metadata !== null &&
      typeof metadata === "object" &&
      !Array.isArray(metadata) &&
      metadata.source === "subagent" &&
      typeof metadata.childID === "string"
    )
      reports.push({ id: row.id, childID: metadata.childID as SessionSchema.ID })
  }
  if (reports.length === 0) return []

  const toolCalls = yield* db
    .select({
      seq: SessionMessageTable.seq,
      childID: sql<string | null>`coalesce(json_extract(${SessionPartTable.data}, '$.state.metadata.sessionID'), json_extract(${SessionPartTable.data}, '$.state.input.sessionID'))`,
    })
    .from(SessionPartTable)
    .innerJoin(SessionMessageTable, eq(SessionPartTable.message_id, SessionMessageTable.id))
    .where(
      and(
        eq(SessionPartTable.session_id, sessionID),
        eq(SessionPartTable.type, "tool"),
        sql`json_extract(${SessionPartTable.data}, '$.name') = 'subagent'`,
      ),
    )
    .all()
    .pipe(Effect.orDie)

  const survivingTools = new Set<string>()
  const revertedTools = new Set<string>()
  for (const call of toolCalls) {
    if (call.childID === null) continue
    if (call.seq < boundarySeq) survivingTools.add(call.childID)
    else revertedTools.add(call.childID)
  }

  // Fallback for subagent children spawned without a parent tool part (e.g. subagent commands).
  const unresolved = reports
    .map((report) => report.childID)
    .filter((childID) => !revertedTools.has(childID) && !survivingTools.has(childID))
  const preBoundaryChildren = new Set<string>()
  for (const batch of DatabaseBatch.batches([...new Set(unresolved)], 1, 1)) {
    const rows = yield* db
      .select({ id: SessionTable.id, timeCreated: SessionTable.time_created })
      .from(SessionTable)
      .where(and(eq(SessionTable.parent_id, sessionID), inArray(SessionTable.id, batch)))
      .all()
      .pipe(Effect.orDie)
    for (const row of rows) {
      if (row.timeCreated < boundaryTimeCreated) preBoundaryChildren.add(row.id)
    }
  }

  return reports
    .filter(
      (report) =>
        !revertedTools.has(report.childID) &&
        (survivingTools.has(report.childID) || preBoundaryChildren.has(report.childID)),
    )
    .map((report) => report.id)
})

function projectSession(
  db: DatabaseService,
  repl: CodeModeRepl.Interface,
  event: SessionEvent.DurableEvent,
): Effect.Effect<void> {
  switch (event.type) {
    case SessionEvent.Created.type:
      return Effect.gen(function* () {
        const stored = yield* db
          .insert(SessionTable)
          .values({
            id: event.data.sessionID,
            project_id: event.data.projectID,
            workspace_id: event.data.location.workspaceID ?? null,
            parent_id: event.data.parentID,
            slug: event.data.slug,
            directory: event.data.location.directory,
            path: event.data.subpath,
            title: event.data.title,
            agent: event.data.agent,
            model: event.data.model,
            metadata: SessionCwdStore.writeStored(event.data.metadata, undefined),
            permission: event.data.permissions,
            version: event.data.version,
            time_created: event.created,
            time_updated: event.created,
          })
          .onConflictDoNothing()
          .returning({ sessionID: SessionTable.id })
          .get()
          .pipe(Effect.orDie)
        if (!stored) return yield* Effect.die(new SessionAlreadyProjected())
      })
    case SessionEvent.Moved.type:
      return Effect.gen(function* () {
        yield* run(db, event)
        yield* setSession(db, event.data.sessionID, {
          directory: event.data.location.directory,
          path: event.data.subpath,
          ...(event.data.projectID ? { project_id: event.data.projectID } : {}),
          workspace_id: event.data.location.workspaceID ?? null,
          time_updated: event.created,
        })
        if (!event.data.projectID) return
        // Automations that run through the session follow it to the new project, or every run pauses. A prompt sent to
        // another session depends only on that session's project, so it stays.
        const automations = yield* db
          .select({ id: AutomationTable.id, action: AutomationTable.action })
          .from(AutomationTable)
          .where(eq(AutomationTable.session_id, event.data.sessionID))
          .all()
          .pipe(Effect.orDie)
        const moved = automations
          .filter(
            (row) =>
              row.action.type !== "prompt" ||
              row.action.to.session === undefined ||
              row.action.to.session === event.data.sessionID,
          )
          .map((row) => row.id)
        if (moved.length === 0) return
        yield* db
          .update(AutomationTable)
          .set({ project_id: event.data.projectID, time_updated: sql`${AutomationTable.time_updated}` })
          .where(inArray(AutomationTable.id, moved))
          .run()
          .pipe(Effect.orDie)
      })
    case SessionEvent.Deleted.type:
      return Effect.gen(function* () {
        yield* SessionBlob.releaseSession(db, event.data.sessionID)
        yield* repl.releaseSession(db, event.data.sessionID)
        yield* db.delete(SessionTable).where(eq(SessionTable.id, event.data.sessionID)).run().pipe(Effect.orDie)
      })
    case SessionEvent.AgentSelected.type:
      return Effect.gen(function* () {
        yield* run(db, event)
        yield* setSession(db, event.data.sessionID, { agent: event.data.agent, time_updated: event.created })
      })
    case SessionEvent.ModelSelected.type:
      return Effect.gen(function* () {
        yield* run(db, event)
        yield* setSession(db, event.data.sessionID, { model: event.data.model, time_updated: event.created })
      })
    case SessionEvent.Renamed.type:
      return setSession(db, event.data.sessionID, { title: event.data.title, time_updated: event.created })
    case SessionEvent.MetadataUpdated.type:
      return Effect.gen(function* () {
        const existing = yield* SessionCwdStore.read(db, event.data.sessionID)
        yield* setSession(db, event.data.sessionID, {
          metadata: SessionCwdStore.writeStored(event.data.metadata, existing),
          time_updated: event.created,
        })
      })
    case SessionEvent.Permissions.type:
      return setSession(db, event.data.sessionID, { permission: event.data.permissions, time_updated: event.created })
    case SessionEvent.Viewed.type: {
      const idle = event.data.idle
      return setSession(db, event.data.sessionID, {
        // Monotone watermark: a duplicate or stale view never regresses, and a terminal event
        // committing after the viewer's observation keeps the newer idle transition unread.
        time_viewed: sql`max(${idle}, coalesce(${SessionTable.time_viewed}, ${idle}))`,
        time_updated: sql`${SessionTable.time_updated}`,
      })
    }
    case SessionEvent.Archived.type:
      return setSession(db, event.data.sessionID, { time_archived: event.created, time_updated: event.created })
    case SessionEvent.Unarchived.type:
      return setSession(db, event.data.sessionID, { time_archived: null, time_updated: event.created })
    case SessionEvent.UsageRecorded.type:
      return applyUsage(db, event.data.sessionID, event.data)
    case SessionEvent.Forked.type:
      return projectFork(db, repl, event)
    case SessionEvent.InboxDelivered.type:
      return Effect.gen(function* () {
        const input = yield* SessionInbox.projectDelivered(db, {
          id: event.data.inboxID,
          sessionID: event.data.sessionID,
        })
        const time = { created: DateTime.makeUnsafe(event.created) }
        if (input.type === "user")
          yield* insertMessage(db, event, {
            id: input.id,
            type: "user",
            metadata: input.payload.metadata,
            text: input.payload.text,
            files: input.payload.files,
            agents: input.payload.agents,
            skills: input.payload.skills,
            time,
          })
        if (input.type === "synthetic")
          yield* insertMessage(db, event, {
            id: input.id,
            type: "synthetic",
            text: input.payload.text,
            description: input.payload.description,
            metadata: input.payload.metadata,
            time,
          })
      })
    case SessionEvent.InboxEnqueued.type:
      return Effect.gen(function* () {
        yield* SessionInbox.projectAdmitted(db, {
          enqueuedSeq: event.durable.seq,
          id: event.data.inboxID,
          sessionID: event.data.sessionID,
          item: event.data.item,
          timeCreated: event.created,
        })
        yield* touch(db, event)
      })
    case SessionEvent.InboxCancelled.type:
      return SessionInbox.projectCancelled(db, {
        id: event.data.inboxID,
        sessionID: event.data.sessionID,
      })
    case SessionEvent.InboxDeliveryChanged.type:
      return SessionInbox.projectDeliveryChanged(db, {
        id: event.data.inboxID,
        sessionID: event.data.sessionID,
        delivery: event.data.delivery,
      })
    case SessionEvent.Execution.Started.type:
      return setSession(db, event.data.sessionID, {
        time_busy: event.created,
        time_updated: sql`${SessionTable.time_updated}`,
      })
    case SessionEvent.Execution.Succeeded.type:
    case SessionEvent.Execution.Failed.type:
    case SessionEvent.Execution.Interrupted.type:
      return projectIdle(db, event)
    case SessionEvent.InstructionsUpdated.type:
      return Effect.gen(function* () {
        yield* run(db, event)
        yield* InstructionState.apply(db, event.data.sessionID, event.durable.seq, event.data.delta)
      })
    case SessionEvent.Step.Started.type:
      return Effect.gen(function* () {
        yield* run(db, event)
        yield* touch(db, event)
      })
    case SessionEvent.Step.Ended.type:
      return Effect.gen(function* () {
        yield* run(db, event)
        yield* applyUsage(db, event.data.sessionID, event.data, event.created)
      })
    case SessionEvent.Step.Failed.type:
      return Effect.gen(function* () {
        yield* run(db, event)
        if (event.data.cost !== undefined && event.data.tokens !== undefined)
          yield* applyUsage(
            db,
            event.data.sessionID,
            { cost: event.data.cost, tokens: event.data.tokens },
            event.created,
          )
        else yield* touch(db, event)
      })
    case SessionEvent.Compaction.Ended.type:
      return Effect.gen(function* () {
        yield* run(db, event)
        yield* InstructionState.advanceEpoch(db, event.data.sessionID, event.durable.seq)
      })
    case SessionEvent.RevertEvent.Staged.type:
      repl.forget(event.data.sessionID)
      return setSession(db, event.data.sessionID, { revert: event.data.revert, time_updated: event.created })
    case SessionEvent.RevertEvent.Cleared.type:
      repl.forget(event.data.sessionID)
      return setSession(db, event.data.sessionID, { revert: null, time_updated: event.created })
    case SessionEvent.RevertEvent.Committed.type:
      return Effect.gen(function* () {
        const boundary = yield* db
          .select({ seq: SessionMessageTable.seq, timeCreated: SessionMessageTable.time_created })
          .from(SessionMessageTable)
          .where(
            and(eq(SessionMessageTable.session_id, event.data.sessionID), eq(SessionMessageTable.id, event.data.to)),
          )
          .get()
          .pipe(Effect.orDie)
        if (!boundary) return yield* Effect.die(new Error(`Revert boundary message not found: ${event.data.to}`))
        const postBoundaryInbox = yield* db
          .select({
            id: SessionInboxTable.id,
            type: SessionInboxTable.type,
            payload: SessionInboxTable.payload,
          })
          .from(SessionInboxTable)
          .where(
            and(
              eq(SessionInboxTable.session_id, event.data.sessionID),
              gte(SessionInboxTable.enqueued_seq, boundary.seq),
            ),
          )
          .all()
          .pipe(Effect.orDie)
        const keepInboxIDs = yield* survivingSubagentInboxIDs(
          db,
          event.data.sessionID,
          boundary.seq,
          boundary.timeCreated,
          postBoundaryInbox,
        )
        yield* db
          .delete(SessionMessageTable)
          .where(
            and(eq(SessionMessageTable.session_id, event.data.sessionID), gte(SessionMessageTable.seq, boundary.seq)),
          )
          .run()
          .pipe(Effect.orDie)
        if (keepInboxIDs.length === 0)
          yield* db
            .delete(SessionInboxTable)
            .where(
              and(
                eq(SessionInboxTable.session_id, event.data.sessionID),
                gte(SessionInboxTable.enqueued_seq, boundary.seq),
              ),
            )
            .run()
            .pipe(Effect.orDie)
        else {
          const keepSet = new Set(keepInboxIDs)
          const discardIDs = postBoundaryInbox.filter((row) => !keepSet.has(row.id)).map((row) => row.id)
          for (const batch of DatabaseBatch.batches(discardIDs, 1, 1))
            yield* db
              .delete(SessionInboxTable)
              .where(and(eq(SessionInboxTable.session_id, event.data.sessionID), inArray(SessionInboxTable.id, batch)))
              .run()
              .pipe(Effect.orDie)
        }
        // The boundary took the terminal messages with it, so the summary follows the newest one left.
        const terminal = yield* latestTerminal(db, event.data.sessionID)
        const remainingInbox = yield* db
          .select({ id: SessionInboxTable.id })
          .from(SessionInboxTable)
          .where(eq(SessionInboxTable.session_id, event.data.sessionID))
          .limit(1)
          .get()
          .pipe(Effect.orDie)
        // The discarded history takes its owed drains with it; any surviving work keeps the doorbell rung.
        yield* setSession(db, event.data.sessionID, {
          ...terminalSummary(terminal, false),
          revert: null,
          doorbell: remainingInbox !== undefined,
          time_updated: event.created,
        })
        yield* InstructionState.rewind(db, event.data.sessionID, boundary.seq)
        yield* SessionBlob.releaseFrom(db, event.data.sessionID, boundary.seq, keepInboxIDs)
        yield* repl.releaseFrom(db, event.data.sessionID, boundary.seq)
      })
    case SessionEvent.MessageContentUpdated.type:
    case SessionEvent.Synthetic.type:
    case SessionEvent.Skill.Activated.type:
    case SessionEvent.Shell.Started.type:
    case SessionEvent.Shell.Ended.type:
    case SessionEvent.Step.FirstToken.type:
    case SessionEvent.Step.Streamed.type:
    case SessionEvent.Text.Started.type:
    case SessionEvent.Text.Ended.type:
    case SessionEvent.Tool.Input.Started.type:
    case SessionEvent.Tool.Input.Ended.type:
    case SessionEvent.Tool.Called.type:
    case SessionEvent.Tool.Durable.type:
    case SessionEvent.Tool.Success.type:
    case SessionEvent.Tool.Failed.type:
    case SessionEvent.Reasoning.Started.type:
    case SessionEvent.Reasoning.Ended.type:
    case SessionEvent.RetryScheduled.type:
    case SessionEvent.Compaction.Started.type:
    case SessionEvent.Compaction.Failed.type:
      return run(db, event)
    default: {
      const exhaustive: never = event
      return exhaustive
    }
  }
}

export const node = makeGlobalNode({
  name: "session-projector",
  layer,
  deps: [Bus.node, Database.node, CodeModeRepl.node],
})
