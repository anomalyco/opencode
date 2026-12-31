export * as ToolState from "./tool-state.js"

import { createHash } from "crypto"
import { Message, type ToolDefinition, type ToolDefinitionInput } from "@opencode/ai/effect"
import { and, eq, inArray, ne } from "drizzle-orm"
import { Effect, type Schema } from "effect"
import { DatabaseBatch } from "../database/batch.js"
import type { Database } from "../database/database.js"
import { canonicalJson } from "../util/canonical-json.js"
import type { SessionSchema } from "./schema.js"
import { ToolBlobTable, ToolStateTable, type ToolStateChange, type ToolStateEntry } from "./sql.js"

type DatabaseService = Database.Interface["db"]
type RequestMessage = Message | ReturnType<typeof Message.tools>

export interface Input {
  readonly db: DatabaseService
  readonly sessionID: SessionSchema.ID
  /** `${providerID}/${modelID}` so variants share a baseline while switching models starts fresh. */
  readonly model: string
  readonly tools: ReadonlyArray<ToolDefinition.Input>
  readonly messages: ReadonlyArray<Message>
  readonly seqs: ReadonlyMap<string, number>
  /** False replays the recorded tools without saving a new baseline or diff, for requests beside the session's steps. */
  readonly persist: boolean
}

export interface Applied {
  readonly tools: ReadonlyArray<ToolDefinition.Input>
  readonly messages: ReadonlyArray<RequestMessage>
  /** True when `tools` is a previously recorded baseline rather than a fresh snapshot of the current tools. */
  readonly replayed: boolean
}

/**
 * Keeps the session's leading tool list fixed across steps and appends `Message.tools` markers for later
 * additions, removals, and replacements. Writes to SQLite only when starting a baseline or recording a diff, and only
 * with `persist`.
 */
export const apply = Effect.fn("ToolState.apply")(function* (input: Input): Effect.fn.Return<Applied> {
  const anchors = findAnchors(input.messages, input.seqs)
  if (anchors === undefined) return { tools: input.tools, messages: input.messages, replayed: false }

  const currentBlobs = new Map<string, ToolDefinitionInput>()
  const current: Array<ToolStateEntry> = input.tools.map((tool) => {
    // Strip `undefined` fields and store canonical key order so wire JSON never shifts across steps or sessions.
    const raw = JSON.parse(JSON.stringify(tool)) as Schema.Json
    const encoded = canonicalJson(raw)
    const value = JSON.parse(encoded) as ToolDefinitionInput
    const hash = createHash("sha256").update(encoded).digest("hex")
    currentBlobs.set(hash, value)
    return [tool.name, hash] as const
  })

  const reset = Effect.fnUntraced(function* () {
    if (input.persist)
      yield* save(input.db, currentBlobs, {
        session_id: input.sessionID,
        model: input.model,
        epoch_start: anchors.first,
        baseline: current,
        changes: [],
      })
    return { tools: current.map(([, hash]) => currentBlobs.get(hash)!), messages: input.messages, replayed: false }
  })

  const stored = yield* find(input.db, input.sessionID)
  if (!stored) return yield* reset()

  // Ignore changes past the active window (e.g. a truncated/staged view) without overwriting the stored tail.
  const active = stored.changes.filter((change) => change.after <= anchors.last)
  const hasTail = active.length < stored.changes.length
  if (stored.model !== input.model || stored.epoch_start !== anchors.first) {
    if (hasTail && anchors.first >= stored.epoch_start)
      return { tools: input.tools, messages: input.messages, replayed: false }
    return yield* reset()
  }
  if (active.some((change) => !anchors.positions.has(change.after))) {
    if (hasTail) return { tools: input.tools, messages: input.messages, replayed: false }
    return yield* reset()
  }

  const delta = diff(fold(stored.baseline, active), current)
  const changed = delta.add.length > 0 || delta.remove.length > 0
  const nextChanges = changed ? appendChange(stored.baseline, active, anchors.last, current, delta) : active

  const needed = [
    ...stored.baseline.map(([, hash]) => hash),
    ...nextChanges.flatMap((change) => change.add.map(([, hash]) => hash)),
  ]
  const blobs = yield* loadBlobs(input.db, needed, currentBlobs)
  if (!blobs) {
    if (hasTail) return { tools: input.tools, messages: input.messages, replayed: false }
    return yield* reset()
  }

  if (input.persist && changed && !hasTail) {
    const added = new Map<string, ToolDefinitionInput>()
    const tail = nextChanges.at(-1)
    for (const [, hash] of tail?.after === anchors.last ? tail.add : []) {
      const value = currentBlobs.get(hash)
      if (value !== undefined) added.set(hash, value)
    }
    yield* save(input.db, added, {
      session_id: input.sessionID,
      model: input.model,
      epoch_start: stored.epoch_start,
      baseline: stored.baseline,
      changes: nextChanges,
    })
  }

  const baseline = stored.baseline.map(([, hash]) => blobs.get(hash)!)
  if (nextChanges.length === 0) return { tools: baseline, messages: input.messages, replayed: true }

  const markers = new Map<number, Array<ReturnType<typeof Message.tools>>>()
  for (const change of nextChanges) {
    const index = anchors.positions.get(change.after)!
    const list = markers.get(index) ?? []
    list.push(
      Message.tools({
        add: change.add.map(([, hash]) => blobs.get(hash)!),
        remove: change.remove,
      }),
    )
    markers.set(index, list)
  }
  const messages = input.messages.flatMap((message, index): ReadonlyArray<RequestMessage> => {
    const list = markers.get(index)
    return list === undefined ? [message] : [message, ...list]
  })
  return { tools: baseline, messages, replayed: true }
})

