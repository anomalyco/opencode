import { describe, expect } from "bun:test"
import { mkdir, stat, utimes, writeFile } from "node:fs/promises"
import path from "node:path"
import { Context, DateTime, Deferred, Duration, Effect, Layer, Option, Schema } from "effect"
import { Agent } from "@opencode/core/agent"
import { CodeModeSnapshotFile } from "@opencode/core/codemode/snapshot-file"
import { CodeModeSnapshotSweep } from "@opencode/core/codemode/snapshot-sweep"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { Database } from "@opencode/core/database/database"
import { AppNodeBuilder } from "@opencode/core/effect/app-node-builder"
import { Flag } from "@opencode/core/flag"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionMessageTable, SessionPartTable, SessionTable } from "@opencode/core/session/sql"
import { JobTable } from "@opencode/core/job/sql"
import { Model } from "@opencode/core/model"
import { Provider } from "@opencode/core/provider"
import { Global } from "@opencode/util/global"
import { Node } from "@opencode/util/effect/app-node"
import { LayerNode } from "@opencode/util/effect/layer-node"
import { tempGlobalLayer } from "../fixture/global"
import { withTempDir } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"

const it = testEffect(tempGlobalLayer)

const NOW = Date.parse("2026-12-04T12:00:00Z")
const sessionID = Session.ID.make("ses_sweep")
const encodePart = Schema.encodeSync(SessionMessage.AssistantContent)
const encodeMessage = Schema.encodeSync(SessionMessage.Info)

const executePart = (runID: string) =>
  SessionMessage.AssistantTool.make({
    type: "tool",
    id: "call_execute",
    name: "execute",
    state: SessionMessage.ToolStateRunning.make({
      status: "running",
      input: { code: "1" },
      metadata: {},
      data: { runID },
    }),
    time: { created: DateTime.makeUnsafe(NOW) },
  })

const assistant = (part: SessionMessage.AssistantTool, seq: number) =>
  SessionMessage.Assistant.make({
    id: SessionMessage.ID.make(`msg_sweep_${seq}`),
    type: "assistant",
    agent: Agent.defaultID,
    model: { id: Model.ID.make("model"), providerID: Provider.ID.make("provider") },
    content: [part],
    time: { created: DateTime.makeUnsafe(NOW) },
  })

const withSweep = <A, E, R>(
  options: { readonly fullCodemode: boolean; readonly claimed?: boolean },
  body: (input: {
    readonly store: CodeModeSnapshots.Interface
    readonly db: Database.Interface["db"]
    readonly root: string
  }) => Effect.Effect<A, E, R>,
) =>
  withTempDir((tmp) =>
    Effect.gen(function* () {
      const database = yield* Layer.build(Database.layer())
      const cache = path.join(tmp.path, "cache")
      const layer = AppNodeBuilder.build(LayerNode.group([CodeModeSnapshotFile.node, Flag.node, Database.node]), [
        Global.node.replace(Global.layerWith({ cache, state: path.join(tmp.path, "state") })),
        Database.node.replace(Layer.succeedContext(database)),
        Flag.node.replace(Flag.testLayer([], { overrides: options.fullCodemode ? "full_codemode" : "-full_codemode" })),
      ])
      return yield* Effect.gen(function* () {
        const store = yield* CodeModeSnapshots.Service
        const db = Context.get(database, Database.Service).db
        yield* db
          .insert(ProjectTable)
          .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
          .run()
          .pipe(Effect.orDie)
        yield* db
          .insert(SessionTable)
          .values({
            id: sessionID,
            project_id: Project.ID.global,
            slug: "sweep",
            directory: "/project",
            version: "test",
            time_created: NOW,
            time_updated: NOW,
            ...(options.claimed === false ? {} : { time_suspended: NOW }),
          })
          .run()
          .pipe(Effect.orDie)
        return yield* body({ store, db, root: path.join(cache, CodeModeSnapshotFile.DIRECTORY) })
      }).pipe(Effect.provide(layer))
    }).pipe(Effect.scoped),
  )

