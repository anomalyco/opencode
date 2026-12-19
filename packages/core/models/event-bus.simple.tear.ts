import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EventSequenceTable, EventTable } from "@opencode/core/event/sql"
import { SpaceRows } from "@opencode/core/space"
import { Event } from "@opencode/schema/event"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { inArray, sql } from "drizzle-orm"
import { Effect, Layer, Schema } from "effect"
import { baseReplacements, openCoreApp, type CoreApp } from "./harness"

export type EventBusServices = Database.Service | Bus.Service

export const EB_AGGS = ["eb-agg-0", "eb-agg-1"] as const
export const EB_SPACE = "eb-sp-0"
export const EB_KEYS = ["eb-k0", "eb-k1"] as const

export const EbDurable = Bus.durable({
  type: "eb.durable",
  durable: { version: 1, aggregate: "aggregateID" },
  schema: { aggregateID: Schema.String, tag: Schema.String },
})

export const EbEphemeral = Bus.ephemeral({
  type: "eb.ephemeral",
  schema: { tag: Schema.String },
})

export type EventBusAction =
  | { readonly op: "eb:publish"; readonly agg: (typeof EB_AGGS)[number] }
  | { readonly op: "eb:ephemeral" }
  | { readonly op: "eb:listen"; readonly on: boolean }
  | { readonly op: "eb:spaceSet"; readonly key: (typeof EB_KEYS)[number] }
  | { readonly op: "core:restart" }

const EB_OPS = new Set(["eb:publish", "eb:ephemeral", "eb:listen", "eb:spaceSet", "core:restart"])
export function isEventBusAction(action: { readonly op: string }): action is EventBusAction {
  return EB_OPS.has(action.op)
}

export interface EventBusState {
  ebDurable: Record<string, { readonly agg: string; readonly seq: number }>
  ebMaxSeq: Record<string, number>
  ebSpaceMaxRev: number
  ebListening: boolean
  ebSeq: number
  ebGen: number
}

export interface EventBusSnap {
  readonly gen: number
  readonly ebEvents: Record<string, { readonly agg: string; readonly seq: number }>
  readonly ebLatest: Record<string, number>
  readonly ebEphInDb: number
  readonly ebSeqViolations: string[]
  readonly ebSpaceHead: number
  readonly ebSubActive: boolean
}

const listeners = new WeakMap<Bus.Interface, Bus.Unsubscribe>()

export function eventBusState(): EventBusState {
  return {
    ebDurable: {},
    ebMaxSeq: { "eb-agg-0": -1, "eb-agg-1": -1 },
    ebSpaceMaxRev: 0,
    ebListening: false,
    ebSeq: 0,
    ebGen: 1,
  }
}

export async function eventBusAct(app: CoreApp<EventBusServices>, action: EventBusAction): Promise<unknown> {
  if (action.op === "core:restart") {
    await app.restart()
    return { op: "core:restart", gen: app.generation }
  }
  if (action.op === "eb:publish") {
    const id = Event.ID.make(app.nextId("evt_eb_d"))
    const p = await app.run(
      Effect.gen(function* () {
        const bus = yield* Bus.Service
        return yield* bus.publish(EbDurable, { aggregateID: action.agg, tag: id }, { id })
      }),
    )
    return { op: "eb:publish", agg: action.agg, id: p.id, seq: p.durable.seq }
  }
  if (action.op === "eb:ephemeral") {
    const id = Event.ID.make(app.nextId("evt_eb_e"))
    await app.run(
      Effect.gen(function* () {
        const bus = yield* Bus.Service
        yield* bus.publish(EbEphemeral, { tag: id }, { id })
      }),
    )
    return { op: "eb:ephemeral", id }
  }
  if (action.op === "eb:listen") {
    await app.run(
      Effect.gen(function* () {
        const bus = yield* Bus.Service
        const existing = listeners.get(bus)
        if (action.on && !existing) {
          const unsub = yield* bus.listen(() => Effect.void)
          listeners.set(bus, unsub)
        }
        if (!action.on && existing) {
          listeners.delete(bus)
          yield* existing
        }
      }),
    )
    return { op: "eb:listen", on: action.on }
  }
  const value = app.nextId("v")
  const rev = await app.run(
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      return yield* SpaceRows.set(db, EB_SPACE, action.key, value)
    }),
  )
  return { op: "eb:spaceSet", key: action.key, rev }
}