/** Clears a session's recorded tool state (for example after compaction) so the next step starts a fresh baseline. */
export const clear = Effect.fn("ToolState.clear")(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  yield* db.delete(ToolStateTable).where(eq(ToolStateTable.session_id, sessionID)).run().pipe(Effect.orDie)
})

/** Clears recorded tool state when switching to a different provider/model; variant changes keep the baseline. */
export const clearIfModelChanged = Effect.fn("ToolState.clearIfModelChanged")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  model: string,
) {
  yield* db
    .delete(ToolStateTable)
    .where(and(eq(ToolStateTable.session_id, sessionID), ne(ToolStateTable.model, model)))
    .run()
    .pipe(Effect.orDie)
})

/**
 * After a committed revert removed messages from `boundary` on, drops changes anchored at or after `boundary`.
 * Clears the state when the revert removed the epoch start so the next step starts a fresh baseline.
 */
export const rewind = Effect.fn("ToolState.rewind")(function* (
  db: DatabaseService,
  sessionID: SessionSchema.ID,
  boundary: number,
) {
  const state = yield* find(db, sessionID)
  if (!state) return
  if (boundary <= state.epoch_start) return yield* clear(db, sessionID)
  const changes = state.changes.filter((change) => change.after < boundary)
  if (changes.length === state.changes.length) return
  yield* db
    .update(ToolStateTable)
    .set({ changes })
    .where(eq(ToolStateTable.session_id, sessionID))
    .run()
    .pipe(Effect.orDie)
})

/** Copies the parent's tool state sliced through `copiedSeq` when the fork still includes the epoch start. */
export const fork = Effect.fn("ToolState.fork")(function* (
  db: DatabaseService,
  parentID: SessionSchema.ID,
  sessionID: SessionSchema.ID,
  copiedSeq: number,
) {
  const state = yield* find(db, parentID)
  if (!state || copiedSeq < state.epoch_start) return
  yield* db
    .insert(ToolStateTable)
    .values({
      session_id: sessionID,
      model: state.model,
      epoch_start: state.epoch_start,
      baseline: state.baseline,
      changes: state.changes.filter((change) => change.after <= copiedSeq),
    })
    .onConflictDoNothing()
    .run()
    .pipe(Effect.orDie)
})

