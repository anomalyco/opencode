import { createHash } from "node:crypto"
import { access } from "node:fs/promises"
import { assert, choice, type Choice } from "@anomaly/tear/mbt"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { EventSequenceTable, EventTable } from "@opencode/core/event/sql"
import { SpaceRows } from "@opencode/core/space"
import { SpaceTable } from "@opencode/core/space/sql"
import { Event } from "@opencode/schema/event"
import { Project } from "@opencode/schema/project"
import { AbsolutePath } from "@opencode/schema/schema"
import { Worktree } from "@opencode/schema/worktree"
import { and, asc, eq, inArray, isNull, sql } from "drizzle-orm"
import { Cause, Data, Effect, Exit, Scope, Stream } from "effect"
import type { ModelSlice } from "../compose"
import type { EventBusApp } from "./app"
import { EbDurable, EbEphemeral } from "./simple"

const MANIFEST_AGGREGATES = ["eb-agg-0", "eb-agg-1"] as const
type ManifestAggregate = (typeof MANIFEST_AGGREGATES)[number]
const REPLAY_AGGREGATE = "eb-replay-0"
const CUSTOM_AGGREGATE = "eb-custom-0"
const ALL_EB_AGGREGATES = [...MANIFEST_AGGREGATES, REPLAY_AGGREGATE, CUSTOM_AGGREGATE] as const
type EbAggregate = (typeof ALL_EB_AGGREGATES)[number]

const SUB_SLOTS = ["eb-sub-0", "eb-sub-1"] as const
type SubSlot = (typeof SUB_SLOTS)[number]

const SPACES = ["eb-sp-0", "eb-sp-1"] as const
type EbSpace = (typeof SPACES)[number]
const PROJ_SPACE = "eb-proj"
const SPACE_KEYS = ["eb-k0", "eb-k1", "eb-k2"] as const
type EbSpaceKey = (typeof SPACE_KEYS)[number]

const BLOB_SLOTS = ["eb-b0", "eb-b1", "eb-b2"] as const
type BlobSlot = (typeof BLOB_SLOTS)[number]
const BLOB_PAYLOAD_KEYS = ["p0", "p1", "p2"] as const
type BlobPayloadKey = (typeof BLOB_PAYLOAD_KEYS)[number]

// Valid 24-byte PNG signature + IHDR so Media.detectMediaType identifies image/png.
const PNG_BYTES = Uint8Array.of(
  0x89,
  0x50,
  0x4e,
  0x47,
  0x0d,
  0x0a,
  0x1a,
  0x0a,
  0,
  0,
  0,
  13,
  0x49,
  0x48,
  0x44,
  0x52,
  0,
  0,
  0,
  3,
  0,
  0,
  0,
  2,
)
const TEXT_A_BYTES = new TextEncoder().encode("eb-blob-payload-alpha-0123456789")
const TEXT_B_BYTES = new TextEncoder().encode("eb-blob-payload-beta-9876543210")

const BLOB_PAYLOADS: Record<
  BlobPayloadKey,
  {
    readonly bytes: Uint8Array
    readonly hash: string
    readonly expectedMime: string
    readonly expectedType: "image" | "file"
  }
> = {
  p0: {
    bytes: PNG_BYTES,
    hash: createHash("sha256").update(PNG_BYTES).digest("hex"),
    expectedMime: "image/png",
    expectedType: "image",
  },
  p1: {
    bytes: TEXT_A_BYTES,
    hash: createHash("sha256").update(TEXT_A_BYTES).digest("hex"),
    expectedMime: "text/plain",
    expectedType: "file",
  },
  p2: {
    bytes: TEXT_B_BYTES,
    hash: createHash("sha256").update(TEXT_B_BYTES).digest("hex"),
    expectedMime: "text/plain",
    expectedType: "file",
  },
}

class CommitRejected extends Data.TaggedError("EventBusModel.CommitRejected")<{ readonly reason: string }> {}

function resolvedData(agg: string, tag: string) {
  return {
    projectID: Project.ID.make(agg),
    directory: AbsolutePath.make(`/eb/${agg}/${tag}`),
    previous: Project.ID.make(`eb-prev-${tag}`),
  }
}

export type EventBusDetailedAction =
  | { readonly op: "publishDurable"; readonly agg: ManifestAggregate; readonly tag: string }
  | { readonly op: "publishCustomDurable"; readonly tag: string }
  | { readonly op: "publishEphemeral"; readonly tag: string }
  | { readonly op: "publishDuplicateId"; readonly existingID: string; readonly agg: ManifestAggregate }
  | {
      readonly op: "publishWithCommit"
      readonly agg: ManifestAggregate
      readonly tag: string
      readonly outcome: "succeed" | "fail"
    }
  | { readonly op: "publishEphemeralWithCommit"; readonly tag: string }
  | {
      readonly op: "publishAll"
      readonly agg: ManifestAggregate
      readonly tag: string
      readonly mode: "succeed" | "failSecond" | "crossAggregate"
    }
  | { readonly op: "reserveSeq"; readonly agg: ManifestAggregate; readonly delta: number }
  | { readonly op: "readLog"; readonly agg: EbAggregate; readonly after: number | null }
  | {
      readonly op: "replayEvent"
      readonly mode: "idempotent" | "divergent" | "gap" | "next"
      readonly existingID?: string
      readonly tag: string
    }
  | { readonly op: "subscribeListener"; readonly slot: SubSlot; readonly failing: boolean }
  | { readonly op: "unsubscribeListener"; readonly slot: SubSlot }
  | { readonly op: "subscribeTyped" }
  | { readonly op: "unsubscribeTyped" }
  | { readonly op: "spaceSet"; readonly space: EbSpace; readonly key: EbSpaceKey; readonly value: string }
  | { readonly op: "spaceRemove"; readonly space: EbSpace; readonly key: EbSpaceKey }
  | { readonly op: "spaceWriteBatch"; readonly tag: string }
  | { readonly op: "spacePurge"; readonly space: EbSpace; readonly limit: number }
  | {
      readonly op: "spaceRead"
      readonly space: EbSpace
      readonly mode: "deltaSnapshot" | "deltaOnly" | "snapshot"
      readonly since: number
    }
  | { readonly op: "spaceResetEpoch" }
  | { readonly op: "blobWrite"; readonly slot: BlobSlot; readonly payload: BlobPayloadKey; readonly name: string }
  | { readonly op: "blobUpdate"; readonly slot: BlobSlot; readonly name: string; readonly tag: string }
  | { readonly op: "blobReadRange"; readonly slot: BlobSlot }
  | { readonly op: "blobRemove"; readonly slot: BlobSlot }
  | { readonly op: "blobStageRelease" }

interface DurableRecord {
  readonly agg: EbAggregate
  readonly seq: number
  readonly created: number
  readonly type: string
  readonly tag: string
  readonly manifest: boolean
}

interface SpaceEntryState {
  readonly value: string | null
  readonly revision: number
}

interface BlobSlotState {
  readonly payload: BlobPayloadKey
  readonly hash: string
  readonly name: string
  readonly tag: string | null
}

export interface EventBusDetailedState {
  nextNum: number
  publishedDurable: Record<string, DurableRecord>
  publishedEphemeral: string[]
  maxSeqByAgg: Record<EbAggregate, number>
  committedProjections: Record<string, string>
  rolledBackProjections: string[]
  rolledBackEventIds: string[]
  activeListeners: Record<string, { readonly failing: boolean }>
  typedSubActive: boolean
  spaceEntries: Record<EbSpace, Record<string, SpaceEntryState>>
  spaceMaxHead: Record<EbSpace, number>
  spaceMinFloor: Record<EbSpace, number>
  epochOrdinal: number
  blobs: Record<string, BlobSlotState>
}

