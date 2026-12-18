import { assert, choice, host, test, type Choice, type HostCtx } from "@anomaly/tear/mbt"
import { BlobStore } from "@opencode/core/blob-store"
import { Bus } from "@opencode/core/bus"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { EventTable } from "@opencode/core/event/sql"
import { SpaceRows } from "@opencode/core/space"
import { Event } from "@opencode/schema/event"
import { Project } from "@opencode/schema/project"
import { AbsolutePath } from "@opencode/schema/schema"
import { Worktree } from "@opencode/schema/worktree"
import { FSUtil } from "@opencode/util/fs-util"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { eq } from "drizzle-orm"
import { Cause, Data, Effect, Exit, Layer, Stream } from "effect"
import simple, {
  EB_AGGS,
  EB_KEYS,
  EbEphemeral,
  eventBusAct,
  eventBusCheck,
  eventBusChoices,
  eventBusObserve,
  eventBusReply,
  eventBusState,
  isEventBusAction,
  type EventBusAction,
  type EventBusServices,
  type EventBusSnap,
  type EventBusState,
} from "./event-bus.simple.tear"
import { baseReplacements, openCoreApp, type CoreApp } from "./harness"

type Services = EventBusServices | BlobStore.Service
const REPLAY_AGG = "eb-replay-0"
const PROJ_SPACE = "eb-proj"
const DET_SPACE = "eb-sp-1"
const RESOLVED_TYPE = Bus.versionedType(Worktree.Event.Resolved.type, Worktree.Event.Resolved.durable.version)

class CommitBoom extends Data.TaggedError("CommitBoom")<{}> {}

function resolvedData(agg: string, tag: string) {
  return {
    projectID: Project.ID.make(agg),
    directory: AbsolutePath.make(`/eb/${agg}/${tag}`),
    previous: Project.ID.make(`eb-prev-${tag}`),
  }
}

function isInvalidDurable(exit: Exit.Exit<unknown, unknown>) {
  return (
    Exit.isFailure(exit) &&
    Cause.hasDies(exit.cause) &&
    Cause.squash(exit.cause) instanceof Bus.InvalidDurableEventError
  )
}

type Action =
  | EventBusAction
  | { readonly op: "eb:dupId"; readonly agg: (typeof EB_AGGS)[number]; readonly existingId: string }
  | { readonly op: "eb:commit"; readonly agg: (typeof EB_AGGS)[number]; readonly fail: boolean }
  | { readonly op: "eb:ephCommit" }
  | { readonly op: "eb:batch"; readonly failSecond: boolean }
  | { readonly op: "eb:reserve"; readonly agg: (typeof EB_AGGS)[number]; readonly delta: number }
  | { readonly op: "eb:replay"; readonly mode: "next" | "idempotent" | "gap" }
  | { readonly op: "eb:spaceOp"; readonly kind: "set" | "remove" | "purge"; readonly key: (typeof EB_KEYS)[number] }
  | { readonly op: "eb:blob"; readonly kind: "put" | "remove" }

interface State extends EventBusState {
  rolledBackIds: string[]
  committedProjKeys: string[]
  rolledBackProjKeys: string[]
  replayHead: number
  lastReplay: { readonly id: string; readonly seq: number; readonly created: number; readonly tag: string } | null
  detSpaceHead: number
  detSpaceFloor: number
  blobId: string | null
  blobBytes: number
}

interface Snap extends EventBusSnap {
  readonly replayIds: Record<string, number>
  readonly replayLatest: number
  readonly existingRolledBack: string[]
  readonly projKeys: string[]
  readonly detHead: number
  readonly detFloor: number
  readonly activeBlobCount: number
}