function findAnchors(messages: ReadonlyArray<Message>, seqs: ReadonlyMap<string, number>) {
  const positions = new Map<number, number>()
  let first: number | undefined
  let last: number | undefined
  for (let i = 0; i < messages.length; i++) {
    const id = messages[i]!.id
    const seq = id === undefined ? undefined : seqs.get(id)
    if (seq === undefined) continue
    // Emit markers after an assistant message's tool results, never between tool_use and tool_result.
    let end = i
    while (end + 1 < messages.length && messages[end + 1]!.role === "tool") end++
    positions.set(seq, end)
    if (first === undefined) first = seq
    last = seq
  }
  if (first === undefined || last === undefined) return undefined
  return { first, last, positions }
}

function fold(baseline: ReadonlyArray<ToolStateEntry>, changes: ReadonlyArray<ToolStateChange>) {
  const state = new Map(baseline)
  for (const change of changes) {
    for (const name of change.remove) state.delete(name)
    for (const [name, hash] of change.add) state.set(name, hash)
  }
  return state
}

function diff(previous: ReadonlyMap<string, string>, current: ReadonlyArray<ToolStateEntry>) {
  const names = new Set(current.map(([name]) => name))
  return {
    add: current.filter(([name, hash]) => previous.get(name) !== hash),
    remove: [...previous.keys()].filter((name) => !names.has(name)),
  }
}

function appendChange(
  baseline: ReadonlyArray<ToolStateEntry>,
  active: ReadonlyArray<ToolStateChange>,
  anchor: number,
  current: ReadonlyArray<ToolStateEntry>,
  delta: { readonly add: ReadonlyArray<ToolStateEntry>; readonly remove: ReadonlyArray<string> },
): ReadonlyArray<ToolStateChange> {
  if (active.at(-1)?.after !== anchor) return [...active, { after: anchor, ...delta }]
  // Re-diff against the state before this anchor so retries merge cleanly and drop no-op entries.
  const prior = active.slice(0, -1)
  const merged = diff(fold(baseline, prior), current)
  if (merged.add.length === 0 && merged.remove.length === 0) return prior
  return [...prior, { after: anchor, ...merged }]
}

const find = Effect.fnUntraced(function* (db: DatabaseService, sessionID: SessionSchema.ID) {
  return yield* db
    .select()
    .from(ToolStateTable)
    .where(eq(ToolStateTable.session_id, sessionID))
    .get()
    .pipe(Effect.orDie)
})

const loadBlobs = Effect.fnUntraced(function* (
  db: DatabaseService,
  hashes: ReadonlyArray<string>,
  known: ReadonlyMap<string, ToolDefinitionInput>,
) {
  const blobs = new Map(known)
  const missing = [...new Set(hashes)].filter((hash) => !blobs.has(hash))
  if (missing.length === 0) return blobs
  for (const batch of DatabaseBatch.batches(missing, 1)) {
    const rows = yield* db
      .select()
      .from(ToolBlobTable)
      .where(inArray(ToolBlobTable.hash, batch))
      .all()
      .pipe(Effect.orDie)
    for (const row of rows) blobs.set(row.hash, row.value)
  }
  return missing.every((hash) => blobs.has(hash)) ? blobs : undefined
})

const save = Effect.fnUntraced(function* (
  db: DatabaseService,
  blobs: ReadonlyMap<string, ToolDefinitionInput>,
  row: typeof ToolStateTable.$inferInsert,
) {
  const blobRows = Array.from(blobs, ([hash, value]) => ({ hash, value }))
  yield* db
    .transaction(
      () =>
        Effect.gen(function* () {
          for (const batch of DatabaseBatch.insertBatches(ToolBlobTable, blobRows)) {
            yield* db.insert(ToolBlobTable).values(batch).onConflictDoNothing().run().pipe(Effect.orDie)
          }
          yield* db
            .insert(ToolStateTable)
            .values(row)
            .onConflictDoUpdate({
              target: ToolStateTable.session_id,
              set: {
                model: row.model,
                epoch_start: row.epoch_start,
                baseline: row.baseline,
                changes: row.changes,
              },
            })
            .run()
            .pipe(Effect.orDie)
        }),
      { behavior: "immediate" },
    )
    .pipe(Effect.orDie)
})
