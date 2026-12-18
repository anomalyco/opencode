import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { EventSequenceTable, EventTable } from "@opencode/core/event/sql"
import { SpaceRows } from "@opencode/core/space"
import { Event } from "@opencode/schema/event"
import { asc, inArray, sql } from "drizzle-orm"
import { Effect, Schema } from "effect"
import type { ModelSlice } from "../compose"
import type { EventBusApp } from "./app"

export const SIMPLE_AGGREGATES = ["eb-agg-0", "eb-agg-1"] as const
export type SimpleAggregate = (typeof SIMPLE_AGGREGATES)[number]

export const SIMPLE_SUB_SLOTS = ["eb-sub-0", "eb-sub-1"] as const
export type SimpleSubSlot = (typeof SIMPLE_SUB_SLOTS)[number]

export const SIMPLE_SPACE = "eb-sp-0"
export const SIMPLE_SPACE_KEYS = ["eb-k0", "eb-k1"] as const
export type SimpleSpaceKey = (typeof SIMPLE_SPACE_KEYS)[number]

export const EbDurable = Bus.durable({
  type: "eb.durable",
  durable: { version: 1, aggregate: "aggregateID" },
  schema: {
    aggregateID: Schema.String,
    tag: Schema.String,
  },
})

export const EbEphemeral = Bus.ephemeral({
  type: "eb.ephemeral",
  schema: {
    tag: Schema.String,
  },
})

export type EventBusSimpleAction =
  | { readonly op: "publishDurable"; readonly agg: SimpleAggregate; readonly tag: string }
  | { readonly op: "publishEphemeral"; readonly tag: string }
  | { readonly op: "subscribe"; readonly slot: SimpleSubSlot }
  | { readonly op: "unsubscribe"; readonly slot: SimpleSubSlot }
  | { readonly op: "spaceSet"; readonly key: SimpleSpaceKey; readonly value: string }

interface PublishedDurableRecord {
  readonly agg: SimpleAggregate
  readonly seq: number
  readonly tag: string
}

interface SpaceValueRecord {
  readonly value: string
  readonly revision: number
}

export interface EventBusSimpleState {
  nextTagNum: number
  publishedDurable: Record<string, PublishedDurableRecord>
  publishedEphemeral: string[]
  maxSeqByAgg: Record<SimpleAggregate, number>
  activeSubs: SimpleSubSlot[]
  expectedSubEvents: Record<string, string[]>
  spaceValues: Record<string, SpaceValueRecord>
  spaceMaxRev: number
}

export interface EventBusSimpleSnap {
  readonly ebEventsById: Record<string, { readonly agg: string; readonly seq: number; readonly type: string }>
  readonly ebLatestSeq: Record<SimpleAggregate, number>
  readonly ephemeralInDbCount: number
  readonly cursorViolations: string[]
  readonly subReceived: Record<string, string[]>
  readonly spaceHead: number
  readonly spaceRows: Record<string, { readonly value: string | null; readonly revision: number }>
}

interface ListenerHandle {
  readonly unsub: Bus.Unsubscribe
  readonly received: string[]
}

const busListeners = new WeakMap<Bus.Interface, Map<SimpleSubSlot, ListenerHandle>>()
const appCounters = new WeakMap<EventBusApp, { seq: number }>()

function nextEventID(app: EventBusApp, prefix: string): Event.ID {
  const existing = appCounters.get(app)
  if (existing) {
    existing.seq += 1
    return Event.ID.make(`evt_${prefix}_${existing.seq}`)
  }
  const counter = { seq: 1 }
  appCounters.set(app, counter)
  return Event.ID.make(`evt_${prefix}_${counter.seq}`)
}

function getListeners(bus: Bus.Interface): Map<SimpleSubSlot, ListenerHandle> {
  const existing = busListeners.get(bus)
  if (existing) return existing
  const map = new Map<SimpleSubSlot, ListenerHandle>()
  busListeners.set(bus, map)
  return map
}