const detailedHost = host<CoreApp<Services>, Action, unknown, Snap>({
  open: (_ctx: HostCtx) =>
    openCoreApp({
      prefix: "event-bus-det",
      buildLayer: (ctx) =>
        AppNodeBuilder.build(
          LayerNode.group([Database.node, Bus.node, BlobStore.node, FSUtil.node]),
          baseReplacements(ctx),
        ) as Layer.Layer<Services>,
    }),
  close: (app) => app.close(),
  act: async (app, action) => {
    if (isEventBusAction(action)) return eventBusAct(app, action)
    if (action.op === "eb:dupId") {
      const exit = await app.run(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          return yield* Effect.exit(
            bus.publish(Worktree.Event.Resolved, resolvedData(action.agg, "dup"), {
              id: Event.ID.make(action.existingId),
            }),
          )
        }),
      )
      return { op: action.op, rejected: isInvalidDurable(exit) }
    }
    if (action.op === "eb:commit") {
      const id = Event.ID.make(app.nextId("evt_eb_c"))
      const key = app.nextId("pk")
      const exit = await app.run(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const bus = yield* Bus.Service
          return yield* Effect.exit(
            bus.publish(Worktree.Event.Resolved, resolvedData(action.agg, key), {
              id,
              commit: (seq) =>
                SpaceRows.set(db, PROJ_SPACE, key, `${seq}`).pipe(
                  Effect.andThen(action.fail ? Effect.fail(new CommitBoom()) : Effect.void),
                ),
            }),
          )
        }),
      )
      return {
        op: action.op,
        fail: action.fail,
        agg: action.agg,
        id,
        key,
        seq: Exit.isSuccess(exit) ? exit.value.durable.seq : null,
      }
    }
    if (action.op === "eb:ephCommit") {
      const exit = await app.run(
        Effect.gen(function* () {
          const bus = yield* Bus.Service
          return yield* Effect.exit(bus.publish(EbEphemeral, { tag: "x" }, { commit: () => Effect.void }))
        }),
      )
      return { op: action.op, rejected: isInvalidDurable(exit) }
    }
    if (action.op === "eb:batch") {
      const id0 = Event.ID.make(app.nextId("evt_eb_b"))
      const id1 = Event.ID.make(app.nextId("evt_eb_b"))
      const key = app.nextId("bk")
      const exit = await app.run(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const bus = yield* Bus.Service
          return yield* Effect.exit(
            bus.publishAll([
              [
                Worktree.Event.Resolved,
                resolvedData("eb-agg-0", key),
                { id: id0, commit: (seq) => SpaceRows.set(db, PROJ_SPACE, key, `${seq}`).pipe(Effect.asVoid) },
              ],
              [
                Worktree.Event.Resolved,
                resolvedData("eb-agg-0", `${key}-2`),
                { id: id1, commit: action.failSecond ? () => Effect.fail(new CommitBoom()) : undefined },
              ],
            ]),
          )
        }),
      )
      return {
        op: action.op,
        failSecond: action.failSecond,
        ids: [id0, id1],
        key,
        seqs: Exit.isSuccess(exit) ? exit.value.map((p) => p.durable.seq) : null,
      }
    }
    if (action.op === "eb:reserve") {
      return app.run(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const cur = yield* Bus.latestSequence(db, action.agg)
          const target = cur + action.delta
          yield* Bus.reserveSequence(db, action.agg, target)
          return { op: action.op, agg: action.agg, target, after: yield* Bus.latestSequence(db, action.agg) }
        }),
      )
    }
    if (action.op === "eb:replay") {
      return app.run(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const bus = yield* Bus.Service
          if (action.mode === "idempotent") {
            const existing = yield* db
              .select({ id: EventTable.id, seq: EventTable.seq, created: EventTable.created, data: EventTable.data })
              .from(EventTable)
              .where(eq(EventTable.aggregate_id, REPLAY_AGG))
              .get()
              .pipe(Effect.orDie)
            if (!existing) return { op: action.op, mode: action.mode, skipped: true }
            const data = typeof existing.data === "string" ? JSON.parse(existing.data) : existing.data
            const exit = yield* Effect.exit(
              bus.replay({
                id: existing.id,
                type: RESOLVED_TYPE,
                created: existing.created,
                seq: existing.seq,
                aggregateID: REPLAY_AGG,
                data,
              }),
            )
            return { op: action.op, mode: action.mode, ok: Exit.isSuccess(exit), id: existing.id, seq: existing.seq }
          }
          const latest = yield* Bus.latestSequence(db, REPLAY_AGG)
          const seq = latest + (action.mode === "next" ? 1 : 2)
          const id = Event.ID.make(app.nextId("evt_eb_r"))
          const exit = yield* Effect.exit(
            bus.replay({
              id,
              type: RESOLVED_TYPE,
              created: 1,
              seq,
              aggregateID: REPLAY_AGG,
              data: resolvedData(REPLAY_AGG, id),
            }),
          )
          // Under concurrency: 2, a concurrent `next` replay may advance latest to L+1 before `gap` runs, making L+2 valid.
          return {
            op: action.op,
            mode: action.mode,
            ok: Exit.isSuccess(exit),
            rejected: isInvalidDurable(exit),
            id,
            seq,
          }
        }),
      )
    }
    if (action.op === "eb:spaceOp") {
      return app.run(
        Effect.gen(function* () {
          const { db } = yield* Database.Service
          const before = yield* SpaceRows.head(db, DET_SPACE)
          if (action.kind === "set") yield* SpaceRows.set(db, DET_SPACE, action.key, app.nextId("dv"))
          if (action.kind === "remove") yield* SpaceRows.remove(db, DET_SPACE, action.key)
          if (action.kind === "purge") yield* SpaceRows.purge(db, DET_SPACE, 10)
          return {
            op: action.op,
            kind: action.kind,
            before,
            head: yield* SpaceRows.head(db, DET_SPACE),
            floor: yield* SpaceRows.floor(db, DET_SPACE),
          }
        }),
      )
    }
    return app.run(
      Effect.gen(function* () {
        const store = yield* BlobStore.Service
        if (action.kind === "put") {
          const content = new TextEncoder().encode(app.nextId("payload"))
          const saved = yield* store.write(Stream.make(content), { name: "f.txt", mime: "text/plain" })
          const got = yield* store.get(saved.id)
          return { op: action.op, kind: "put", id: saved.id, bytes: got.bytes, expected: content.byteLength }
        }
        return { op: action.op, kind: "remove" }
      }),
    )
  },
  observe: async (app) => {
    const base = await eventBusObserve(app)
    const extra = await app.run(
      Effect.gen(function* () {
        const { db } = yield* Database.Service
        const replayRows = yield* db
          .select({ id: EventTable.id, seq: EventTable.seq })
          .from(EventTable)
          .where(eq(EventTable.aggregate_id, REPLAY_AGG))
          .all()
          .pipe(Effect.orDie)
        const replayIds: Record<string, number> = {}
        for (const r of replayRows) replayIds[r.id] = r.seq
        const proj = yield* SpaceRows.read(db, PROJ_SPACE, { type: "snapshot", since: 0 }, 200)
        return {
          replayIds,
          replayLatest: yield* Bus.latestSequence(db, REPLAY_AGG),
          projKeys: proj.rows.filter((r) => r.value !== null).map((r) => r.key),
          detHead: yield* SpaceRows.head(db, DET_SPACE),
          detFloor: yield* SpaceRows.floor(db, DET_SPACE),
        }
      }),
    )
    return { ...base, ...extra, existingRolledBack: [], activeBlobCount: 0 }
  },
})