const writeMessage = (db: Database.Interface["db"], part: SessionMessage.AssistantTool, inline = false, seq = 1) =>
  Effect.gen(function* () {
    const message = assistant(part, seq)
    // With part rows on, the content moves to session_part and the message keeps an empty content list.
    const { id: _, type, ...data } = encodeMessage(inline ? message : { ...message, content: [] })
    yield* db
      .insert(SessionMessageTable)
      .values({
        id: message.id,
        session_id: sessionID,
        type,
        seq,
        time_created: NOW,
        time_updated: NOW,
        data,
      })
      .run()
      .pipe(Effect.orDie)
    if (inline) return
    yield* db
      .insert(SessionPartTable)
      .values({
        message_id: message.id,
        session_id: sessionID,
        ordinal: 0,
        type: "tool",
        call_id: part.id,
        time_created: NOW,
        time_updated: NOW,
        data: encodePart(part),
      })
      .run()
      .pipe(Effect.orDie)
  })

const writeJob = (db: Database.Interface["db"]) =>
  db
    .insert(JobTable)
    .values({
      notification_id: SessionMessage.ID.make("msg_sweep_job"),
      id: "cm_sweep_job",
      session_id: sessionID,
      kind: "codemode",
      title: "Code Mode script",
      status: "running",
      recovery: { kind: "codemode", sessionID, jobID: "cm_sweep_job" },
      time_created: NOW,
      time_updated: NOW,
    })
    .run()
    .pipe(Effect.orDie)

const snapshot = (root: string, runID: string) => path.join(root, runID + ".snapshot")

const write = (store: CodeModeSnapshots.Interface, runID: string) =>
  store.write(runID, { fingerprint: "test", runID, sessionID, state: {} }, Uint8Array.of(1))

const age = (file: string) =>
  Effect.promise(() => {
    const old = new Date(Date.now() - Duration.toMillis(Duration.hours(2)))
    return utimes(file, old, old)
  })

const exists = (file: string) =>
  Effect.promise(() =>
    stat(file).then(
      () => true,
      () => false,
    ),
  )