type SimpleReply =
  | {
      readonly op: "publishDurable"
      readonly agg: SimpleAggregate
      readonly eventID: string
      readonly seq: number
      readonly tag: string
    }
  | { readonly op: "publishEphemeral"; readonly eventID: string; readonly tag: string }
  | { readonly op: "subscribe"; readonly slot: SimpleSubSlot; readonly subscribed: boolean }
  | { readonly op: "unsubscribe"; readonly slot: SimpleSubSlot; readonly unsubscribed: boolean }
  | { readonly op: "spaceSet"; readonly key: SimpleSpaceKey; readonly value: string; readonly revision: number }

export const eventBusSimpleSlice: ModelSlice<
  EventBusApp,
  EventBusSimpleAction,
  EventBusSimpleState,
  EventBusSimpleSnap,
  "simple"
> = {
  name: "event-bus",
  tier: "simple",
  deps: [],
  state: () => ({
    nextTagNum: 1,
    publishedDurable: {},
    publishedEphemeral: [],
    maxSeqByAgg: { "eb-agg-0": -1, "eb-agg-1": -1 },
    activeSubs: [],
    expectedSubEvents: {},
    spaceValues: {},
    spaceMaxRev: 0,
  }),
  choices: ({ state }) => {
    const out: Choice<EventBusSimpleAction>[] = []
    const tag = `t${state.nextTagNum}`
    for (const agg of SIMPLE_AGGREGATES) {
      out.push(choice({ op: "publishDurable", agg, tag }, 3))
    }
    out.push(choice({ op: "publishEphemeral", tag }, 2))
    for (const slot of SIMPLE_SUB_SLOTS) {
      if (state.activeSubs.includes(slot)) {
        out.push(choice({ op: "unsubscribe", slot }, 1))
      }
      if (!state.activeSubs.includes(slot)) {
        out.push(choice({ op: "subscribe", slot }, 2))
      }
    }
    for (const key of SIMPLE_SPACE_KEYS) {
      out.push(choice({ op: "spaceSet", key, value: `v${state.nextTagNum}` }, 2))
    }
    return out
  },
  act: async (app, action): Promise<SimpleReply> => {
    if (action.op === "publishDurable") {
      const id = nextEventID(app, "eb_s_dur")
      const payload = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          return yield* bus.publish(EbDurable, { aggregateID: action.agg, tag: action.tag }, { id })
        }),
      )
      return {
        op: "publishDurable",
        agg: action.agg,
        eventID: payload.id,
        seq: payload.durable.seq,
        tag: action.tag,
      }
    }
    if (action.op === "publishEphemeral") {
      const id = nextEventID(app, "eb_s_eph")
      const payload = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          return yield* bus.publish(EbEphemeral, { tag: action.tag }, { id })
        }),
      )
      return { op: "publishEphemeral", eventID: payload.id, tag: action.tag }
    }
    if (action.op === "subscribe") {
      const subscribed = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const map = getListeners(bus)
          if (map.has(action.slot)) return false
          const received: string[] = []
          const unsub = yield* bus.listen((event) =>
            Effect.sync(() => {
              if (event.type === "eb.durable" || event.type === "eb.ephemeral") {
                received.push(event.id)
              }
            }),
          )
          map.set(action.slot, { unsub, received })
          return true
        }),
      )
      return { op: "subscribe", slot: action.slot, subscribed }
    }
    if (action.op === "unsubscribe") {
      const unsubscribed = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const map = getListeners(bus)
          const handle = map.get(action.slot)
          if (!handle) return false
          yield* handle.unsub
          map.delete(action.slot)
          return true
        }),
      )
      return { op: "unsubscribe", slot: action.slot, unsubscribed }
    }
    const revision = await app.runEventBus(
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        return yield* SpaceRows.set(db, SIMPLE_SPACE, action.key, action.value)
      }),
    )
    return { op: "spaceSet", key: action.key, value: action.value, revision }
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as SimpleReply
    state.nextTagNum += 1
    if (r.op === "publishDurable") {
      assert(r.seq >= 0, "event-bus.seq-non-negative", JSON.stringify({ agg: r.agg, seq: r.seq }))
      state.publishedDurable[r.eventID] = { agg: r.agg, seq: r.seq, tag: r.tag }
      if (r.seq > state.maxSeqByAgg[r.agg]) {
        state.maxSeqByAgg[r.agg] = r.seq
      }
      for (const slot of state.activeSubs) {
        const list = state.expectedSubEvents[slot] ?? []
        list.push(r.eventID)
        state.expectedSubEvents[slot] = list
      }
      emit("publish-durable", { agg: r.agg, seq: r.seq })
      return
    }
    if (r.op === "publishEphemeral") {
      state.publishedEphemeral.push(r.eventID)
      for (const slot of state.activeSubs) {
        const list = state.expectedSubEvents[slot] ?? []
        list.push(r.eventID)
        state.expectedSubEvents[slot] = list
      }
      emit("publish-ephemeral", { eventID: r.eventID })
      return
    }
    if (r.op === "subscribe") {
      if (r.subscribed && !state.activeSubs.includes(r.slot)) {
        state.activeSubs.push(r.slot)
        state.expectedSubEvents[r.slot] = []
      }
      emit("subscribe", { slot: r.slot })
      return
    }
    if (r.op === "unsubscribe") {
      state.activeSubs = state.activeSubs.filter((s) => s !== r.slot)
      delete state.expectedSubEvents[r.slot]
      emit("unsubscribe", { slot: r.slot })
      return
    }
    assert(r.revision > 0, "event-bus.space-rev-positive", JSON.stringify({ key: r.key, revision: r.revision }))
    const prev = state.spaceValues[r.key]
    if (!prev || r.revision > prev.revision) {
      state.spaceValues[r.key] = { value: r.value, revision: r.revision }
    }
    if (r.revision > state.spaceMaxRev) {
      state.spaceMaxRev = r.revision
    }
    emit("space-set", { key: r.key, revision: r.revision })
  },
  observe: (app) =>
    app.runEventBus(
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const bus = yield* Bus.Service
        const ebRows = yield* db
          .select({
            id: EventTable.id,
            agg: EventTable.aggregate_id,
            seq: EventTable.seq,
            type: EventTable.type,
          })
          .from(EventTable)
          .where(inArray(EventTable.aggregate_id, [...SIMPLE_AGGREGATES]))
          .orderBy(asc(EventTable.aggregate_id), asc(EventTable.seq))
          .all()
          .pipe(Effect.orDie)

        const ebEventsById: Record<string, { readonly agg: string; readonly seq: number; readonly type: string }> = {}
        for (const row of ebRows) {
          ebEventsById[row.id] = { agg: row.agg, seq: row.seq, type: row.type }
        }

        const seq0 = yield* Bus.latestSequence(db, "eb-agg-0")
        const seq1 = yield* Bus.latestSequence(db, "eb-agg-1")

        const ephCountRow = yield* db
          .get<{
            count: number
          }>(sql`SELECT count(*) AS count FROM ${EventTable} WHERE ${EventTable.type} LIKE 'eb.ephemeral%' OR ${EventTable.id} LIKE 'evt_eb_s_eph_%'`)
          .pipe(Effect.orDie)

        const aggStats = yield* db
          .all<{
            aggregate_id: string
            max_seq: number
            row_count: number
            distinct_seqs: number
            cursor_seq: number | null
          }>(
            sql`
              SELECT
                e.aggregate_id AS aggregate_id,
                max(e.seq) AS max_seq,
                count(*) AS row_count,
                count(DISTINCT e.seq) AS distinct_seqs,
                s.seq AS cursor_seq
              FROM ${EventTable} e
              LEFT JOIN ${EventSequenceTable} s ON s.aggregate_id = e.aggregate_id
              GROUP BY e.aggregate_id
            `,
          )
          .pipe(Effect.orDie)

        const cursorViolations: string[] = []
        for (const stat of aggStats) {
          if (stat.row_count !== stat.distinct_seqs) {
            cursorViolations.push(`duplicate seqs in ${stat.aggregate_id}`)
          }
          if (stat.cursor_seq === null || stat.cursor_seq < stat.max_seq) {
            cursorViolations.push(
              `cursor behind max seq in ${stat.aggregate_id}: cursor=${String(stat.cursor_seq)} max=${stat.max_seq}`,
            )
          }
        }

        const listeners = getListeners(bus)
        const subReceived: Record<string, string[]> = {}
        for (const slot of SIMPLE_SUB_SLOTS) {
          const handle = listeners.get(slot)
          if (handle) {
            subReceived[slot] = [...handle.received]
          }
        }

        const spaceHead = yield* SpaceRows.head(db, SIMPLE_SPACE)
        const spaceRead = yield* SpaceRows.read(db, SIMPLE_SPACE, { type: "snapshot", since: 0 }, 100)
        const spaceRows: Record<string, { readonly value: string | null; readonly revision: number }> = {}
        for (const row of spaceRead.rows) {
          spaceRows[row.key] = { value: row.value, revision: row.revision }
        }

        return {
          ebEventsById,
          ebLatestSeq: { "eb-agg-0": seq0, "eb-agg-1": seq1 },
          ephemeralInDbCount: ephCountRow?.count ?? 0,
          cursorViolations,
          subReceived,
          spaceHead,
          spaceRows,
        }
      }),
    ),
  check: ({ state, snap }) => {
    assert(
      snap.cursorViolations.length === 0,
      "event-bus.global-cursor-ge-max-seq",
      JSON.stringify({ violations: snap.cursorViolations }),
    )
    assert(
      snap.ephemeralInDbCount === 0,
      "event-bus.ephemeral-not-persisted",
      JSON.stringify({ count: snap.ephemeralInDbCount }),
    )
    for (const [id, expected] of Object.entries(state.publishedDurable)) {
      const stored = snap.ebEventsById[id]
      assert(stored !== undefined, "event-bus.durable-persisted", JSON.stringify({ id, expected }))
      if (!stored) continue
      assert(stored.agg === expected.agg, "event-bus.durable-agg-matches", JSON.stringify({ id, expected, stored }))
      assert(stored.seq === expected.seq, "event-bus.durable-seq-matches", JSON.stringify({ id, expected, stored }))
    }
    for (const agg of SIMPLE_AGGREGATES) {
      assert(
        snap.ebLatestSeq[agg] >= state.maxSeqByAgg[agg],
        "event-bus.agg-seq-never-regresses",
        JSON.stringify({ agg, observed: snap.ebLatestSeq[agg], expectedMin: state.maxSeqByAgg[agg] }),
      )
    }
    for (const slot of state.activeSubs) {
      const received = snap.subReceived[slot]
      assert(received !== undefined, "event-bus.active-sub-present", JSON.stringify({ slot }))
      if (!received) continue
      const expected = state.expectedSubEvents[slot] ?? []
      for (const eventID of expected) {
        assert(
          received.includes(eventID),
          "event-bus.live-subscriber-delivery",
          JSON.stringify({ slot, eventID, received }),
        )
      }
    }
    assert(
      snap.spaceHead >= state.spaceMaxRev,
      "event-bus.space-revision-monotonic",
      JSON.stringify({ observed: snap.spaceHead, expectedMin: state.spaceMaxRev }),
    )
    for (const [key, expected] of Object.entries(state.spaceValues)) {
      const row = snap.spaceRows[key]
      assert(row !== undefined, "event-bus.space-row-present", JSON.stringify({ key, expected }))
      if (!row) continue
      assert(row.value === expected.value, "event-bus.space-value-matches", JSON.stringify({ key, expected, row }))
      assert(
        row.revision >= expected.revision,
        "event-bus.space-row-rev-monotonic",
        JSON.stringify({ key, expected, row }),
      )
    }
  },
  onRestart: (state) => {
    state.activeSubs = []
    state.expectedSubEvents = {}
  },
}