export async function eventBusObserve(app: CoreApp<EventBusServices>): Promise<EventBusSnap> {
  return app.run(
    Effect.gen(function* () {
      const { db } = yield* Database.Service
      const bus = yield* Bus.Service
      const rows = yield* db
        .select({ id: EventTable.id, agg: EventTable.aggregate_id, seq: EventTable.seq })
        .from(EventTable)
        .where(inArray(EventTable.aggregate_id, [...EB_AGGS]))
        .all()
        .pipe(Effect.orDie)
      const ebEvents: Record<string, { readonly agg: string; readonly seq: number }> = {}
      for (const r of rows) ebEvents[r.id] = { agg: r.agg, seq: r.seq }
      const eph = yield* db
        .get<{
          count: number
        }>(sql`SELECT count(*) AS count FROM ${EventTable} WHERE ${EventTable.type} LIKE 'eb.ephemeral%'`)
        .pipe(Effect.orDie)
      const stats = yield* db
        .all<{ agg: string; max_seq: number; cnt: number; dist: number; cur: number | null }>(
          sql`
          SELECT e.aggregate_id AS agg, max(e.seq) AS max_seq, count(*) AS cnt, count(DISTINCT e.seq) AS dist, s.seq AS cur
          FROM ${EventTable} e LEFT JOIN ${EventSequenceTable} s ON s.aggregate_id = e.aggregate_id
          GROUP BY e.aggregate_id
        `,
        )
        .pipe(Effect.orDie)
      const ebSeqViolations: string[] = []
      for (const s of stats) {
        if (s.cnt !== s.dist) ebSeqViolations.push(`dup seq in ${s.agg}`)
        if (s.cur === null || s.cur < s.max_seq) ebSeqViolations.push(`cursor behind in ${s.agg}`)
      }
      return {
        gen: app.generation,
        ebEvents,
        ebLatest: {
          "eb-agg-0": yield* Bus.latestSequence(db, "eb-agg-0"),
          "eb-agg-1": yield* Bus.latestSequence(db, "eb-agg-1"),
        },
        ebEphInDb: eph?.count ?? 0,
        ebSeqViolations,
        ebSpaceHead: yield* SpaceRows.head(db, EB_SPACE),
        ebSubActive: listeners.has(bus),
      }
    }),
  )
}

export const eventBusHost = host<CoreApp<EventBusServices>, EventBusAction, unknown, EventBusSnap>({
  open: (_ctx: HostCtx) =>
    openCoreApp({
      prefix: "event-bus",
      buildLayer: (ctx) =>
        AppNodeBuilder.build(
          LayerNode.group([Database.node, Bus.node]),
          baseReplacements(ctx),
        ) as Layer.Layer<EventBusServices>,
    }),
  close: (app) => app.close(),
  act: (app, action) => eventBusAct(app, action),
  observe: (app) => eventBusObserve(app),
})

export function eventBusChoices(state: EventBusState, snap: EventBusSnap, step: number): Choice<EventBusAction>[] {
  const out: Choice<EventBusAction>[] = [
    choice({ op: "eb:publish", agg: "eb-agg-0" }, 2),
    choice({ op: "eb:publish", agg: "eb-agg-1" }, 2),
    choice({ op: "eb:ephemeral" }, 1),
    choice({ op: "eb:listen", on: !snap.ebSubActive }, 1),
    choice({ op: "eb:spaceSet", key: state.ebSeq % 2 === 0 ? "eb-k0" : "eb-k1" }, 1),
  ]
  if (step > 0) out.push(choice({ op: "core:restart" }, 1))
  return out
}

export function eventBusReply(state: EventBusState, raw: unknown) {
  const r = raw as {
    readonly op: string
    readonly agg?: string
    readonly id?: string
    readonly seq?: number
    readonly rev?: number
    readonly gen?: number
    readonly on?: boolean
  }
  state.ebSeq += 1
  if (r.op === "core:restart" && r.gen !== undefined) {
    state.ebGen = r.gen
    state.ebListening = false
    return
  }
  if (r.op === "eb:publish" && r.id && r.agg && r.seq !== undefined) {
    assert(r.seq >= 0, "eb.seq-non-negative", JSON.stringify(r))
    state.ebDurable[r.id] = { agg: r.agg, seq: r.seq }
    if (r.seq > (state.ebMaxSeq[r.agg] ?? -1)) state.ebMaxSeq[r.agg] = r.seq
    return
  }
  if (r.op === "eb:listen" && r.on !== undefined) {
    state.ebListening = r.on
    return
  }
  if (r.op === "eb:spaceSet" && r.rev !== undefined) {
    if (r.rev > state.ebSpaceMaxRev) state.ebSpaceMaxRev = r.rev
  }
}

export function eventBusCheck(state: EventBusState, snap: EventBusSnap) {
  assert(snap.ebSeqViolations.length === 0, "eb.seq-unique-and-cursor-ahead", JSON.stringify(snap.ebSeqViolations))
  assert(snap.ebEphInDb === 0, "eb.ephemeral-not-persisted", `count=${snap.ebEphInDb}`)
  for (const [id, exp] of Object.entries(state.ebDurable)) {
    const got = snap.ebEvents[id]
    assert(
      got !== undefined && got.agg === exp.agg && got.seq === exp.seq,
      "eb.durable-persisted",
      JSON.stringify({ id, exp, got }),
    )
  }
  for (const agg of EB_AGGS) {
    assert(
      snap.ebLatest[agg] >= state.ebMaxSeq[agg],
      "eb.seq-monotonic",
      JSON.stringify({ agg, got: snap.ebLatest[agg], min: state.ebMaxSeq[agg] }),
    )
  }
  assert(
    snap.ebSpaceHead >= state.ebSpaceMaxRev,
    "eb.space-rev-monotonic",
    JSON.stringify({ got: snap.ebSpaceHead, min: state.ebSpaceMaxRev }),
  )
}

export default test({
  id: "event-bus-simple",
  maxSteps: 16,
  hosts: { app: eventBusHost },
  state: eventBusState,
  choices: (w) => eventBusChoices(w.state, w.snapshots.app, w.step),
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, _sent, r) => eventBusReply(w.state, r),
  check: (w) => eventBusCheck(w.state, w.snapshots.app),
})