export interface EventBusDetailedSnap {
  readonly ebEventsById: Record<string, { readonly agg: string; readonly seq: number; readonly type: string }>
  readonly ebLatestSeq: Record<EbAggregate, number>
  readonly ephemeralInDbCount: number
  readonly cursorViolations: string[]
  readonly projRows: Record<string, string>
  readonly listenerReceived: Record<string, string[]>
  readonly typedReceived: string[] | null
  readonly spaceHeads: Record<EbSpace, number>
  readonly spaceFloors: Record<EbSpace, number>
  readonly spaceTombstoneCounts: Record<EbSpace, number>
  readonly spaceRows: Record<EbSpace, Record<string, { readonly value: string | null; readonly revision: number }>>
  readonly epochOrdinal: number
  readonly blobSnap: Record<
    string,
    {
      readonly existsInDb: boolean
      readonly fileExists: boolean
      readonly name: string | null
      readonly mime: string | null
      readonly bytes: number | null
      readonly tag: string | null
    }
  >
}

interface ListenerHandle {
  readonly unsub: Bus.Unsubscribe
  readonly received: string[]
  readonly failing: boolean
}

interface TypedSubHandle {
  readonly scope: Scope.Closeable
  readonly received: string[]
}

const busListeners = new WeakMap<Bus.Interface, Map<SubSlot, ListenerHandle>>()
const busTypedSub = new WeakMap<Bus.Interface, TypedSubHandle>()
const appCounters = new WeakMap<EventBusApp, { seq: number }>()
const appEpochOrdinals = new WeakMap<EventBusApp, Map<string, number>>()
const appBlobIds = new WeakMap<
  EventBusApp,
  Map<BlobSlot, { readonly id: BlobStore.ID; readonly hash: BlobStore.Hash }>
>()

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

function epochToOrdinal(app: EventBusApp, rawEpoch: string): number {
  let map = appEpochOrdinals.get(app)
  if (!map) {
    map = new Map<string, number>()
    appEpochOrdinals.set(app, map)
  }
  const existing = map.get(rawEpoch)
  if (existing !== undefined) return existing
  const next = map.size + 1
  map.set(rawEpoch, next)
  return next
}

function getBlobIdMap(app: EventBusApp) {
  let map = appBlobIds.get(app)
  if (!map) {
    map = new Map<BlobSlot, { readonly id: BlobStore.ID; readonly hash: BlobStore.Hash }>()
    appBlobIds.set(app, map)
  }
  return map
}

function getListeners(bus: Bus.Interface): Map<SubSlot, ListenerHandle> {
  const existing = busListeners.get(bus)
  if (existing) return existing
  const map = new Map<SubSlot, ListenerHandle>()
  busListeners.set(bus, map)
  return map
}

function fileExists(filePath: string): Promise<boolean> {
  return access(filePath).then(
    () => true,
    () => false,
  )
}

function isInvalidDurableDefect(exit: Exit.Exit<unknown, unknown>): boolean {
  if (Exit.isSuccess(exit)) return false
  return Cause.hasDies(exit.cause) && Cause.squash(exit.cause) instanceof Bus.InvalidDurableEventError
}

function isTypedError<T>(exit: Exit.Exit<unknown, unknown>, ctor: new (...args: never[]) => T): boolean {
  if (Exit.isSuccess(exit)) return false
  return Cause.hasFails(exit.cause) && Cause.squash(exit.cause) instanceof ctor
}

type DetailedReply =
  | {
      readonly op: "publishDurable"
      readonly agg: ManifestAggregate
      readonly eventID: string
      readonly seq: number
      readonly created: number
      readonly tag: string
      readonly healthySubMissed: boolean
    }
  | {
      readonly op: "publishCustomDurable"
      readonly eventID: string
      readonly seq: number
      readonly created: number
      readonly tag: string
    }
  | { readonly op: "publishEphemeral"; readonly eventID: string; readonly tag: string }
  | { readonly op: "publishDuplicateId"; readonly rejectedWithInvalidDurable: boolean }
  | {
      readonly op: "publishWithCommit"
      readonly outcome: "succeed" | "fail"
      readonly agg: ManifestAggregate
      readonly eventID: string
      readonly projKey: string
      readonly seq: number | null
      readonly created: number | null
      readonly tag: string
      readonly failedWithCommitRejected: boolean
    }
  | { readonly op: "publishEphemeralWithCommit"; readonly rejectedWithInvalidDurable: boolean }
  | {
      readonly op: "publishAll"
      readonly mode: "succeed" | "failSecond" | "crossAggregate"
      readonly agg: ManifestAggregate
      readonly tag: string
      readonly events: ReadonlyArray<{ readonly eventID: string; readonly seq: number; readonly created: number }>
      readonly attemptedIds: readonly [string, string]
      readonly projKey: string
      readonly failedWithCommitRejected: boolean
      readonly rejectedWithInvalidDurable: boolean
    }
  | {
      readonly op: "reserveSeq"
      readonly agg: ManifestAggregate
      readonly targetSeq: number
      readonly observedSeq: number
    }
  | {
      readonly op: "readLog"
      readonly agg: EbAggregate
      readonly after: number | null
      readonly eventSeqs: number[]
      readonly syncedCount: number
      readonly syncedSeq: number | null
      readonly latestBeforeOrAfter: number
    }
  | {
      readonly op: "replayEvent"
      readonly mode: "idempotent" | "divergent" | "gap" | "next"
      readonly ok: boolean
      readonly rejectedWithInvalidDurable: boolean
      readonly eventID?: string
      readonly seq?: number
      readonly created?: number
      readonly tag: string
    }
  | {
      readonly op: "subscribeListener"
      readonly slot: SubSlot
      readonly failing: boolean
      readonly subscribed: boolean
    }
  | { readonly op: "unsubscribeListener"; readonly slot: SubSlot }
  | { readonly op: "subscribeTyped"; readonly subscribed: boolean }
  | { readonly op: "unsubscribeTyped" }
  | {
      readonly op: "spaceSet"
      readonly space: EbSpace
      readonly key: EbSpaceKey
      readonly value: string
      readonly revision: number
    }
  | { readonly op: "spaceRemove"; readonly space: EbSpace; readonly key: EbSpaceKey; readonly revision: number | null }
  | {
      readonly op: "spaceWriteBatch"
      readonly written: ReadonlyArray<{
        readonly space: EbSpace
        readonly key: EbSpaceKey
        readonly value: string | null
        readonly revision: number
      }>
      readonly heads: ReadonlyArray<{ readonly space: EbSpace; readonly revision: number }>
    }
  | {
      readonly op: "spacePurge"
      readonly space: EbSpace
      readonly headBefore: number
      readonly headAfter: number
      readonly floorBefore: number
      readonly floorAfter: number
    }
  | {
      readonly op: "spaceRead"
      readonly space: EbSpace
      readonly mode: "deltaSnapshot" | "deltaOnly" | "snapshot"
      readonly since: number
      readonly head: number
      readonly floor: number
      readonly continued: boolean
      readonly rowRevs: number[]
      readonly hasTombstones: boolean
    }
  | { readonly op: "spaceResetEpoch"; readonly newOrdinal: number }
  | {
      readonly op: "blobWrite"
      readonly slot: BlobSlot
      readonly payload: BlobPayloadKey
      readonly name: string
      readonly mime: string
      readonly type: string
      readonly bytes: number
      readonly fileOnDisk: boolean
    }
  | {
      readonly op: "blobUpdate"
      readonly slot: BlobSlot
      readonly name: string
      readonly tag: string
      readonly notFound: boolean
      readonly updatedName: string | null
      readonly updatedTag: string | null
    }
  | {
      readonly op: "blobReadRange"
      readonly slot: BlobSlot
      readonly notFound: boolean
      readonly sliceMatches: boolean
    }
  | {
      readonly op: "blobRemove"
      readonly slot: BlobSlot
      readonly notFound: boolean
      readonly getAfterNotFound: boolean
    }
  | { readonly op: "blobStageRelease"; readonly stagedExists: boolean }

export const eventBusDetailedSlice: ModelSlice<
  EventBusApp,
  EventBusDetailedAction,
  EventBusDetailedState,
  EventBusDetailedSnap,
  "detailed"
