export * as SharedQuestions from "./shared-questions"

import type { Database } from "@opencode/core/database/database"
import { SessionQuestion } from "@opencode/core/session/question"
import type { OpenCodeEvent } from "@opencode/protocol/groups/event"
import { Event } from "@opencode/schema/event"
import type { Form } from "@opencode/schema/form"
import { SessionID } from "@opencode/schema/session-id"
import { Clock, Effect, Schedule } from "effect"

type Phase = "pending" | "settled" | "waiting" | "idle"
export type Pending = Map<
  Form.ID,
  { sessionID: string; location: SessionQuestion.Recent["location"]; pid: number; owner: string }
>

// A local reply or deletion already cleared the UI, even if the row disappears before the next scan.
export function forget(pending: Pending, event: OpenCodeEvent) {
  if (event.type === "form.replied" || event.type === "form.cancelled") {
    if (pending.get(event.data.id)?.sessionID === event.data.sessionID) pending.delete(event.data.id)
    return
  }
  if (event.type !== "session.deleted") return
  for (const [id, row] of pending) if (row.sessionID === event.data.sessionID) pending.delete(id)
}

function phase(self: string, row: SessionQuestion.Recent, opened: number, previous?: Phase) {
  if (previous === "idle" || previous === "settled") return previous
  if (row.owner === self || row.settled === null || row.settledBy === null) return "settled"
  // Ignore historical questions from unrelated executions, but keep tracking a question we
  // saw live if a new prompt arrived before the scan could see the first idle timestamp.
  if (!previous && row.idle !== null && row.idle >= row.settled && row.idle < opened) return "settled"
  if (!previous && row.busy !== null && row.busy > row.settled && row.owner === row.createdBy) return "settled"
  return row.idle !== null && row.idle >= Math.max(row.created, row.busy ?? 0) ? "idle" : "waiting"
}

// A new stream hydrates existing questions from form.list. Only send changes made since the
// stream opened. The creating and settling processes publish their own events through Bus.
export function changes(self: string, opened: number, pending: Pending = new Map()) {
  let seen: Map<string, Phase> | undefined
  return (rows: readonly SessionQuestion.Recent[], retain?: (settled: number) => void, now = Date.now()) => {
    const events: OpenCodeEvent[] = []
    const next = new Map<string, Phase>()
    const idle = new Set<string>()
    for (const row of rows) {
      const { form, state, location } = row
      const { id, sessionID } = form
      const previous = seen?.get(id)
      // Timestamps precede SQLite's write lock. After the first snapshot, an unseen
      // pending row or an observed transition proves the commit is new.
      const created = row.created >= opened || (seen !== undefined && state.status === "pending")
      // A question can open and close between scans. Preserve that order everywhere
      // except on the answering server, whose bus already sent the settlement.
      if (!previous && created && row.createdBy !== self && row.settledBy !== self)
        events.push({
          id: Event.ID.create(),
          created: row.created,
          location,
          metadata: { sharedQuestion: true },
          type: "form.created",
          data: { form },
        })
      if (state.status === "pending" || row.settled === null) {
        next.set(id, "pending")
        // Only the original Form.ask publishes a cancellation if its row vanishes.
        if (row.createdBy !== self) pending.set(id, { sessionID, location, pid: row.pid, owner: row.owner })
        continue
      }
      pending.delete(id)
      if ((previous === "pending" || (!previous && row.settled >= opened)) && row.settledBy !== self) {
        const event = { id: Event.ID.create(), created: row.settled, location }
        events.push(
          state.status === "answered"
            ? { ...event, type: "form.replied", data: { sessionID, id, answer: state.answer } }
            : { ...event, type: "form.cancelled", data: { sessionID, id } },
        )
      }
      const current = phase(self, row, opened, previous)
      next.set(id, current)
      if (current === "waiting") retain?.(row.settled)
      if (current !== "idle" || previous === "idle" || row.idle === null || row.idle < opened || idle.has(sessionID))
        continue
      idle.add(sessionID)
      events.push({
        id: Event.ID.create(),
        type: "session.status",
        created: row.idle,
        location,
        metadata: { sharedQuestion: true },
        data: { sessionID: SessionID.make(sessionID), status: { type: "idle" } },
      })
    }
    // A session deletion can cascade before the owner's cancellation is observed.
    // Pending rows are always included in recent(), regardless of the time window.
    for (const [id, row] of pending) {
      if (next.has(id)) continue
      pending.delete(id)
      events.push({
        id: Event.ID.create(),
        created: now,
        type: "form.cancelled",
        location: row.location,
        data: { id, sessionID: row.sessionID },
      })
    }
    seen = next
    return events
  }
}

// SQLite changes data_version only for commits from other connections. Send directly to
// the public feed: a second Bus publication would duplicate notifications and plugin hooks.
export const watch = Effect.fnUntraced(function* (
  db: Database.Interface["db"],
  publish: (event: OpenCodeEvent) => Effect.Effect<void>,
  pending: Pending,
) {
  yield* Effect.addFinalizer(() => Effect.sync(() => pending.clear()))
  const collect = changes(SessionQuestion.owner(db), yield* Clock.currentTimeMillis, pending)
  let version: number | undefined
  let since = 0
  const scan = Effect.gen(function* () {
    const current = yield* db.get<{ data_version: number }>("PRAGMA data_version")
    // A peer can exit without committing another write.
    if (!current || (version === current.data_version && Array.from(pending.values()).every(SessionQuestion.running)))
      return
    // The writer timestamps before acquiring SQLite's write lock. Overlap its busy timeout.
    const now = yield* Clock.currentTimeMillis
    let next = now - 5_000
    const rows = yield* SessionQuestion.recent(db, since)
    const events = collect(
      rows,
      (settled) => {
        next = Math.min(next, settled)
      },
      now,
    )
    for (const event of events) yield* publish(event)
    version = current.data_version
    since = next
  })
  yield* scan.pipe(
    Effect.catchCause((cause) => Effect.logWarning("Failed to refresh shared session questions", { cause })),
    Effect.repeat(Schedule.spaced("300 millis")),
  )
})