export default test({
  ...simple,
  id: "event-bus-detailed",
  maxSteps: 28,
  concurrency: 2,
  hosts: { app: detailedHost },
  state: (): State => ({
    ...eventBusState(),
    rolledBackIds: [],
    committedProjKeys: [],
    rolledBackProjKeys: [],
    replayHead: -1,
    lastReplay: null,
    detSpaceHead: 0,
    detSpaceFloor: 0,
    blobId: null,
    blobBytes: 0,
  }),
  choices: (w): Choice<Action>[] => {
    const out: Choice<Action>[] = [...eventBusChoices(w.state, w.snapshots.app, w.step)]
    const ids = Object.keys(w.state.ebDurable)
    if (ids.length > 0) out.push(choice({ op: "eb:dupId", agg: "eb-agg-0", existingId: ids[0] }, 1))
    out.push(
      choice({ op: "eb:commit", agg: "eb-agg-0", fail: false }, 2),
      choice({ op: "eb:commit", agg: "eb-agg-1", fail: true }, 2),
      choice({ op: "eb:ephCommit" }, 1),
      choice({ op: "eb:batch", failSecond: false }, 2),
      choice({ op: "eb:batch", failSecond: true }, 2),
      choice({ op: "eb:reserve", agg: "eb-agg-0", delta: 2 }, 1),
      choice({ op: "eb:replay", mode: "next" }, 2),
      choice({ op: "eb:replay", mode: "idempotent" }, 1),
      choice({ op: "eb:replay", mode: "gap" }, 1),
      choice({ op: "eb:spaceOp", kind: "set", key: "eb-k0" }, 2),
      choice({ op: "eb:spaceOp", kind: "remove", key: "eb-k0" }, 1),
      choice({ op: "eb:spaceOp", kind: "purge", key: "eb-k0" }, 1),
      choice({ op: "eb:blob", kind: "put" }, 1),
    )
    return out
  },
  act: (w, a) => {
    w.hosts.app.send(a)
  },
  reply: (w, sent, raw) => {
    if (isEventBusAction(sent.action)) {
      eventBusReply(w.state, raw)
      return
    }
    const r = raw as Record<string, unknown>
    if (r.op === "eb:dupId") assert(r.rejected === true, "eb.dup-id-rejected", JSON.stringify(r))
    if (r.op === "eb:ephCommit") assert(r.rejected === true, "eb.ephemeral-commit-rejected", JSON.stringify(r))
    if (r.op === "eb:commit") {
      if (r.fail) {
        assert(r.seq === null, "eb.commit-fail-no-seq", JSON.stringify(r))
        w.state.rolledBackIds.push(String(r.id))
        w.state.rolledBackProjKeys.push(String(r.key))
        return
      }
      assert(typeof r.seq === "number", "eb.commit-ok-seq", JSON.stringify(r))
      w.state.ebDurable[String(r.id)] = { agg: String(r.agg), seq: r.seq as number }
      w.state.committedProjKeys.push(String(r.key))
    }
    if (r.op === "eb:batch") {
      const ids = r.ids as string[]
      if (r.failSecond) {
        assert(r.seqs === null, "eb.batch-fail-atomic", JSON.stringify(r))
        w.state.rolledBackIds.push(...ids)
        w.state.rolledBackProjKeys.push(String(r.key))
        return
      }
      const seqs = r.seqs as number[]
      assert(seqs !== null && seqs.length === 2, "eb.batch-ok", JSON.stringify(r))
      w.state.ebDurable[ids[0]] = { agg: "eb-agg-0", seq: seqs[0] }
      w.state.ebDurable[ids[1]] = { agg: "eb-agg-0", seq: seqs[1] }
      w.state.committedProjKeys.push(String(r.key))
    }
    if (r.op === "eb:reserve") {
      assert((r.after as number) >= (r.target as number), "eb.reserve-advances", JSON.stringify(r))
      if ((r.after as number) > w.state.ebMaxSeq[String(r.agg)]) w.state.ebMaxSeq[String(r.agg)] = r.after as number
    }
    if (r.op === "eb:replay" && !r.skipped) {
      if (r.mode === "idempotent") assert(r.ok === true, "eb.replay-idempotent", JSON.stringify(r))
      if (r.mode === "next" || r.mode === "gap") {
        assert(r.ok === true || r.rejected === true, "eb.replay-ok-or-invalid", JSON.stringify(r))
        if (r.ok === true && (r.seq as number) > w.state.replayHead) w.state.replayHead = r.seq as number
      }
    }
    if (r.op === "eb:spaceOp") {
      assert((r.head as number) >= (r.before as number), "eb.det-space-head-monotonic", JSON.stringify(r))
      if ((r.head as number) > w.state.detSpaceHead) w.state.detSpaceHead = r.head as number
      if ((r.floor as number) > w.state.detSpaceFloor) w.state.detSpaceFloor = r.floor as number
    }
    if (r.op === "eb:blob" && r.kind === "put") {
      assert(r.bytes === r.expected, "eb.blob-roundtrip-bytes", JSON.stringify(r))
    }
  },
  check: async (w) => {
    eventBusCheck(w.state, w.snapshots.app)
    for (const id of w.state.rolledBackIds) {
      assert(w.snapshots.app.ebEvents[id] === undefined, "eb.rolled-back-absent", id)
    }
    const projSet = new Set(w.snapshots.app.projKeys)
    for (const k of w.state.committedProjKeys) assert(projSet.has(k), "eb.committed-proj-present", k)
    for (const k of w.state.rolledBackProjKeys) assert(!projSet.has(k), "eb.rolled-back-proj-absent", k)
    assert(
      w.snapshots.app.replayLatest >= w.state.replayHead,
      "eb.replay-monotonic",
      `${w.snapshots.app.replayLatest} < ${w.state.replayHead}`,
    )
    assert(
      w.snapshots.app.detHead >= w.state.detSpaceHead,
      "eb.det-space-head-persists",
      `${w.snapshots.app.detHead} < ${w.state.detSpaceHead}`,
    )
    assert(
      w.snapshots.app.detFloor >= w.state.detSpaceFloor,
      "eb.det-space-floor-monotonic",
      `${w.snapshots.app.detFloor} < ${w.state.detSpaceFloor}`,
    )
    assert(
      w.snapshots.app.detFloor <= w.snapshots.app.detHead,
      "eb.det-space-floor-le-head",
      `${w.snapshots.app.detFloor} > ${w.snapshots.app.detHead}`,
    )
  },
})