> = {
  name: "event-bus-detailed",
  tier: "detailed",
  deps: [],
  state: () => ({
    nextNum: 1,
    publishedDurable: {},
    publishedEphemeral: [],
    maxSeqByAgg: {
      "eb-agg-0": -1,
      "eb-agg-1": -1,
      "eb-replay-0": -1,
      "eb-custom-0": -1,
    },
    committedProjections: {},
    rolledBackProjections: [],
    rolledBackEventIds: [],
    activeListeners: {},
    typedSubActive: false,
    spaceEntries: { "eb-sp-0": {}, "eb-sp-1": {} },
    spaceMaxHead: { "eb-sp-0": 0, "eb-sp-1": 0 },
    spaceMinFloor: { "eb-sp-0": 0, "eb-sp-1": 0 },
    epochOrdinal: 0,
    blobs: {},
  }),
  choices: ({ app, state }) => {
    const out: Choice<EventBusDetailedAction>[] = []
    const tag = `d${state.nextNum}`

    for (const agg of MANIFEST_AGGREGATES) {
      out.push(choice({ op: "publishDurable", agg, tag }, 3))
      out.push(choice({ op: "publishWithCommit", agg, tag, outcome: "succeed" }, 2))
      out.push(choice({ op: "publishWithCommit", agg, tag, outcome: "fail" }, 2))
      out.push(choice({ op: "publishAll", agg, tag, mode: "succeed" }, 2))
      out.push(choice({ op: "publishAll", agg, tag, mode: "failSecond" }, 1))
      out.push(choice({ op: "reserveSeq", agg, delta: 2 }, 1))
      out.push(choice({ op: "reserveSeq", agg, delta: 0 }, 1))
    }
    out.push(choice({ op: "publishAll", agg: "eb-agg-0", tag, mode: "crossAggregate" }, 1))
    out.push(choice({ op: "publishCustomDurable", tag }, 1))
    out.push(choice({ op: "publishEphemeral", tag }, 2))
    out.push(choice({ op: "publishEphemeralWithCommit", tag }, 1))

    const manifestIds = Object.entries(state.publishedDurable).filter(([, r]) => r.manifest)
    if (manifestIds.length > 0) {
      const [firstId, firstRec] = manifestIds[0]!
      const targetAgg: ManifestAggregate = firstRec.agg === "eb-agg-1" ? "eb-agg-1" : "eb-agg-0"
      out.push(choice({ op: "publishDuplicateId", existingID: firstId, agg: targetAgg }, 2))
      out.push(choice({ op: "replayEvent", mode: "idempotent", existingID: firstId, tag }, 2))
      out.push(choice({ op: "replayEvent", mode: "divergent", existingID: firstId, tag }, 1))
    }
    out.push(choice({ op: "replayEvent", mode: "next", tag }, 2))
    out.push(choice({ op: "replayEvent", mode: "gap", tag }, 1))

    for (const agg of ALL_EB_AGGREGATES) {
      out.push(choice({ op: "readLog", agg, after: null }, 1))
      if (state.maxSeqByAgg[agg] >= 0) {
        out.push(choice({ op: "readLog", agg, after: Math.max(0, state.maxSeqByAgg[agg] - 1) }, 1))
      }
    }

    for (const slot of SUB_SLOTS) {
      if (state.activeListeners[slot]) {
        out.push(choice({ op: "unsubscribeListener", slot }, 1))
      } else {
        out.push(choice({ op: "subscribeListener", slot, failing: slot === "eb-sub-1" }, 2))
      }
    }
    if (state.typedSubActive) {
      out.push(choice({ op: "unsubscribeTyped" }, 1))
    } else {
      out.push(choice({ op: "subscribeTyped" }, 2))
    }

    for (const space of SPACES) {
      for (const key of SPACE_KEYS) {
        out.push(choice({ op: "spaceSet", space, key, value: `v${state.nextNum}` }, 2))
        out.push(choice({ op: "spaceRemove", space, key }, 2))
      }
      out.push(choice({ op: "spacePurge", space, limit: 1 }, 2))
      const head = state.spaceMaxHead[space]
      out.push(choice({ op: "spaceRead", space, mode: "deltaSnapshot", since: 0 }, 1))
      if (head > 0) {
        out.push(choice({ op: "spaceRead", space, mode: "deltaOnly", since: Math.max(0, head - 1) }, 1))
        out.push(choice({ op: "spaceRead", space, mode: "snapshot", since: 0 }, 1))
      }
    }
    out.push(choice({ op: "spaceWriteBatch", tag }, 2))
    out.push(choice({ op: "spaceResetEpoch" }, 1))

    if (app.runBlobStore) {
      for (const slot of BLOB_SLOTS) {
        if (!state.blobs[slot]) {
          const payload = BLOB_PAYLOAD_KEYS[(state.nextNum + BLOB_SLOTS.indexOf(slot)) % BLOB_PAYLOAD_KEYS.length]!
          out.push(choice({ op: "blobWrite", slot, payload, name: `n-${slot}-${state.nextNum}` }, 2))
        } else {
          out.push(choice({ op: "blobUpdate", slot, name: `u-${slot}-${state.nextNum}`, tag }, 1))
          out.push(choice({ op: "blobReadRange", slot }, 1))
          out.push(choice({ op: "blobRemove", slot }, 2))
        }
      }
      out.push(choice({ op: "blobStageRelease" }, 1))
    }

    return out
  },
  act: async (app, action): Promise<DetailedReply> => {
    if (action.op === "publishDurable") {
      const id = nextEventID(app, "eb_d_dur")
      const { payload, healthySubMissed } = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const listeners = getListeners(bus)
          const healthyBefore = listeners.get("eb-sub-0")
          const payload = yield* bus.publish(Worktree.Event.Resolved, resolvedData(action.agg, action.tag), { id })
          const healthyAfter = listeners.get("eb-sub-0")
          const missed =
            healthyBefore !== undefined && healthyAfter === healthyBefore && !healthyAfter.received.includes(payload.id)
          return { payload, healthySubMissed: missed }
        }),
      )
      return {
        op: "publishDurable",
        agg: action.agg,
        eventID: payload.id,
        seq: payload.durable.seq,
        created: payload.created,
        tag: action.tag,
        healthySubMissed,
      }
    }

    if (action.op === "publishCustomDurable") {
      const id = nextEventID(app, "eb_d_cus")
      const payload = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          return yield* bus.publish(EbDurable, { aggregateID: CUSTOM_AGGREGATE, tag: action.tag }, { id })
        }),
      )
      return {
        op: "publishCustomDurable",
        eventID: payload.id,
        seq: payload.durable.seq,
        created: payload.created,
        tag: action.tag,
      }
    }

    if (action.op === "publishEphemeral") {
      const id = nextEventID(app, "eb_d_eph")
      const payload = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          return yield* bus.publish(EbEphemeral, { tag: action.tag }, { id })
        }),
      )
      return { op: "publishEphemeral", eventID: payload.id, tag: action.tag }
    }

    if (action.op === "publishDuplicateId") {
      const exit = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          return yield* Effect.exit(
            bus.publish(Worktree.Event.Resolved, resolvedData(action.agg, "dup"), {
              id: Event.ID.make(action.existingID),
            }),
          )
        }),
      )
      return {
        op: "publishDuplicateId",
        rejectedWithInvalidDurable: isInvalidDurableDefect(exit),
      }
    }

    if (action.op === "publishWithCommit") {
      const id = nextEventID(app, "eb_d_cmt")
      const projKey = `p-${id}`
      const exit = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const { db } = yield* Database.Service
          return yield* Effect.exit(
            bus.publish(Worktree.Event.Resolved, resolvedData(action.agg, action.tag), {
              id,
              commit: (seq) =>
                Effect.gen(function* () {
                  yield* SpaceRows.set(db, PROJ_SPACE, projKey, `${action.agg}:${seq}`)
                  if (action.outcome === "fail") {
                    return yield* Effect.fail(new CommitRejected({ reason: "model-forced-rollback" }))
                  }
                }),
            }),
          )
        }),
      )
      if (Exit.isSuccess(exit)) {
        return {
          op: "publishWithCommit",
          outcome: action.outcome,
          agg: action.agg,
          eventID: exit.value.id,
          projKey,
          seq: exit.value.durable.seq,
          created: exit.value.created,
          tag: action.tag,
          failedWithCommitRejected: false,
        }
      }
      const isRejected = isTypedError(exit, CommitRejected)
      return {
        op: "publishWithCommit",
        outcome: action.outcome,
        agg: action.agg,
        eventID: id,
        projKey,
        seq: null,
        created: null,
        tag: action.tag,
        failedWithCommitRejected: isRejected,
      }
    }

    if (action.op === "publishEphemeralWithCommit") {
      const id = nextEventID(app, "eb_d_eph_bad")
      const exit = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          return yield* Effect.exit(bus.publish(EbEphemeral, { tag: action.tag }, { id, commit: () => Effect.void }))
        }),
      )
      return {
        op: "publishEphemeralWithCommit",
        rejectedWithInvalidDurable: isInvalidDurableDefect(exit),
      }
    }

    if (action.op === "publishAll") {
      const id1 = nextEventID(app, "eb_d_bat")
      const id2 = nextEventID(app, "eb_d_bat")
      const projKey = `pb-${id1}`
      const secondAgg: ManifestAggregate =
        action.mode === "crossAggregate" ? (action.agg === "eb-agg-0" ? "eb-agg-1" : "eb-agg-0") : action.agg
      const exit = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const { db } = yield* Database.Service
          return yield* Effect.exit(
            bus.publishAll([
              [
                Worktree.Event.Resolved,
                resolvedData(action.agg, `${action.tag}-1`),
                {
                  id: id1,
                  commit: (seq) => SpaceRows.set(db, PROJ_SPACE, projKey, `${action.agg}:${seq}`).pipe(Effect.asVoid),
                },
              ],
              [
                Worktree.Event.Resolved,
                resolvedData(secondAgg, `${action.tag}-2`),
                {
                  id: id2,
                  commit:
                    action.mode === "failSecond"
                      ? () => Effect.fail(new CommitRejected({ reason: "batch-second-fail" }))
                      : undefined,
                },
              ],
            ]),
          )
        }),
      )
      if (Exit.isSuccess(exit)) {
        return {
          op: "publishAll",
          mode: action.mode,
          agg: action.agg,
          tag: action.tag,
          events: exit.value.map((e) => ({ eventID: e.id, seq: e.durable.seq, created: e.created })),
          attemptedIds: [id1, id2],
          projKey,
          failedWithCommitRejected: false,
          rejectedWithInvalidDurable: false,
        }
      }
      const isRejected = isTypedError(exit, CommitRejected)
      return {
        op: "publishAll",
        mode: action.mode,
        agg: action.agg,
        tag: action.tag,
        events: [],
        attemptedIds: [id1, id2],
        projKey,
        failedWithCommitRejected: isRejected,
        rejectedWithInvalidDurable: isInvalidDurableDefect(exit),
      }
    }

    if (action.op === "reserveSeq") {
      const result = await app.runEventBus(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const current = yield* Bus.latestSequence(db, action.agg)
          const targetSeq = action.delta === 0 ? 0 : Math.max(0, current) + action.delta
          yield* Bus.reserveSequence(db, action.agg, targetSeq)
          const observedSeq = yield* Bus.latestSequence(db, action.agg)
          return { targetSeq, observedSeq }
        }),
      )
      return { op: "reserveSeq", agg: action.agg, ...result }
    }

    if (action.op === "readLog") {
      const result = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const { db } = yield* Database.Service
          const items = yield* bus
            .log({
              aggregateID: action.agg,
              ...(action.after !== null ? { after: action.after } : {}),
              follow: false,
            })
            .pipe(Stream.runCollect)
          const latestAfter = yield* Bus.latestSequence(db, action.agg)
          const eventSeqs: number[] = []
          let syncedCount = 0
          let syncedSeq: number | null = null
          for (const item of items) {
            if (Bus.isSynced(item)) {
              syncedCount += 1
              syncedSeq = item.seq ?? null
            } else {
              eventSeqs.push(item.durable?.seq ?? -1)
            }
          }
          return { eventSeqs, syncedCount, syncedSeq, latestBeforeOrAfter: latestAfter }
        }),
      )
      return { op: "readLog", agg: action.agg, after: action.after, ...result }
    }

    if (action.op === "replayEvent") {
      if (action.mode === "idempotent" || action.mode === "divergent") {
        const result = await app.runEventBus(
          Effect.gen(function* () {
            const bus = yield* Bus.Service
            const { db } = yield* Database.Service
            const row = yield* db
              .select()
              .from(EventTable)
              .where(eq(EventTable.id, Event.ID.make(action.existingID!)))
              .get()
              .pipe(Effect.orDie)
            if (!row) return { ok: false, rejectedWithInvalidDurable: false }
            const serialized: Bus.SerializedEvent =
              action.mode === "idempotent"
                ? {
                    id: row.id,
                    type: row.type,
                    created: row.created,
                    seq: row.seq,
                    aggregateID: row.aggregate_id,
                    data: row.data,
                  }
                : {
                    id: nextEventID(app, "eb_d_div"),
                    type: row.type,
                    created: row.created,
                    seq: row.seq,
                    aggregateID: row.aggregate_id,
                    data: resolvedData(row.aggregate_id, `div-${action.tag}`),
                  }
            const exit = yield* Effect.exit(bus.replay(serialized))
            return { ok: Exit.isSuccess(exit), rejectedWithInvalidDurable: isInvalidDurableDefect(exit) }
          }),
        )
        return { op: "replayEvent", mode: action.mode, tag: action.tag, ...result }
      }

      const id = nextEventID(app, "eb_d_rep")
      const result = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const { db } = yield* Database.Service
          const latest = yield* Bus.latestSequence(db, REPLAY_AGGREGATE)
          const seq = action.mode === "gap" ? latest + 2 : latest + 1
          const created = 1_700_000_000_123
          const exit = yield* Effect.exit(
            bus.replay({
              id,
              type: Bus.versionedType(Worktree.Event.Resolved.type, Worktree.Event.Resolved.durable.version),
              created,
              seq,
              aggregateID: REPLAY_AGGREGATE,
              data: resolvedData(REPLAY_AGGREGATE, action.tag),
            }),
          )
          return {
            ok: Exit.isSuccess(exit),
            rejectedWithInvalidDurable: isInvalidDurableDefect(exit),
            eventID: id,
            seq,
            created,
          }
        }),
      )
      return { op: "replayEvent", mode: action.mode, tag: action.tag, ...result }
    }

    if (action.op === "subscribeListener") {
      const subscribed = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const map = getListeners(bus)
          if (map.has(action.slot)) return false
          const received: string[] = []
          const unsub = yield* bus.listen((event) =>
            Effect.gen(function* () {
              if (!event.id.startsWith("evt_eb_d_")) return
              received.push(event.id)
              // Durable notify isolates listener failures; ephemeral notify does not, so only fail on durable events.
              if (action.failing && event.durable) {
                return yield* Effect.die(new Error("simulated-listener-failure"))
              }
            }),
          )
          map.set(action.slot, { unsub, received, failing: action.failing })
          return true
        }),
      )
      return { op: "subscribeListener", slot: action.slot, failing: action.failing, subscribed }
    }

    if (action.op === "unsubscribeListener") {
      await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const map = getListeners(bus)
          const handle = map.get(action.slot)
          if (!handle) return
          yield* handle.unsub
          map.delete(action.slot)
        }),
      )
      return { op: "unsubscribeListener", slot: action.slot }
    }

    if (action.op === "subscribeTyped") {
      const subscribed = await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          if (busTypedSub.has(bus)) return false
          const scope = yield* Scope.make()
          const received: string[] = []
          yield* bus.subscribe([Worktree.Event.Resolved, EbEphemeral]).pipe(
            Stream.runForEach((event) =>
              Effect.sync(() => {
                if (event.id.startsWith("evt_eb_d_")) received.push(event.id)
              }),
            ),
            Effect.forkIn(scope),
          )
          yield* Effect.yieldNow
          yield* Effect.yieldNow
          busTypedSub.set(bus, { scope, received })
          return true
        }),
      )
      return { op: "subscribeTyped", subscribed }
    }

    if (action.op === "unsubscribeTyped") {
      await app.runEventBus(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          const handle = busTypedSub.get(bus)
          if (!handle) return
          busTypedSub.delete(bus)
          yield* Scope.close(handle.scope, Exit.void)
        }),
      )
      return { op: "unsubscribeTyped" }
    }

    if (action.op === "spaceSet") {
      const revision = await app.runEventBus(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          return yield* SpaceRows.set(db, action.space, action.key, action.value)
        }),
      )
      return { op: "spaceSet", space: action.space, key: action.key, value: action.value, revision }
    }

    if (action.op === "spaceRemove") {
      const revision = await app.runEventBus(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          return yield* SpaceRows.remove(db, action.space, action.key)
        }),
      )
      return { op: "spaceRemove", space: action.space, key: action.key, revision: revision ?? null }
    }

    if (action.op === "spaceWriteBatch") {
      const res = await app.runEventBus(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          return yield* SpaceRows.write(db, [
            { space: "eb-sp-0", key: "eb-k0", value: `b-${action.tag}-a` },
            { space: "eb-sp-1", key: "eb-k1", value: `b-${action.tag}-b` },
            { space: "eb-sp-0", key: "eb-k1", value: null },
            { space: "eb-sp-0", key: "eb-k0", value: `b-${action.tag}-c` },
          ])
        }),
      )
      return {
        op: "spaceWriteBatch",
        written: res.written.map((r) => ({
          space: r.space as EbSpace,
          key: r.key as EbSpaceKey,
          value: r.value,
          revision: r.revision,
        })),
        heads: res.heads.map((h) => ({ space: h.space as EbSpace, revision: h.revision })),
      }
    }

    if (action.op === "spacePurge") {
      const res = await app.runEventBus(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const headBefore = yield* SpaceRows.head(db, action.space)
          const floorBefore = yield* SpaceRows.floor(db, action.space)
          yield* SpaceRows.purge(db, action.space, action.limit)
          const headAfter = yield* SpaceRows.head(db, action.space)
          const floorAfter = yield* SpaceRows.floor(db, action.space)
          return { headBefore, headAfter, floorBefore, floorAfter }
        }),
      )
      return { op: "spacePurge", space: action.space, ...res }
    }

    if (action.op === "spaceRead") {
      const res = await app.runEventBus(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const floor = yield* SpaceRows.floor(db, action.space)
          const from: SpaceRows.From =
            action.mode === "snapshot"
              ? { type: "snapshot", since: action.since }
              : { type: "delta", since: action.since, snapshot: action.mode === "deltaSnapshot" }
          const page = yield* SpaceRows.read(db, action.space, from, 2)
          return {
            head: page.head,
            floor,
            continued: page.continued,
            rowRevs: page.rows.map((r) => r.revision),
            hasTombstones: page.rows.some((r) => r.value === null),
          }
        }),
      )
      return { op: "spaceRead", space: action.space, mode: action.mode, since: action.since, ...res }
    }

    if (action.op === "spaceResetEpoch") {
      const raw = await app.runEventBus(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          return yield* SpaceRows.resetEpoch(db)
        }),
      )
      return { op: "spaceResetEpoch", newOrdinal: epochToOrdinal(app, raw) }
    }

    if (action.op === "blobWrite") {
      const spec = BLOB_PAYLOADS[action.payload]
      const info = await app.runBlobStore!(
        Effect.gen(function* () {
          const blobs = yield* BlobStore.Service
          const written = yield* blobs.write(Stream.make(spec.bytes), {
            name: action.name,
            mime: "text/plain",
          })
          const hash = BlobStore.Hash.make(spec.hash)
          getBlobIdMap(app).set(action.slot, { id: written.id, hash })
          const onDisk = yield* Effect.promise(() => fileExists(blobs.path(hash)))
          return { written, onDisk }
        }),
      )
      return {
        op: "blobWrite",
        slot: action.slot,
        payload: action.payload,
        name: action.name,
        mime: info.written.mime,
        type: info.written.type,
        bytes: info.written.bytes,
        fileOnDisk: info.onDisk,
      }
    }

    if (action.op === "blobUpdate") {
      const entry = getBlobIdMap(app).get(action.slot)
      if (!entry) {
        return {
          op: "blobUpdate",
          slot: action.slot,
          name: action.name,
          tag: action.tag,
          notFound: true,
          updatedName: null,
          updatedTag: null,
        }
      }
      const exit = await app.runBlobStore!(
        Effect.gen(function* () {
          const blobs = yield* BlobStore.Service
          return yield* Effect.exit(blobs.update(entry.id, { name: action.name, metadata: { tag: action.tag } }))
        }),
      )
      if (Exit.isFailure(exit)) {
        const notFound = isTypedError(exit, BlobStore.NotFoundError)
        return {
          op: "blobUpdate",
          slot: action.slot,
          name: action.name,
          tag: action.tag,
          notFound,
          updatedName: null,
          updatedTag: null,
        }
      }
      const metaTag = (exit.value.metadata as { readonly tag?: string } | undefined)?.tag ?? null
      return {
        op: "blobUpdate",
        slot: action.slot,
        name: action.name,
        tag: action.tag,
        notFound: false,
        updatedName: exit.value.name ?? null,
        updatedTag: metaTag,
      }
    }

    if (action.op === "blobReadRange") {
      const entry = getBlobIdMap(app).get(action.slot)
      if (!entry) return { op: "blobReadRange", slot: action.slot, notFound: true, sliceMatches: false }
      const expectedPayload = Object.values(BLOB_PAYLOADS).find((p) => p.hash === entry.hash)!
      const exit = await app.runBlobStore!(
        Effect.gen(function* () {
          const blobs = yield* BlobStore.Service
          return yield* Effect.exit(
            blobs.content(entry.id, { offset: 4, length: 8 }).pipe(
              Effect.flatMap((stream) => Stream.runCollect(stream)),
              Effect.map((chunks) => Buffer.concat([...chunks])),
            ),
          )
        }),
      )
      if (Exit.isFailure(exit)) {
        const notFound = isTypedError(exit, BlobStore.NotFoundError)
        return { op: "blobReadRange", slot: action.slot, notFound, sliceMatches: false }
      }
      const expectedSlice = Buffer.from(expectedPayload.bytes.subarray(4, 12))
      return {
        op: "blobReadRange",
        slot: action.slot,
        notFound: false,
        sliceMatches: exit.value.equals(expectedSlice),
      }
    }

    if (action.op === "blobRemove") {
      const map = getBlobIdMap(app)
      const entry = map.get(action.slot)
      if (!entry) return { op: "blobRemove", slot: action.slot, notFound: true, getAfterNotFound: true }
      const res = await app.runBlobStore!(
        Effect.gen(function* () {
          const blobs = yield* BlobStore.Service
          const removeExit = yield* Effect.exit(blobs.remove(entry.id))
          if (Exit.isFailure(removeExit)) {
            const notFound = isTypedError(removeExit, BlobStore.NotFoundError)
            return { notFound, getAfterNotFound: notFound }
          }
          map.delete(action.slot)
          const getExit = yield* Effect.exit(blobs.get(entry.id))
          const getAfterNotFound = isTypedError(getExit, BlobStore.NotFoundError)
          return { notFound: false, getAfterNotFound }
        }),
      )
      return { op: "blobRemove", slot: action.slot, ...res }
    }

    // blobStageRelease
    const stagedExists = await app.runBlobStore!(
      Effect.gen(function* () {
        const blobs = yield* BlobStore.Service
        const bytes = BlobStore.Bytes.of(BLOB_PAYLOADS.p2.bytes)
        yield* blobs.stage(bytes)
        const exists = yield* Effect.promise(() => fileExists(blobs.path(bytes.hash)))
        yield* blobs.release([bytes.hash])
        return exists
      }),
    )
    return { op: "blobStageRelease", stagedExists }
  },
  reply: ({ state, reply, emit }) => {
    const r = reply as DetailedReply
    state.nextNum += 1

    if (r.op === "publishDurable") {
      assert(r.seq >= 0, "event-bus.durable-seq-non-negative", JSON.stringify(r))
      assert(!r.healthySubMissed, "event-bus.failing-listener-isolated", JSON.stringify(r))
      state.publishedDurable[r.eventID] = {
        agg: r.agg,
        seq: r.seq,
        created: r.created,
        type: Bus.versionedType(Worktree.Event.Resolved.type, Worktree.Event.Resolved.durable.version),
        tag: r.tag,
        manifest: true,
      }
      if (r.seq > state.maxSeqByAgg[r.agg]) state.maxSeqByAgg[r.agg] = r.seq
      emit("publish-durable", { agg: r.agg, seq: r.seq })
      return
    }

    if (r.op === "publishCustomDurable") {
      assert(r.seq >= 0, "event-bus.custom-durable-seq-non-negative", JSON.stringify(r))
      state.publishedDurable[r.eventID] = {
        agg: CUSTOM_AGGREGATE,
        seq: r.seq,
        created: r.created,
        type: Bus.versionedType(EbDurable.type, EbDurable.durable.version),
        tag: r.tag,
        manifest: false,
      }
      if (r.seq > state.maxSeqByAgg[CUSTOM_AGGREGATE]) state.maxSeqByAgg[CUSTOM_AGGREGATE] = r.seq
      emit("publish-custom-durable", { seq: r.seq })
      return
    }

    if (r.op === "publishEphemeral") {
      state.publishedEphemeral.push(r.eventID)
      emit("publish-ephemeral", { eventID: r.eventID })
      return
    }

    if (r.op === "publishDuplicateId") {
      assert(r.rejectedWithInvalidDurable, "event-bus.duplicate-id-rejected", JSON.stringify(r))
      emit("duplicate-id-rejected")
      return
    }

    if (r.op === "publishWithCommit") {
      if (r.outcome === "succeed") {
        assert(r.seq !== null && r.created !== null, "event-bus.commit-succeed-persists", JSON.stringify(r))
        state.publishedDurable[r.eventID] = {
          agg: r.agg,
          seq: r.seq!,
          created: r.created!,
          type: Bus.versionedType(Worktree.Event.Resolved.type, Worktree.Event.Resolved.durable.version),
          tag: r.tag,
          manifest: true,
        }
        if (r.seq! > state.maxSeqByAgg[r.agg]) state.maxSeqByAgg[r.agg] = r.seq!
        state.committedProjections[r.projKey] = `${r.agg}:${r.seq}`
        emit("commit-succeed", { agg: r.agg, seq: r.seq })
        return
      }
      assert(r.failedWithCommitRejected, "event-bus.commit-fail-surfaces-error", JSON.stringify(r))
      assert(r.seq === null, "event-bus.commit-fail-no-seq", JSON.stringify(r))
      state.rolledBackProjections.push(r.projKey)
      state.rolledBackEventIds.push(r.eventID)
      emit("commit-rollback", { agg: r.agg })
      return
    }

    if (r.op === "publishEphemeralWithCommit") {
      assert(r.rejectedWithInvalidDurable, "event-bus.ephemeral-commit-rejected", JSON.stringify(r))
      emit("ephemeral-commit-rejected")
      return
    }

    if (r.op === "publishAll") {
      if (r.mode === "succeed") {
        assert(r.events.length === 2, "event-bus.batch-commits-two", JSON.stringify(r))
        const [e1, e2] = r.events
        assert(
          e1 !== undefined && e2 !== undefined && e2.seq === e1.seq + 1,
          "event-bus.batch-consecutive-seqs",
          JSON.stringify(r),
        )
        if (e1 && e2) {
          const type = Bus.versionedType(Worktree.Event.Resolved.type, Worktree.Event.Resolved.durable.version)
          state.publishedDurable[e1.eventID] = {
            agg: r.agg,
            seq: e1.seq,
            created: e1.created,
            type,
            tag: `${r.tag}-1`,
            manifest: true,
          }
          state.publishedDurable[e2.eventID] = {
            agg: r.agg,
            seq: e2.seq,
            created: e2.created,
            type,
            tag: `${r.tag}-2`,
            manifest: true,
          }
          if (e2.seq > state.maxSeqByAgg[r.agg]) state.maxSeqByAgg[r.agg] = e2.seq
          state.committedProjections[r.projKey] = `${r.agg}:${e1.seq}`
        }
        emit("batch-succeed", { agg: r.agg })
        return
      }
      if (r.mode === "failSecond") {
        assert(r.failedWithCommitRejected, "event-bus.batch-rollback-error", JSON.stringify(r))
        state.rolledBackProjections.push(r.projKey)
        state.rolledBackEventIds.push(r.attemptedIds[0], r.attemptedIds[1])
        emit("batch-rollback", { agg: r.agg })
        return
      }
      assert(r.rejectedWithInvalidDurable, "event-bus.batch-cross-agg-rejected", JSON.stringify(r))
      state.rolledBackEventIds.push(r.attemptedIds[0], r.attemptedIds[1])
      emit("batch-cross-agg-rejected")
      return
    }

    if (r.op === "reserveSeq") {
      assert(r.observedSeq >= r.targetSeq, "event-bus.reserve-advances-at-least-target", JSON.stringify(r))
      if (r.observedSeq > state.maxSeqByAgg[r.agg]) {
        state.maxSeqByAgg[r.agg] = r.observedSeq
      }
      emit("reserve-seq", { agg: r.agg, seq: r.observedSeq })
      return
    }

    if (r.op === "readLog") {
      assert(r.syncedCount === 1, "event-bus.log-single-synced-marker", JSON.stringify(r))
      for (let i = 1; i < r.eventSeqs.length; i += 1) {
        assert(r.eventSeqs[i]! > r.eventSeqs[i - 1]!, "event-bus.log-strictly-ascending", JSON.stringify(r))
      }
      if (r.after !== null) {
        for (const seq of r.eventSeqs) {
          assert(seq > r.after, "event-bus.log-respects-after-cursor", JSON.stringify(r))
        }
      }
      if (r.agg === CUSTOM_AGGREGATE) {
        assert(r.eventSeqs.length === 0, "event-bus.log-skips-unknown-manifest-types", JSON.stringify(r))
      }
      if (r.syncedSeq !== null) {
        assert(r.syncedSeq <= r.latestBeforeOrAfter, "event-bus.log-synced-le-latest", JSON.stringify(r))
      }
      emit("read-log", { agg: r.agg, count: r.eventSeqs.length })
      return
    }

    if (r.op === "replayEvent") {
      if (r.mode === "idempotent") {
        assert(r.ok, "event-bus.replay-idempotent-succeeds", JSON.stringify(r))
        emit("replay-idempotent")
        return
      }
      if (r.mode === "divergent") {
        assert(r.rejectedWithInvalidDurable, "event-bus.replay-divergent-rejected", JSON.stringify(r))
        emit("replay-divergent-rejected")
        return
      }
      if (r.mode === "gap") {
        assert(r.rejectedWithInvalidDurable, "event-bus.replay-gap-rejected", JSON.stringify(r))
        emit("replay-gap-rejected")
        return
      }
      // mode === "next": either commits cleanly at seq, or loses a concurrent race with InvalidDurableEventError
      assert(r.ok || r.rejectedWithInvalidDurable, "event-bus.replay-next-valid-outcome", JSON.stringify(r))
      if (r.ok && r.eventID && r.seq !== undefined && r.created !== undefined) {
        state.publishedDurable[r.eventID] = {
          agg: REPLAY_AGGREGATE,
          seq: r.seq,
          created: r.created,
          type: Bus.versionedType(Worktree.Event.Resolved.type, Worktree.Event.Resolved.durable.version),
          tag: r.tag,
          manifest: true,
        }
        if (r.seq > state.maxSeqByAgg[REPLAY_AGGREGATE]) state.maxSeqByAgg[REPLAY_AGGREGATE] = r.seq
      }
      emit("replay-next", { ok: r.ok })
      return
    }

    if (r.op === "subscribeListener") {
      if (r.subscribed) {
        state.activeListeners[r.slot] = { failing: r.failing }
      }
      emit("subscribe-listener", { slot: r.slot, failing: r.failing })
      return
    }

    if (r.op === "unsubscribeListener") {
      delete state.activeListeners[r.slot]
      emit("unsubscribe-listener", { slot: r.slot })
      return
    }

    if (r.op === "subscribeTyped") {
      if (r.subscribed) state.typedSubActive = true
      emit("subscribe-typed")
      return
    }

    if (r.op === "unsubscribeTyped") {
      state.typedSubActive = false
      emit("unsubscribe-typed")
      return
    }

    if (r.op === "spaceSet") {
      assert(r.revision > 0, "event-bus.space-set-positive-rev", JSON.stringify(r))
      const prev = state.spaceEntries[r.space][r.key]
      if (!prev || r.revision > prev.revision) {
        state.spaceEntries[r.space][r.key] = { value: r.value, revision: r.revision }
      }
      if (r.revision > state.spaceMaxHead[r.space]) state.spaceMaxHead[r.space] = r.revision
      emit("space-set", { space: r.space, rev: r.revision })
      return
    }

    if (r.op === "spaceRemove") {
      if (r.revision !== null) {
        const prev = state.spaceEntries[r.space][r.key]
        if (!prev || r.revision > prev.revision) {
          state.spaceEntries[r.space][r.key] = { value: null, revision: r.revision }
        }
        if (r.revision > state.spaceMaxHead[r.space]) state.spaceMaxHead[r.space] = r.revision
      }
      emit("space-remove", { space: r.space, removed: r.revision !== null })
      return
    }

    if (r.op === "spaceWriteBatch") {
      for (const w of r.written) {
        const prev = state.spaceEntries[w.space][w.key]
        if (!prev || w.revision > prev.revision) {
          state.spaceEntries[w.space][w.key] = { value: w.value, revision: w.revision }
        }
        if (w.revision > state.spaceMaxHead[w.space]) state.spaceMaxHead[w.space] = w.revision
      }
      for (const h of r.heads) {
        if (h.revision > state.spaceMaxHead[h.space]) state.spaceMaxHead[h.space] = h.revision
      }
      emit("space-write-batch", { count: r.written.length })
      return
    }

    if (r.op === "spacePurge") {
      assert(r.headAfter >= r.headBefore, "event-bus.space-purge-preserves-head", JSON.stringify(r))
      assert(r.floorAfter >= r.floorBefore, "event-bus.space-purge-floor-monotonic", JSON.stringify(r))
      if (r.headAfter > state.spaceMaxHead[r.space]) state.spaceMaxHead[r.space] = r.headAfter
      if (r.floorAfter > state.spaceMinFloor[r.space]) state.spaceMinFloor[r.space] = r.floorAfter
      emit("space-purge", { space: r.space, floor: r.floorAfter })
      return
    }

    if (r.op === "spaceRead") {
      for (let i = 1; i < r.rowRevs.length; i += 1) {
        assert(r.rowRevs[i]! > r.rowRevs[i - 1]!, "event-bus.space-read-ascending-revs", JSON.stringify(r))
      }
      assert(r.rowRevs.length <= 2, "event-bus.space-read-respects-limit", JSON.stringify(r))
      if (r.mode === "snapshot") {
        assert(!r.hasTombstones, "event-bus.space-snapshot-no-tombstones", JSON.stringify(r))
      }
      if (r.mode === "deltaOnly" && !r.continued) {
        assert(r.rowRevs.length === 0, "event-bus.space-delta-only-empty-when-uncontinued", JSON.stringify(r))
      }
      emit("space-read", { space: r.space, mode: r.mode, continued: r.continued })
      return
    }

    if (r.op === "spaceResetEpoch") {
      assert(r.newOrdinal > state.epochOrdinal, "event-bus.space-reset-epoch-changes", JSON.stringify(r))
      state.epochOrdinal = r.newOrdinal
      emit("space-reset-epoch", { ordinal: r.newOrdinal })
      return
    }

    if (r.op === "blobWrite") {
      const spec = BLOB_PAYLOADS[r.payload]
      assert(
        r.mime === spec.expectedMime,
        "event-bus.blob-mime-detected",
        JSON.stringify({ r, expected: spec.expectedMime }),
      )
      assert(
        r.type === spec.expectedType,
        "event-bus.blob-type-detected",
        JSON.stringify({ r, expected: spec.expectedType }),
      )
      assert(r.bytes === spec.bytes.length, "event-bus.blob-bytes-match", JSON.stringify(r))
      assert(r.fileOnDisk, "event-bus.blob-file-on-disk", JSON.stringify(r))
      state.blobs[r.slot] = { payload: r.payload, hash: spec.hash, name: r.name, tag: null }
      emit("blob-write", { slot: r.slot, payload: r.payload })
      return
    }

    if (r.op === "blobUpdate") {
      if (!r.notFound && state.blobs[r.slot]) {
        assert(r.updatedName === r.name, "event-bus.blob-update-name", JSON.stringify(r))
        assert(r.updatedTag === r.tag, "event-bus.blob-update-metadata", JSON.stringify(r))
        state.blobs[r.slot] = { ...state.blobs[r.slot]!, name: r.name, tag: r.tag }
      }
      emit("blob-update", { slot: r.slot, notFound: r.notFound })
      return
    }

    if (r.op === "blobReadRange") {
      if (!r.notFound) {
        assert(r.sliceMatches, "event-bus.blob-range-matches", JSON.stringify(r))
      }
      emit("blob-read-range", { slot: r.slot, notFound: r.notFound })
      return
    }

    if (r.op === "blobRemove") {
      assert(r.getAfterNotFound, "event-bus.blob-removed-not-found", JSON.stringify(r))
      delete state.blobs[r.slot]
      emit("blob-remove", { slot: r.slot })
      return
    }

    assert(r.stagedExists, "event-bus.blob-stage-creates-file", JSON.stringify(r))
    emit("blob-stage-release")
  },
  observe: async (app) => {
    const busSnap = await app.runEventBus(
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
          .where(inArray(EventTable.aggregate_id, [...ALL_EB_AGGREGATES]))
          .orderBy(asc(EventTable.aggregate_id), asc(EventTable.seq))
          .all()
          .pipe(Effect.orDie)

        const ebEventsById: Record<string, { readonly agg: string; readonly seq: number; readonly type: string }> = {}
        for (const row of ebRows) {
          ebEventsById[row.id] = { agg: row.agg, seq: row.seq, type: row.type }
        }

        const ebLatestSeq: Record<EbAggregate, number> = {
          "eb-agg-0": yield* Bus.latestSequence(db, "eb-agg-0"),
          "eb-agg-1": yield* Bus.latestSequence(db, "eb-agg-1"),
          "eb-replay-0": yield* Bus.latestSequence(db, "eb-replay-0"),
          "eb-custom-0": yield* Bus.latestSequence(db, "eb-custom-0"),
        }

        const ephCountRow = yield* db
          .get<{
            count: number
          }>(sql`SELECT count(*) AS count FROM ${EventTable} WHERE ${EventTable.type} LIKE 'eb.ephemeral%' OR ${EventTable.id} LIKE 'evt_eb_d_eph_%'`)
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
            cursorViolations.push(`cursor behind max seq in ${stat.aggregate_id}`)
          }
        }

        const projRead = yield* SpaceRows.read(db, PROJ_SPACE, { type: "snapshot", since: 0 }, 500)
        const projRows: Record<string, string> = {}
        for (const row of projRead.rows) {
          if (row.value !== null) projRows[row.key] = row.value
        }

        const listeners = getListeners(bus)
        const listenerReceived: Record<string, string[]> = {}
        for (const slot of SUB_SLOTS) {
          const h = listeners.get(slot)
          if (h) listenerReceived[slot] = [...h.received]
        }
        const typedHandle = busTypedSub.get(bus)
        const typedReceived = typedHandle ? [...typedHandle.received] : null

        const spaceHeads: Record<EbSpace, number> = {
          "eb-sp-0": yield* SpaceRows.head(db, "eb-sp-0"),
          "eb-sp-1": yield* SpaceRows.head(db, "eb-sp-1"),
        }
        const spaceFloors: Record<EbSpace, number> = {
          "eb-sp-0": yield* SpaceRows.floor(db, "eb-sp-0"),
          "eb-sp-1": yield* SpaceRows.floor(db, "eb-sp-1"),
        }
        const spaceTombstoneCounts: Record<EbSpace, number> = { "eb-sp-0": 0, "eb-sp-1": 0 }
        const spaceRows: Record<
          EbSpace,
          Record<string, { readonly value: string | null; readonly revision: number }>
        > = {
          "eb-sp-0": {},
          "eb-sp-1": {},
        }
        for (const space of SPACES) {
          const allSpaceRows = yield* db
            .select({ key: SpaceTable.key, value: SpaceTable.value, revision: SpaceTable.revision })
            .from(SpaceTable)
            .where(eq(SpaceTable.space, space))
            .orderBy(asc(SpaceTable.key))
            .all()
            .pipe(Effect.orDie)
          for (const row of allSpaceRows) {
            spaceRows[space][row.key] = { value: row.value, revision: row.revision }
          }
          const tombRow = yield* db
            .select({ c: sql<number>`count(*)` })
            .from(SpaceTable)
            .where(and(eq(SpaceTable.space, space), isNull(SpaceTable.value)))
            .get()
            .pipe(Effect.orDie)
          spaceTombstoneCounts[space] = tombRow?.c ?? 0
        }

        const rawEpoch = yield* SpaceRows.epoch(db)
        const epochOrdinal = epochToOrdinal(app, rawEpoch)

        return {
          ebEventsById,
          ebLatestSeq,
          ephemeralInDbCount: ephCountRow?.count ?? 0,
          cursorViolations,
          projRows,
          listenerReceived,
          typedReceived,
          spaceHeads,
          spaceFloors,
          spaceTombstoneCounts,
          spaceRows,
          epochOrdinal,
        }
      }),
    )

    const blobSnap: EventBusDetailedSnap["blobSnap"] = {}
    if (app.runBlobStore) {
      const idMap = getBlobIdMap(app)
      for (const slot of BLOB_SLOTS) {
        const entry = idMap.get(slot)
        if (!entry) continue
        const info = await app.runBlobStore(
          Effect.gen(function* () {
            const blobs = yield* BlobStore.Service
            const exit = yield* Effect.exit(blobs.get(entry.id))
            const onDisk = yield* Effect.promise(() => fileExists(blobs.path(entry.hash)))
            if (Exit.isFailure(exit)) {
              return { existsInDb: false, fileExists: onDisk, name: null, mime: null, bytes: null, tag: null }
            }
            const metaTag = (exit.value.metadata as { readonly tag?: string } | undefined)?.tag ?? null
            return {
              existsInDb: true,
              fileExists: onDisk,
              name: exit.value.name ?? null,
              mime: exit.value.mime,
              bytes: exit.value.bytes,
              tag: metaTag,
            }
          }),
        )
        blobSnap[slot] = info
      }
    }

    return { ...busSnap, blobSnap }
  },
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
      assert(stored.type === expected.type, "event-bus.durable-type-matches", JSON.stringify({ id, expected, stored }))
    }

    for (const agg of ALL_EB_AGGREGATES) {
      assert(
        snap.ebLatestSeq[agg] >= state.maxSeqByAgg[agg],
        "event-bus.agg-seq-never-regresses",
        JSON.stringify({ agg, observed: snap.ebLatestSeq[agg], expectedMin: state.maxSeqByAgg[agg] }),
      )
    }

    // Atomic commit projections: committed projections MUST exist; rolled-back projections MUST NOT exist!
    for (const [key, expectedVal] of Object.entries(state.committedProjections)) {
      assert(
        snap.projRows[key] === expectedVal,
        "event-bus.commit-projection-persisted",
        JSON.stringify({ key, expectedVal, observed: snap.projRows[key] }),
      )
    }
    for (const key of state.rolledBackProjections) {
      assert(
        snap.projRows[key] === undefined,
        "event-bus.rollback-projection-absent",
        JSON.stringify({ key, observed: snap.projRows[key] }),
      )
    }
    for (const rolledBackId of state.rolledBackEventIds) {
      assert(
        snap.ebEventsById[rolledBackId] === undefined,
        "event-bus.rollback-event-absent-from-db",
        JSON.stringify({ rolledBackId }),
      )
    }
    for (const [slot, received] of Object.entries(snap.listenerReceived)) {
      const seen = new Set(received)
      assert(
        seen.size === received.length,
        "event-bus.listener-no-duplicate-delivery",
        JSON.stringify({ slot, received }),
      )
      for (const rolledBackId of state.rolledBackEventIds) {
        assert(
          !seen.has(rolledBackId),
          "event-bus.listener-no-rolled-back-delivery",
          JSON.stringify({ slot, rolledBackId }),
        )
      }
    }
    if (snap.typedReceived !== null) {
      const seen = new Set(snap.typedReceived)
      assert(
        seen.size === snap.typedReceived.length,
        "event-bus.typed-sub-no-duplicate-delivery",
        JSON.stringify({ received: snap.typedReceived }),
      )
      for (const rolledBackId of state.rolledBackEventIds) {
        assert(!seen.has(rolledBackId), "event-bus.typed-sub-no-rolled-back-delivery", JSON.stringify({ rolledBackId }))
      }
    }

    // SpaceRows invariants across restarts, purges, and concurrent writes
    for (const space of SPACES) {
      assert(
        snap.spaceHeads[space] >= state.spaceMaxHead[space],
        "event-bus.space-head-monotonic",
        JSON.stringify({ space, observed: snap.spaceHeads[space], expectedMin: state.spaceMaxHead[space] }),
      )
      assert(
        snap.spaceFloors[space] >= state.spaceMinFloor[space],
        "event-bus.space-floor-monotonic",
        JSON.stringify({ space, observed: snap.spaceFloors[space], expectedMin: state.spaceMinFloor[space] }),
      )
      assert(
        snap.spaceFloors[space] <= snap.spaceHeads[space],
        "event-bus.space-floor-le-head",
        JSON.stringify({ space, floor: snap.spaceFloors[space], head: snap.spaceHeads[space] }),
      )
      for (const [key, expected] of Object.entries(state.spaceEntries[space])) {
        const row = snap.spaceRows[space][key]
        if (expected.value !== null) {
          assert(row !== undefined, "event-bus.space-live-row-present", JSON.stringify({ space, key, expected }))
          if (!row) continue
          assert(
            row.value === expected.value,
            "event-bus.space-live-value-matches",
            JSON.stringify({ space, key, expected, row }),
          )
          assert(
            row.revision >= expected.revision,
            "event-bus.space-row-rev-monotonic",
            JSON.stringify({ space, key, expected, row }),
          )
        } else if (row !== undefined) {
          // Tombstone may have been purged if older than floor; if still present, must be null at >= expected rev.
          assert(
            row.value === null,
            "event-bus.space-tombstone-value-null",
            JSON.stringify({ space, key, expected, row }),
          )
          assert(
            row.revision >= expected.revision,
            "event-bus.space-tombstone-rev-monotonic",
            JSON.stringify({ space, key, expected, row }),
          )
        } else {
          assert(
            snap.spaceFloors[space] >= expected.revision,
            "event-bus.space-purged-tombstone-covered-by-floor",
            JSON.stringify({ space, key, expected, floor: snap.spaceFloors[space] }),
          )
        }
      }
    }

    assert(
      snap.epochOrdinal >= state.epochOrdinal,
      "event-bus.space-epoch-stable-or-advanced",
      JSON.stringify({ observed: snap.epochOrdinal, expectedMin: state.epochOrdinal }),
    )

    // BlobStore invariants: every live tracked blob must exist in DB AND on disk with exact metadata & bytes
    for (const [slot, expected] of Object.entries(state.blobs)) {
      const observed = snap.blobSnap[slot]
      assert(observed !== undefined, "event-bus.blob-tracked-observed", JSON.stringify({ slot, expected }))
      if (!observed) continue
      assert(observed.existsInDb, "event-bus.blob-exists-in-db", JSON.stringify({ slot, expected, observed }))
      assert(observed.fileExists, "event-bus.blob-file-exists-on-disk", JSON.stringify({ slot, expected, observed }))
      assert(
        observed.name === expected.name,
        "event-bus.blob-name-matches",
        JSON.stringify({ slot, expected, observed }),
      )
      assert(
        observed.tag === expected.tag,
        "event-bus.blob-metadata-matches",
        JSON.stringify({ slot, expected, observed }),
      )
    }
  },
  onRestart: (state) => {
    state.activeListeners = {}
    state.typedSubActive = false
  },
}