describe("CodeModeSnapshotSweep", () => {
  it.live("sweeps when the global services boot", () =>
    withTempDir((tmp) =>
      Effect.gen(function* () {
        const database = yield* Layer.build(Database.layer())
        const swept = yield* Deferred.make<void>()
        const memory = CodeModeSnapshots.memory()
        const store = {
          ...memory,
          sweep: (options: CodeModeSnapshots.SweepOptions) =>
            memory.sweep(options).pipe(Effect.andThen(Deferred.succeed(swept, undefined)), Effect.asVoid),
        }
        const globals = LayerNode.group(LayerNode.tagged(CodeModeSnapshotSweep.node, Node.tags.values.global))
        const layer = AppNodeBuilder.build(globals, [
          Global.node.replace(
            Global.layerWith({ cache: path.join(tmp.path, "cache"), state: path.join(tmp.path, "state") }),
          ),
          Database.node.replace(Layer.succeedContext(database)),
          CodeModeSnapshotFile.node.replace(Layer.succeed(CodeModeSnapshots.Service, store)),
        ])
        yield* Layer.build(layer)
        const ran = yield* Deferred.await(swept).pipe(Effect.timeoutOption("2 seconds"))
        expect(Option.isSome(ran)).toBe(true)
      }).pipe(Effect.scoped),
    ),
  )

  it.live("keeps a snapshot a running execute call refers to", () =>
    withSweep({ fullCodemode: true }, ({ store, db, root }) =>
      Effect.gen(function* () {
        yield* write(store, "cmr_running")
        yield* write(store, "cmr_stale")
        yield* writeMessage(db, executePart("cmr_running"))
        yield* age(snapshot(root, "cmr_running"))
        yield* age(snapshot(root, "cmr_stale"))
        yield* CodeModeSnapshotSweep.sweep()
        expect(yield* exists(snapshot(root, "cmr_running"))).toBe(true)
        expect(yield* exists(snapshot(root, "cmr_stale"))).toBe(false)
      }),
    ),
  )

  it.live("removes a snapshot whose running call sits in a finished assistant message", () =>
    withSweep({ fullCodemode: true }, ({ store, db, root }) =>
      Effect.gen(function* () {
        yield* write(store, "cmr_finished")
        yield* write(store, "cmr_running")
        yield* writeMessage(db, executePart("cmr_finished"), false, 0)
        yield* db.run(`UPDATE session_message SET data = json_set(data, '$.time.completed', ${NOW})`).pipe(Effect.orDie)
        yield* writeMessage(db, executePart("cmr_running"))
        yield* age(snapshot(root, "cmr_finished"))
        yield* age(snapshot(root, "cmr_running"))
        yield* CodeModeSnapshotSweep.sweep()
        expect(yield* exists(snapshot(root, "cmr_finished"))).toBe(false)
        expect(yield* exists(snapshot(root, "cmr_running"))).toBe(true)
      }),
    ),
  )

  it.live("keeps a snapshot a running call's inline part refers to", () =>
    withSweep({ fullCodemode: true }, ({ store, db, root }) =>
      Effect.gen(function* () {
        yield* write(store, "cmr_inline")
        yield* writeMessage(db, executePart("cmr_inline"), true)
        yield* age(snapshot(root, "cmr_inline"))
        yield* CodeModeSnapshotSweep.sweep()
        expect(yield* exists(snapshot(root, "cmr_inline"))).toBe(true)
      }),
    ),
  )

  it.live("keeps a snapshot a running Code Mode job refers to", () =>
    withSweep({ fullCodemode: true, claimed: false }, ({ store, db, root }) =>
      Effect.gen(function* () {
        // A backgrounded script may leave its session idle; only its running job row still refers to the run. A Code
        // Mode job owns its script's run ID, so the snapshot is named after the job.
        yield* write(store, "cm_sweep_job")
        yield* write(store, "cmr_stale")
        yield* writeJob(db)
        yield* age(snapshot(root, "cm_sweep_job"))
        yield* age(snapshot(root, "cmr_stale"))
        yield* CodeModeSnapshotSweep.sweep()
        expect(yield* exists(snapshot(root, "cm_sweep_job"))).toBe(true)
        expect(yield* exists(snapshot(root, "cmr_stale"))).toBe(false)
      }),
    ),
  )

  it.live("removes a snapshot no running call or job refers to", () =>
    withSweep({ fullCodemode: true }, ({ store, root }) =>
      Effect.gen(function* () {
        yield* write(store, "cmr_stale")
        yield* age(snapshot(root, "cmr_stale"))
        yield* CodeModeSnapshotSweep.sweep()
        expect(yield* exists(snapshot(root, "cmr_stale"))).toBe(false)
      }),
    ),
  )

  it.live("removes a stale temporary file", () =>
    withSweep({ fullCodemode: true }, ({ root }) =>
      Effect.gen(function* () {
        yield* Effect.promise(() => mkdir(root, { recursive: true }))
        const temporary = path.join(root, "cmr_partial.tmp")
        yield* Effect.promise(() => writeFile(temporary, "partial"))
        yield* age(temporary)
        yield* CodeModeSnapshotSweep.sweep()
        expect(yield* exists(temporary)).toBe(false)
      }),
    ),
  )

  it.live("sweeps stale snapshots even with full_codemode off", () =>
    withSweep({ fullCodemode: false }, ({ store, root }) =>
      Effect.gen(function* () {
        yield* write(store, "cmr_stale")
        const temporary = path.join(root, "cmr_partial.tmp")
        yield* Effect.promise(() => writeFile(temporary, "partial"))
        yield* age(snapshot(root, "cmr_stale"))
        yield* age(temporary)
        yield* CodeModeSnapshotSweep.sweep()
        expect(yield* exists(snapshot(root, "cmr_stale"))).toBe(false)
        expect(yield* exists(temporary)).toBe(false)
      }),
    ),
  )
})
