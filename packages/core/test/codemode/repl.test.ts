import { describe, expect, spyOn } from "bun:test"
import { zstdCompressSync } from "node:zlib"
import path from "path"
import { TestClock } from "effect/testing"
import { CodeMode, Tool } from "@opencode/codemode"
import { Context, Duration, Effect, Exit, Fiber, Layer, Option, Result, Schema } from "effect"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeReplBlobRefTable, CodeModeReplBlobTable, CodeModeReplSessionTable } from "@opencode/core/codemode/sql"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { DatabaseBatch } from "@opencode/core/database/batch"
import { JobTable } from "@opencode/core/job/sql"
import { Database } from "@opencode/core/database/database"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { CallID, durablePhases, idempotent } from "@opencode/schema/tool"
import { eq } from "drizzle-orm"
import { makeDurableObjectStorage } from "../fixture/durable-object-storage"
import { tempGlobalLayer } from "../fixture/global"
import { tmpdirScoped } from "../fixture/tmpdir"
import { testEffect } from "../lib/effect"
import { permissionService } from "../lib/permission"
import { noToolCalls, toolIdentity } from "../lib/tool"

const it = testEffect(tempGlobalLayer)
const NOW = Date.parse("2026-12-05T12:00:00Z")
// Over session.trim()'s 16 KiB minimum, so a binding this big unloads after the next cell that doesn't use it.
const BIG = 64 * 1024

const makeDb = (layer = Database.layer()) =>
  Effect.gen(function* () {
    const ctx = yield* Layer.build(layer)
    const db = Context.get(ctx, Database.Service).db
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .run()
      .pipe(Effect.orDie)
    const insertSession = (id: Session.ID) =>
      db
        .insert(SessionTable)
        .values({
          id,
          project_id: Project.ID.global,
          slug: id,
          directory: "/project",
          version: "test",
          time_created: NOW,
          time_updated: NOW,
        })
        .run()
        .pipe(Effect.orDie)
    const insertMessage = (sessionID: Session.ID, id: SessionMessage.ID, seq: number) =>
      db
        .insert(SessionMessageTable)
        .values({
          id,
          session_id: sessionID,
          seq,
          type: "assistant",
          data: {} as never,
          time_created: NOW,
          time_updated: NOW,
        })
        .run()
        .pipe(Effect.orDie)
    const repl = yield* CodeModeRepl.make
    return { db, insertSession, insertMessage, repl }
  })

const setupDb = makeDb()

const makeToolRuntime = (extra?: Record<string, Tool.Tool<never>>) =>
  CodeMode.make({
    tools: {
      ping: Tool.make({
        description: "ping",
        input: Schema.Struct({ n: Schema.Number }),
        output: Schema.Struct({ out: Schema.Number }),
        execute: ({ n }) => Effect.succeed({ out: n + 1 }),
      }),
      ...extra,
    },
  })

describe("CodeModeRepl", () => {
  it.live("persists bindings across calls, unloads cold vars to SQLite blobs, and lazily restores after forget", () =>
    Effect.gen(function* () {
      const { db, insertSession, insertMessage, repl } = yield* setupDb
      const sid = Session.ID.make("ses_repl_1")
      const mid1 = SessionMessage.ID.make("msg_1")
      yield* insertSession(sid)
      yield* insertMessage(sid, mid1, 1)
      const rt = makeToolRuntime()

      const run = (runID: string, code: string, messageID = mid1, runtime = rt) =>
        Effect.gen(function* () {
          const empty = yield* repl.isEmpty(db, sid, "full:plain")
          const outcome = yield* repl
            .program({
              db,
              sessionID: sid,
              messageID,
              runID,
              runtime,
              extensions: [],
              modeKey: "full:plain",
              code,
              bindings: undefined,
            })
            .run()
          expect(outcome.ok).not.toBe("suspended")
          return { outcome: outcome as CodeMode.Result, empty }
        })

      // Cell 1 declares a big string + closure using a tool.
      const c1 = yield* run(
        "r1",
        "const old = 'x'.repeat(20000); const fn = async () => old.length + (await tools.ping({ n: 4 })).out; old.length",
      )
      expect(c1.outcome).toMatchObject({ ok: true, value: 20000 })

      // The next cells leave `old` and `fn` idle, so they spill into codemode_repl_blob.
      for (let i = 2; i <= 3; i++) {
        const res = yield* run(`r${i}`, `const v${i} = ${i}; v${i}`)
        expect(res.outcome).toMatchObject({ ok: true, value: i })
      }

      const blobs = yield* db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)
      const refs = yield* db
        .select()
        .from(CodeModeReplBlobRefTable)
        .where(eq(CodeModeReplBlobRefTable.session_id, sid))
        .all()
        .pipe(Effect.orDie)
      expect(blobs.length).toBeGreaterThan(0)
      expect(refs.length).toBe(blobs.length)

      // Simulate server restart by dropping warm in-memory interpreter.
      repl.forget(sid)
      const afterRestart = yield* run("r_after", "await fn()")
      expect(afterRestart.outcome).toMatchObject({ ok: true, value: 20005 })
      expect(afterRestart.empty).toBe(false)

      // Inventory change (new tool added on a new Runtime) keeps all REPL bindings alive!
      const rt2 = makeToolRuntime({
        pong: Tool.make({
          description: "pong",
          input: Schema.Struct({}),
          output: Schema.Struct({ ok: Schema.Boolean }),
          execute: () => Effect.succeed({ ok: true }),
        }),
      })
      const swapped = yield* run("r_swap", "[old.length, (await tools.pong({})).ok]", mid1, rt2)
      expect(swapped.outcome).toMatchObject({ ok: true, value: [20000, true] })
      expect(swapped.empty).toBe(false)

      // Fork shares blobs zero-copy and isolates subsequent mutations.
      const forkID = Session.ID.make("ses_repl_fork")
      yield* insertSession(forkID)
      yield* repl.fork(db, sid, forkID, 1)
      const blobsBeforeFork = blobs.length

      // Delete parent session; fork still owns the shared blobs!
      yield* repl.releaseSession(db, sid)
      const forkRow = yield* db
        .select()
        .from(CodeModeReplSessionTable)
        .where(eq(CodeModeReplSessionTable.session_id, forkID))
        .get()
        .pipe(Effect.orDie)
      expect(forkRow).toBeDefined()
      const forkRead = yield* repl
        .program({
          db,
          sessionID: forkID,
          messageID: undefined,
          runID: "rf1",
          runtime: rt2,
          extensions: [],
          modeKey: "full:plain",
          code: "v2 + old.length",
          bindings: undefined,
        })
        .run()
      expect(forkRead).toMatchObject({ ok: true, value: 20002 })
      expect(blobsBeforeFork).toBeGreaterThan(0)

      // Mid-history fork (before latest visible_seq) leaves the fork empty with zero copied blobs.
      const earlyForkID = Session.ID.make("ses_repl_early_fork")
      yield* insertSession(earlyForkID)
      yield* repl.fork(db, forkID, earlyForkID, -1)
      expect(yield* repl.isEmpty(db, earlyForkID, "full:plain")).toBe(true)
      const earlyRead = yield* repl
        .program({
          db,
          sessionID: earlyForkID,
          messageID: undefined,
          runID: "ref1",
          runtime: rt2,
          extensions: [],
          modeKey: "full:plain",
          code: "typeof old",
          bindings: undefined,
        })
        .run()
      expect(earlyRead).toMatchObject({ ok: true, value: "undefined" })

      // Revert past visible_seq deletes the row and all unreferenced blobs (idempotent on double revert).
      yield* repl.releaseFrom(db, forkID, 0)
      yield* repl.releaseFrom(db, forkID, 0)
      expect(yield* db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* repl.isEmpty(db, forkID, "full:plain")).toBe(true)
      const afterRevert = yield* repl
        .program({
          db,
          sessionID: forkID,
          messageID: undefined,
          runID: "rf_after_revert",
          runtime: rt2,
          extensions: [],
          modeKey: "full:plain",
          code: "typeof old",
          bindings: undefined,
        })
        .run()
      expect(afterRevert).toMatchObject({ ok: true, value: "undefined" })
      yield* repl.releaseSession(db, forkID)
      yield* repl.releaseSession(db, earlyForkID)
    }).pipe(Effect.scoped),
  )

  it.live("resets cleanly with a notice when modeKey changes and preserves per-cell inputs scoping", () =>
    Effect.gen(function* () {
      const { db, insertSession, repl } = yield* setupDb
      const sid = Session.ID.make("ses_repl_2")
      yield* insertSession(sid)
      const rt = makeToolRuntime()

      const r1 = yield* repl
        .program({
          db,
          sessionID: sid,
          messageID: undefined,
          runID: "a1",
          runtime: rt,
          extensions: [],
          modeKey: "full:plain",
          code: "const keep = inputs.text; keep",
          bindings: { inputs: { text: "hello" } },
        })
        .run()
      expect(r1).toMatchObject({ ok: true, value: "hello" })

      // Next cell sees `keep`, NOT `inputs`.
      const r2 = yield* repl
        .program({
          db,
          sessionID: sid,
          messageID: undefined,
          runID: "a2",
          runtime: rt,
          extensions: [],
          modeKey: "full:plain",
          code: "[keep, typeof inputs]",
          bindings: undefined,
        })
        .run()
      expect(r2).toMatchObject({ ok: true, value: ["hello", "undefined"] })

      // Mode key mismatch treats the row as empty and deletes the stale snapshot before the next execute.
      expect(yield* repl.isEmpty(db, sid, "full:agents")).toBe(true)
      const r3 = yield* repl
        .program({
          db,
          sessionID: sid,
          messageID: undefined,
          runID: "a3",
          runtime: rt,
          extensions: [],
          modeKey: "full:agents",
          code: "const fresh = 7; [typeof keep, fresh]",
          bindings: undefined,
        })
        .run()
      expect(r3).toMatchObject({ ok: true, value: ["undefined", 7] })

      repl.forget(sid)
      const r4 = yield* repl
        .program({
          db,
          sessionID: sid,
          messageID: undefined,
          runID: "a4",
          runtime: rt,
          extensions: [],
          modeKey: "full:agents",
          code: "fresh",
          bindings: undefined,
        })
        .run()
      expect(r4).toMatchObject({ ok: true, value: 7 })

      yield* repl.releaseSession(db, sid)
    }).pipe(Effect.scoped),
  )

  it.live("suspends and resumes mid-cell across a simulated handoff with staged blobs and unloaded vars", () =>
    Effect.gen(function* () {
      const { db, insertSession, repl } = yield* setupDb
      const sid = Session.ID.make("ses_repl_suspend")
      yield* insertSession(sid)
      const entered = Promise.withResolvers<void>()
      const gate = Promise.withResolvers<number>()
      const makeSuspendRuntime = (extra = false) =>
        CodeMode.make({
          tools: {
            waitNum: Tool.make({
              description: "idempotent wait",
              input: Schema.Struct({ add: Schema.Number }),
              output: Schema.Struct({ value: Schema.Number }),
              execute: Tool.idempotent((input) =>
                Effect.promise(async () => {
                  entered.resolve()
                  return { value: input.add + (await gate.promise) }
                }),
              ),
            }),
            ...(extra
              ? {
                  noop: Tool.make({
                    description: "extra",
                    input: Schema.Struct({}),
                    output: Schema.Struct({ ok: Schema.Boolean }),
                    execute: () => Effect.succeed({ ok: true }),
                  }),
                }
              : {}),
          },
        })

      const rt1 = makeSuspendRuntime(false)
      yield* repl
        .program({
          db,
          sessionID: sid,
          messageID: undefined,
          runID: "s_seed",
          runtime: rt1,
          extensions: [],
          modeKey: "full:plain",
          code: "const seed = 'z'.repeat(4096); seed.length",
          bindings: undefined,
        })
        .run()

      // Swap runtime right before starting the suspendable cell so `seed` is staged in pending blobs.
      const rt2 = makeSuspendRuntime(true)
      const prog = repl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "s_mid",
        runtime: rt2,
        extensions: [],
        modeKey: "full:plain",
        code: "const part = inputs.tag; const got = (await tools.waitNum({ add: 2 })).value; [part, got, seed.length]",
        bindings: { inputs: { tag: "hi" } },
      })
      const running = yield* Effect.forkChild(prog.run())
      yield* Effect.promise(() => entered.promise)
      const susp = yield* prog.suspend()
      expect(susp.ok).toBe("suspended")
      if (susp.ok !== "suspended") throw new Error("expected suspended")
      const bytes = CodeMode.toBytes(susp.state)
      expect(CodeModeRepl.isSuspendedSession(bytes)).toBe(true)
      yield* Fiber.await(running)

      // Resume on a brand-new runtime (simulating a fresh server process) and finish the cell.
      const rt3 = makeSuspendRuntime(true)
      const resumed = repl.resume({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "s_mid",
        runtime: rt3,
        extensions: [],
        modeKey: "full:plain",
        state: bytes,
      })
      gate.resolve(40)
      const done = yield* resumed.run()
      expect(done).toMatchObject({ ok: true, value: ["hi", 42, 4096] })

      // After restart, pre-suspend `seed` and post-resume `part`/`got` persist, while per-cell `inputs` is gone.
      repl.forget(sid)
      const after = yield* repl
        .program({
          db,
          sessionID: sid,
          messageID: undefined,
          runID: "s_after",
          runtime: rt3,
          extensions: [],
          modeKey: "full:plain",
          code: "[typeof inputs, part, got, seed.length]",
          bindings: undefined,
        })
        .run()
      expect(after).toMatchObject({ ok: true, value: ["undefined", "hi", 42, 4096] })
      expect(CodeModeTool.plain.repl).toBeUndefined()

      // Cleanup releases all blobs including the ones flushed during suspend.
      yield* repl.releaseSession(db, sid)
      const leftovers = yield* db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)
      expect(leftovers).toHaveLength(0)
    }).pipe(Effect.scoped),
  )

  it.live("requests an empty-REPL notice only after prior execute calls or compaction without repeating", () =>
    Effect.sync(() => {
      const checkpoint = { type: "compaction", status: "completed" } as unknown as SessionMessage.Info
      const emitted = {
        type: "synthetic",
        metadata: { notice: CodeModeRepl.NOTICE_KIND },
      } as unknown as SessionMessage.Info
      const priorExecute = {
        type: "assistant",
        content: [{ type: "tool", name: "execute", state: { status: "completed" } }],
      } as unknown as SessionMessage.Info

      expect(CodeModeRepl.needsEmptyNotice([])).toBe(false)
      expect(CodeModeRepl.needsEmptyNotice([checkpoint])).toBe(true)
      expect(CodeModeRepl.needsEmptyNotice([checkpoint, emitted])).toBe(false)
      expect(CodeModeRepl.needsEmptyNotice([checkpoint, emitted, priorExecute])).toBe(true)
    }),
  )

  it.effect(
    "evicts subagents faster than primary sessions via Clock fiber, drops idle entries on location teardown, and restores from SQLite",
    () =>
      Effect.gen(function* () {
        const { db, insertSession, repl } = yield* setupDb
        const primary = Session.ID.make("ses_evict_primary")
        const child = Session.ID.make("ses_evict_child")
        const other = Session.ID.make("ses_evict_other")
        const busy = Session.ID.make("ses_evict_busy")
        yield* Effect.all([insertSession(primary), insertSession(child), insertSession(other), insertSession(busy)])

        const locA = { directory: AbsolutePath.make("/project/a") }
        const locB = { directory: AbsolutePath.make("/project/b") }
        const rt = CodeMode.make({})
        const runCell = (
          sessionID: Session.ID,
          runID: string,
          code: string,
          opts?: { location?: typeof locA; subagent?: boolean },
        ) =>
          repl
            .program({
              db,
              sessionID,
              messageID: undefined,
              runID,
              runtime: rt,
              extensions: [],
              modeKey: "full:plain",
              location: opts?.location,
              subagent: opts?.subagent,
              code,
              bindings: undefined,
            })
            .run()

        try {
          yield* runCell(primary, "r1", "const val = 'primary'", { location: locA })
          yield* runCell(child, "r2", "const val = 'child'", { location: locA, subagent: true })
          yield* runCell(other, "r3", "const val = 'other'", { location: locB })
          expect(repl.isWarm(primary)).toBe(true)
          expect(repl.isWarm(child)).toBe(true)
          expect(repl.isWarm(other)).toBe(true)

          // Scoped Clock fiber automatically evicts the subagent after 5m while primary sessions stay warm.
          yield* TestClock.adjust("5 minutes")
          expect(repl.isWarm(child)).toBe(false)
          expect(repl.isWarm(primary)).toBe(true)
          expect(repl.isWarm(other)).toBe(true)

          // Evicted subagent restores losslessly from SQLite on next call.
          expect(yield* runCell(child, "r4", "val", { location: locA, subagent: true })).toMatchObject({
            ok: true,
            value: "child",
          })
          expect(repl.isWarm(child)).toBe(true)

          // Moving primary from locA to locB re-tags it so tearing down locA leaves it warm.
          yield* runCell(primary, "r5", "val", { location: locB })

          // Start a busy cell at locA and verify both forgetLocation and sweepIdle leave it alone.
          let release!: () => void
          const gate = new Promise<string>((resolve) => {
            release = () => resolve("done")
          })
          const busyRt = CodeMode.make({
            tools: {
              wait: Tool.make({
                description: "block",
                input: Schema.Struct({}),
                output: Schema.String,
                execute: () => Effect.promise(() => gate),
              }),
            },
          })
          const busyFiber = yield* repl
            .program({
              db,
              sessionID: busy,
              messageID: undefined,
              runID: "r_busy",
              runtime: busyRt,
              extensions: [],
              modeKey: "full:plain",
              location: locA,
              code: "const b = await tools.wait(); b",
              bindings: undefined,
            })
            .run()
            .pipe(Effect.forkChild)
          yield* Effect.yieldNow
          while (!repl.isWarm(busy)) yield* Effect.yieldNow

          // Tearing down locA (with trailing slash) evicts idle child at locA, keeps busy at locA and primary/other at locB.
          repl.forgetLocation({ directory: AbsolutePath.make("/project/a/") })
          expect(repl.isWarm(child)).toBe(false)
          expect(repl.isWarm(busy)).toBe(true)
          expect(repl.isWarm(primary)).toBe(true)
          expect(repl.isWarm(other)).toBe(true)

          // Scoped Clock fiber automatically evicts primary sessions after 30m; busy entry still skipped.
          yield* TestClock.adjust("30 minutes")
          expect(repl.isWarm(primary)).toBe(false)
          expect(repl.isWarm(other)).toBe(false)
          expect(repl.isWarm(busy)).toBe(true)

          release()
          expect(yield* Fiber.join(busyFiber)).toMatchObject({ ok: true, value: "done" })
          expect(yield* runCell(primary, "r6", "val", { location: locB })).toMatchObject({
            ok: true,
            value: "primary",
          })
        } finally {
          repl.forget(primary)
          repl.forget(child)
          repl.forget(other)
          repl.forget(busy)
        }
      }).pipe(Effect.scoped),
  )

  it.live("skips persisting an empty row on a zero-binding first cell", () =>
    Effect.gen(function* () {
      const { db, insertSession, repl } = yield* setupDb
      const sid = Session.ID.make("ses_empty_skip")
      yield* insertSession(sid)
      try {
        expect(
          yield* repl
            .program({
              db,
              sessionID: sid,
              messageID: undefined,
              runID: "empty_1",
              runtime: CodeMode.make({}),
              extensions: [],
              modeKey: "full:plain",
              code: "1 + 1",
              bindings: undefined,
            })
            .run(),
        ).toMatchObject({ ok: true, value: 2 })
        const row = yield* db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sid))
          .get()
          .pipe(Effect.orDie)
        expect(row).toBeUndefined()
      } finally {
        repl.forget(sid)
      }
    }).pipe(Effect.scoped),
  )

  it.live("keeps isEmpty read-only on mode mismatch and ignores non-REPL background markers", () =>
    Effect.gen(function* () {
      const { db, insertSession, insertMessage, repl } = yield* setupDb
      const sid = Session.ID.make("ses_readonly_empty")
      yield* insertSession(sid)
      const msg = SessionMessage.ID.create()
      yield* insertMessage(sid, msg, 12)
      try {
        repl.markBackground(sid, "non_repl_run")
        expect(repl.backgroundRuns(sid)).toEqual([])
        repl.unmarkBackground("non_repl_run")

        yield* repl
          .program({
            db,
            sessionID: sid,
            messageID: msg,
            runID: "seed",
            runtime: CodeMode.make({}),
            extensions: [],
            modeKey: "full:plain",
            code: "const base = 7",
            bindings: undefined,
          })
          .run()
        repl.forget(sid)
        expect(yield* repl.isEmpty(db, sid, "full:agents")).toBe(true)
        const row = yield* db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sid))
          .get()
          .pipe(Effect.orDie)
        expect(row?.visible_seq).toBe(12)
      } finally {
        repl.forget(sid)
      }
    }).pipe(Effect.scoped),
  )

  it.live("drops pre-discarded multi-cell siblings on resume without rewinding visible_seq", () =>
    Effect.gen(function* () {
      const { db, insertSession, insertMessage, repl } = yield* setupDb
      const sid = Session.ID.make("ses_pre_drop")
      yield* insertSession(sid)
      const msgHigh = SessionMessage.ID.create()
      const msgLow = SessionMessage.ID.create()
      yield* Effect.all([insertMessage(sid, msgHigh, 20), insertMessage(sid, msgLow, 5)])

      let releaseA!: () => void
      let releaseB!: () => void
      const startedA = Promise.withResolvers<void>()
      const startedB = Promise.withResolvers<void>()
      const gateA = new Promise<number>((resolve) => {
        releaseA = () => resolve(10)
      })
      const gateB = new Promise<number>((resolve) => {
        releaseB = () => resolve(20)
      })
      const suspRt = CodeMode.make({
        tools: {
          waitA: Tool.make({
            description: "wait A",
            input: Schema.Struct({}),
            output: Schema.Number,
            execute: Tool.idempotent(() => {
              startedA.resolve()
              return Effect.promise(() => gateA)
            }),
          }),
          waitB: Tool.make({
            description: "wait B",
            input: Schema.Struct({}),
            output: Schema.Number,
            execute: Tool.idempotent(() => {
              startedB.resolve()
              return Effect.promise(() => gateB)
            }),
          }),
        },
      })
      try {
        yield* repl
          .program({
            db,
            sessionID: sid,
            messageID: msgHigh,
            runID: "seed",
            runtime: suspRt,
            extensions: [],
            modeKey: "full:plain",
            code: "const base = 7",
            bindings: undefined,
          })
          .run()
        const progA = repl.program({
          db,
          sessionID: sid,
          messageID: undefined,
          runID: "run_a",
          runtime: suspRt,
          extensions: [],
          modeKey: "full:plain",
          code: "const a = await tools.waitA(); base + a",
          bindings: undefined,
        })
        const progB = repl.program({
          db,
          sessionID: sid,
          messageID: undefined,
          runID: "run_b",
          runtime: suspRt,
          extensions: [],
          modeKey: "full:plain",
          code: "const b = await tools.waitB(); base + b",
          bindings: undefined,
        })
        const fibA = yield* progA.run().pipe(Effect.forkChild)
        const fibB = yield* progB.run().pipe(Effect.forkChild)
        yield* Effect.promise(() => Promise.all([startedA.promise, startedB.promise]))
        const suspended = yield* progA.suspend()
        expect(suspended.ok).toBe("suspended")
        if (suspended.ok !== "suspended") return
        yield* Fiber.join(fibA)
        yield* Fiber.join(fibB)
        const snapBytes = CodeMode.toBytes(suspended.state)

        // Drop run_b before run_a resumes, simulating restart recovery ordering.
        repl.forget(sid)
        yield* repl.dropResumed(sid, "run_b", snapBytes)

        const resumeRt = CodeMode.make({
          tools: {
            waitA: Tool.make({
              description: "wait A",
              input: Schema.Struct({}),
              output: Schema.Number,
              execute: Tool.idempotent(() => Effect.succeed(10)),
            }),
            waitB: Tool.make({
              description: "wait B",
              input: Schema.Struct({}),
              output: Schema.Number,
              execute: Tool.idempotent(() => Effect.succeed(20)),
            }),
          },
        })
        const resumedA = yield* repl
          .resume({
            db,
            sessionID: sid,
            messageID: msgLow,
            runID: "run_a",
            runtime: resumeRt,
            extensions: [],
            modeKey: "full:plain",
            state: snapBytes,
          })
          .run()
        expect(resumedA).toMatchObject({ ok: true, value: 17 })

        const afterRow = yield* db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sid))
          .get()
          .pipe(Effect.orDie)
        expect(afterRow?.visible_seq).toBe(20)
        expect(repl.sweepIdle(Date.now() + CodeModeRepl.IDLE_TTL_MS + 100)).toBeGreaterThanOrEqual(1)
        expect(repl.isWarm(sid)).toBe(false)
      } finally {
        releaseA()
        releaseB()
        repl.forget(sid)
      }
    }).pipe(Effect.scoped),
  )

  it.live("provides an isolated empty globalThis per REPL session that persists across cells and SQLite restore", () =>
    Effect.gen(function* () {
      const setup = yield* setupDb
      const sidA = Session.ID.make("ses_gt_a")
      const sidB = Session.ID.make("ses_gt_b")
      const sidEmpty = Session.ID.make("ses_gt_empty")
      yield* Effect.all([setup.insertSession(sidA), setup.insertSession(sidB), setup.insertSession(sidEmpty)])
      const rt = CodeMode.make({})
      const run = (sessionID: Session.ID, runID: string, code: string) =>
        setup.repl
          .program({
            db: setup.db,
            sessionID,
            messageID: undefined,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()

      try {
        // Untouched 1-shot cell still skips empty-cell-1 persistence.
        expect(yield* run(sidEmpty, "e1", "return 1 + 1")).toMatchObject({ ok: true, value: 2 })
        const emptyRow = yield* setup.db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sidEmpty))
          .get()
          .pipe(Effect.orDie)
        expect(emptyRow).toBeUndefined()
        setup.repl.forget(sidEmpty)
        expect(yield* setup.repl.isEmpty(setup.db, sidEmpty, "full:plain")).toBe(true)

        // Cell 1 with only globalThis mutations (no top-level declarations) still persists.
        expect(yield* run(sidA, "a1", "const initial = Object.keys(globalThis); return initial")).toMatchObject({
          ok: true,
          value: [],
        })
        expect(
          yield* run(sidB, "b1", "globalThis.x = 42; globalThis.fn = (n) => n * 2; return globalThis.x"),
        ).toMatchObject({ ok: true, value: 42 })
        const bRow = yield* setup.db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sidB))
          .get()
          .pipe(Effect.orDie)
        expect(bRow).toBeDefined()

        // Isolated across sessions, and bare names reach its properties in later cells.
        expect(yield* run(sidA, "a2", "[Object.keys(globalThis), typeof x]")).toMatchObject({
          ok: true,
          value: [[], "undefined"],
        })
        expect(
          yield* run(sidB, "b2", "[globalThis.x, globalThis.fn(21), Object.keys(globalThis), typeof x, fn(x)]"),
        ).toMatchObject({ ok: true, value: [42, 42, ["x", "fn"], "number", 84] })

        // Warm eviction + SQLite restore preserves both data and guest closures.
        setup.repl.forget(sidB)
        expect(setup.repl.isWarm(sidB)).toBe(false)
        expect(yield* setup.repl.isEmpty(setup.db, sidB, "full:plain")).toBe(false)
        expect(yield* run(sidB, "b3", "[globalThis.x, globalThis.fn(10), Object.keys(globalThis)]")).toMatchObject({
          ok: true,
          value: [42, 20, ["x", "fn"]],
        })

        // A big globalThis spills to the blob store once a cell leaves it idle, and faults back in.
        yield* run(sidB, "b_pad", `globalThis.pad = "g".repeat(${BIG})`)
        yield* run(sidB, "b_idle", "1")
        const blobs = yield* setup.db
          .select()
          .from(CodeModeReplBlobRefTable)
          .where(eq(CodeModeReplBlobRefTable.session_id, sidB))
          .all()
          .pipe(Effect.orDie)
        expect(blobs.length).toBeGreaterThan(0)
        setup.repl.forget(sidB)
        expect(yield* run(sidB, "b_fault", "[globalThis.x, globalThis.fn(5)]")).toMatchObject({
          ok: true,
          value: [42, 10],
        })
      } finally {
        setup.repl.forget(sidA)
        setup.repl.forget(sidB)
        setup.repl.forget(sidEmpty)
      }
    }).pipe(Effect.scoped),
  )

  it.live("persists globalThis values and closures across suspend and resume", () =>
    Effect.gen(function* () {
      const setup = yield* setupDb
      const sid = Session.ID.make("ses_gt_suspend")
      yield* setup.insertSession(sid)
      const entered = Promise.withResolvers<void>()
      const gate = Promise.withResolvers<number>()
      const makeSuspendRuntime = () =>
        CodeMode.make({
          tools: {
            waitNum: Tool.make({
              description: "wait",
              input: Schema.Struct({}),
              output: Schema.Number,
              execute: Tool.idempotent(() =>
                Effect.promise(async () => {
                  entered.resolve()
                  return await gate.promise
                }),
              ),
            }),
          },
        })

      try {
        const rt1 = makeSuspendRuntime()
        expect(
          yield* setup.repl
            .program({
              db: setup.db,
              sessionID: sid,
              messageID: undefined,
              runID: "gt_seed",
              runtime: rt1,
              extensions: [],
              modeKey: "full:plain",
              code: "globalThis.x = 42; globalThis.fn = (n) => n * 2",
              bindings: undefined,
            })
            .run(),
        ).toMatchObject({ ok: true })

        const prog = setup.repl.program({
          db: setup.db,
          sessionID: sid,
          messageID: undefined,
          runID: "gt_mid",
          runtime: rt1,
          extensions: [],
          modeKey: "full:plain",
          code: "globalThis.mid = await tools.waitNum({}); return [globalThis.x, globalThis.fn(globalThis.mid)]",
          bindings: undefined,
        })
        const fiber = yield* prog.run().pipe(Effect.forkChild)
        yield* Effect.promise(() => entered.promise)
        const suspended = yield* prog.suspend()
        expect(suspended.ok).toBe("suspended")
        if (suspended.ok !== "suspended") return
        yield* Fiber.join(fiber)

        setup.repl.forget(sid)
        gate.resolve(7)
        const rt2 = makeSuspendRuntime()
        expect(
          yield* setup.repl
            .resume({
              db: setup.db,
              sessionID: sid,
              messageID: undefined,
              runID: "gt_mid",
              runtime: rt2,
              extensions: [],
              modeKey: "full:plain",
              state: CodeMode.toBytes(suspended.state),
            })
            .run(),
        ).toMatchObject({ ok: true, value: [42, 14] })

        expect(
          yield* setup.repl
            .program({
              db: setup.db,
              sessionID: sid,
              messageID: undefined,
              runID: "gt_after",
              runtime: rt2,
              extensions: [],
              modeKey: "full:plain",
              code: "Object.keys(globalThis)",
              bindings: undefined,
            })
            .run(),
        ).toMatchObject({ ok: true, value: ["x", "fn", "mid"] })
      } finally {
        gate.resolve(0)
        setup.repl.forget(sid)
      }
    }).pipe(Effect.scoped),
  )

  it.live("restores a trimmed globalThis on the first execute of a cold process, and keeps working warm", () =>
    Effect.gen(function* () {
      const file = path.join((yield* tmpdirScoped()).path, "opencode.db")
      const setup = yield* makeDb(Database.layer({ path: file }))
      const sid = Session.ID.make("ses_gt_cold")
      yield* setup.insertSession(sid)
      const rt = CodeMode.make({})
      const run = (runID: string, code: string) =>
        setup.repl
          .program({
            db: setup.db,
            sessionID: sid,
            messageID: undefined,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()

      // Warm: the process is warmed up and the interpreter stays cached between cells.
      yield* CodeMode.warmup
      expect(yield* run("w1", `globalThis.n = 1; globalThis.pages = "p".repeat(${BIG})`)).toMatchObject({ ok: true })
      expect(yield* run("w2", "n += 1; [n, typeof missing]")).toMatchObject({ ok: true, value: [2, "undefined"] })
      // A cell that leaves the big globalThis idle unloads it to a blob before the session is saved.
      expect(yield* run("w3", "1")).toMatchObject({ ok: true, value: 1 })
      const refs = yield* setup.db
        .select()
        .from(CodeModeReplBlobRefTable)
        .where(eq(CodeModeReplBlobRefTable.session_id, sid))
        .all()
        .pipe(Effect.orDie)
      expect(refs.length).toBe(1)
      setup.repl.forget(sid)

      // Cold: a fresh process restores the session and its first cell misses, reads and writes the unloaded globalThis.
      // psychoscript 0.17.0 spun forever here, so the child gets a deadline the test outlives.
      const child = Bun.spawn(
        [
          process.execPath,
          path.join(import.meta.dir, "../fixture/repl-cold-worker.ts"),
          JSON.stringify({
            db: file,
            sessionID: sid,
            code: "[typeof missing, globalThis.n += 1, n, pages.length, Object.keys(globalThis)]",
          }),
        ],
        { stdout: "pipe", stderr: "pipe", timeout: 20_000 },
      )
      const [stdout, stderr, code] = yield* Effect.promise(() =>
        Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]),
      )
      expect({ code, stderr, signal: child.signalCode }).toEqual({ code: 0, stderr: "", signal: null })
      expect(JSON.parse(stdout)).toMatchObject({ ok: true, value: ["undefined", 3, 3, BIG, ["n", "pages"]] })

      // The cold cell's write was saved: this process restores it.
      expect(yield* run("w4", "[n, globalThis.n]")).toMatchObject({ ok: true, value: [3, 3] })
      setup.repl.forget(sid)
    }).pipe(Effect.scoped),
  )
  it.live("restores a persisted snapshot saved outside the REPL with its globalThis", () =>
    Effect.gen(function* () {
      const setup = yield* setupDb
      const sid = Session.ID.make("ses_gt_legacy")
      yield* setup.insertSession(sid)
      const rt = CodeMode.make({})
      const legacy = rt.experimental.session()
      yield* legacy.eval("const prior = 9")
      const snap = yield* legacy.save()
      const raw = CodeMode.toBytes(snap)

      yield* setup.db
        .insert(CodeModeReplSessionTable)
        .values({
          session_id: sid,
          visible_seq: 1,
          root_blob: zstdCompressSync(raw),
          bytes: raw.byteLength,
          metadata: { mode: "full:plain", build: snap.header.build },
          time_updated: NOW,
        })
        .run()
        .pipe(Effect.orDie)

      try {
        expect(
          yield* setup.repl
            .program({
              db: setup.db,
              sessionID: sid,
              messageID: undefined,
              runID: "legacy_1",
              runtime: rt,
              extensions: [],
              modeKey: "full:plain",
              code: "globalThis.added = prior + 1; [prior, added, Object.keys(globalThis)]",
              bindings: undefined,
            })
            .run(),
        ).toMatchObject({ ok: true, value: [9, 10, ["added"]] })
      } finally {
        setup.repl.forget(sid)
      }
    }).pipe(Effect.scoped),
  )

  it.effect("skips rewriting persisted snapshot on compile-time ParseError without dropping prior state", () =>
    Effect.gen(function* () {
      const setup = yield* setupDb
      const sid = Session.ID.make("ses_repl_parse_skip")
      const freshSid = Session.ID.make("ses_repl_parse_fresh")
      const mid1 = SessionMessage.ID.make("msg_parse_1")
      const mid2 = SessionMessage.ID.make("msg_parse_2")
      yield* Effect.all([
        setup.insertSession(sid),
        setup.insertSession(freshSid),
        setup.insertMessage(sid, mid1, 1),
        setup.insertMessage(sid, mid2, 2),
      ])
      const rt = CodeMode.make({})
      const run = (sessionID: Session.ID, runID: string, code: string, messageID?: SessionMessage.ID) =>
        setup.repl
          .program({
            db: setup.db,
            sessionID,
            messageID,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()

      try {
        expect(yield* run(freshSid, "f1", "const broken = (")).toMatchObject({
          ok: false,
          error: { kind: "ParseError" },
        })
        const freshRow = yield* setup.db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, freshSid))
          .get()
          .pipe(Effect.orDie)
        expect(freshRow).toBeUndefined()

        expect(yield* run(sid, "r1", "let x = 1; x", mid1)).toMatchObject({ ok: true, value: 1 })
        const before = yield* setup.db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sid))
          .get()
          .pipe(Effect.orDie)
        expect(before?.visible_seq).toBe(1)

        yield* TestClock.adjust("5 seconds")
        expect(yield* run(sid, "r2", "x = 99; const broken = (", mid2)).toMatchObject({
          ok: false,
          error: { kind: "ParseError" },
        })
        const after = yield* setup.db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sid))
          .get()
          .pipe(Effect.orDie)
        expect(after?.visible_seq).toBe(1)
        expect(after?.time_updated).toBe(before?.time_updated)
        expect(Buffer.compare(after!.root_blob, before!.root_blob)).toBe(0)

        setup.repl.forget(sid)
        expect(yield* run(sid, "r3", "x", mid1)).toMatchObject({ ok: true, value: 1 })
      } finally {
        setup.repl.forget(sid)
        setup.repl.forget(freshSid)
      }
    }).pipe(Effect.scoped),
  )

  it.effect("still persists mutations made before a runtime SyntaxError", () =>
    Effect.gen(function* () {
      const setup = yield* setupDb
      const sid = Session.ID.make("ses_repl_runtime_syntax")
      const mid1 = SessionMessage.ID.make("msg_rt_syntax_1")
      const mid2 = SessionMessage.ID.make("msg_rt_syntax_2")
      yield* Effect.all([
        setup.insertSession(sid),
        setup.insertMessage(sid, mid1, 1),
        setup.insertMessage(sid, mid2, 2),
      ])
      const rt = CodeMode.make({})
      const run = (runID: string, code: string, messageID: SessionMessage.ID) =>
        setup.repl
          .program({
            db: setup.db,
            sessionID: sid,
            messageID,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()

      try {
        expect(yield* run("r1", "let x = 1; x", mid1)).toMatchObject({ ok: true, value: 1 })
        const failed = yield* run("r2", 'x = 2; JSON.parse("{")', mid2)
        expect(failed).toMatchObject({ ok: false, error: { kind: "ExecutionFailure" } })

        const row = yield* setup.db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sid))
          .get()
          .pipe(Effect.orDie)
        expect(row?.visible_seq).toBe(2)

        setup.repl.forget(sid)
        expect(yield* run("r3", "x", mid2)).toMatchObject({ ok: true, value: 2 })
      } finally {
        setup.repl.forget(sid)
      }
    }).pipe(Effect.scoped),
  )
  const setupFaultDb = Effect.gen(function* () {
    const inner = makeDurableObjectStorage()
    let failSql: ((query: string) => Error | undefined) | undefined
    let failTx: Error | undefined
    const storage = {
      ...inner,
      sql: {
        exec(query: string, ...bindings: Array<unknown>) {
          const err = failSql?.(query)
          if (err !== undefined) throw err
          return inner.sql.exec(query, ...bindings)
        },
      },
      transaction<T>(closure: (txn: { rollback(): void }) => Promise<T>): Promise<T> {
        return failTx !== undefined ? Promise.reject(failTx) : inner.transaction(closure)
      },
    }
    const base = yield* makeDb(Database.layerFromClient.pipe(Layer.provide(sqliteLayer({ storage }))))
    const defaultRuntime = CodeMode.make({})
    const prog = (
      sid: Session.ID,
      runID: string,
      code: string,
      opts?: { runtime?: CodeMode.Runtime<never>; messageID?: SessionMessage.ID; db?: typeof base.db | undefined },
    ) =>
      base.repl.program({
        db: opts && "db" in opts ? opts.db : base.db,
        sessionID: sid,
        messageID: opts?.messageID,
        runID,
        runtime: opts?.runtime ?? defaultRuntime,
        extensions: [],
        modeKey: "full:plain",
        code,
        bindings: undefined,
      })
    return {
      ...base,
      prog,
      setFailSql: (fn: typeof failSql) => (failSql = fn),
      setFailTx: (err: Error | undefined) => (failTx = err),
    }
  })

  it.live("keeps persisted REPL state on transient blob SELECT errors during fault-in", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_transient_read")
      const size = BIG
      yield* fx.insertSession(sid)
      yield* fx.prog(sid, "seed", `const big = "x".repeat(${size}); const keep = 99; keep`).run()
      yield* fx.prog(sid, "idle", "keep").run()
      fx.repl.forget(sid)

      fx.setFailSql((q) =>
        /^select\b.*from\s+"codemode_repl_blob"(?:\s|$)/i.test(q) ? new Error("SQLITE_BUSY") : undefined,
      )
      const failed = yield* fx.prog(sid, "fault_fail", "big.length").run()
      fx.setFailSql(undefined)
      expect(failed).toMatchObject({ ok: false })
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(1)
      expect(yield* fx.prog(sid, "fault_ok", "[keep, big.length]").run()).toMatchObject({ ok: true, value: [99, size] })
    }).pipe(Effect.scoped),
  )

  // Holds the next Bun.zstdCompress or Bun.zstdDecompress call until released, so a test can act mid-call.
  const holdZstd = (name: "zstdCompress" | "zstdDecompress") => {
    const original = Bun[name]
    const entered = Promise.withResolvers<void>()
    const release = Promise.withResolvers<void>()
    const spy = spyOn(Bun, name).mockImplementationOnce(async (...args: Parameters<typeof original>) => {
      entered.resolve()
      await release.promise
      return original(...(args as [Uint8Array]))
    })
    return {
      entered: Effect.promise(() => entered.promise),
      release: () => release.resolve(),
      restore: Effect.sync(() => {
        release.resolve()
        spy.mockRestore()
      }),
    }
  }

  it.live("keeps a committing REPL warm while its snapshot is compressing", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_slow_compress")
      yield* fx.insertSession(sid)
      yield* fx.prog(sid, "seed", "const x = 1; x").run()
      const held = holdZstd("zstdCompress")
      yield* Effect.gen(function* () {
        const running = yield* fx
          .prog(sid, "slow", "const y = 2; y")
          .run()
          .pipe(Effect.forkChild({ startImmediately: true }))
        yield* held.entered
        expect(fx.repl.sweepIdle(Number.MAX_SAFE_INTEGER)).toBe(0)
        expect(fx.repl.isWarm(sid)).toBe(true)
        held.release()
        expect(yield* Fiber.join(running)).toMatchObject({ ok: true, value: 2 })
      }).pipe(Effect.ensuring(held.restore))
      fx.repl.forget(sid)
      expect(yield* fx.prog(sid, "cold", "[x, y]").run()).toMatchObject({ ok: true, value: [1, 2] })
    }).pipe(Effect.scoped),
  )

  it.live("doesn't recreate a REPL row released while its snapshot was compressing", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_release_compress")
      yield* fx.insertSession(sid)
      yield* fx.prog(sid, "seed", "const x = 1; x").run()
      const held = holdZstd("zstdCompress")
      yield* Effect.gen(function* () {
        const running = yield* fx
          .prog(sid, "slow", "const y = 2; y")
          .run()
          .pipe(Effect.forkChild({ startImmediately: true }))
        yield* held.entered
        yield* fx.repl.releaseFrom(fx.db, sid, 0)
        held.release()
        expect(yield* Fiber.join(running)).toMatchObject({ ok: true, value: 2 })
      }).pipe(Effect.ensuring(held.restore))
      const row = yield* fx.db
        .select()
        .from(CodeModeReplSessionTable)
        .where(eq(CodeModeReplSessionTable.session_id, sid))
        .get()
        .pipe(Effect.orDie)
      expect(row).toBeUndefined()
    }).pipe(Effect.scoped),
  )

  it.live("doesn't revive a REPL released while its saved state was decompressing", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_release_restore")
      yield* fx.insertSession(sid)
      yield* fx.prog(sid, "seed", "const x = 1; x").run()
      fx.repl.forget(sid)
      const held = holdZstd("zstdDecompress")
      const result = yield* Effect.gen(function* () {
        const running = yield* fx
          .prog(sid, "cold", "x")
          .run()
          .pipe(Effect.result, Effect.forkChild({ startImmediately: true }))
        yield* held.entered
        yield* fx.repl.releaseFrom(fx.db, sid, 0)
        held.release()
        return yield* Fiber.join(running)
      }).pipe(Effect.ensuring(held.restore))
      expect(Result.isFailure(result) && result.failure.message).toContain(
        "was reset while its saved state was loading",
      )
      expect(yield* fx.prog(sid, "after", "typeof x").run()).toMatchObject({ ok: true, value: "undefined" })
    }).pipe(Effect.scoped),
  )

  it.live("doesn't revive a REPL released while a runtime swap was unloading it", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_release_swap")
      yield* fx.insertSession(sid)
      yield* fx.prog(sid, "seed", 'const s = "x".repeat(4096); s.length', { runtime: CodeMode.make({}) }).run()
      const held = holdZstd("zstdCompress")
      const result = yield* Effect.gen(function* () {
        const running = yield* fx
          .prog(sid, "swap", "s.length", { runtime: CodeMode.make({}) })
          .run()
          .pipe(Effect.result, Effect.forkChild({ startImmediately: true }))
        yield* held.entered
        yield* fx.repl.releaseFrom(fx.db, sid, 0)
        held.release()
        return yield* Fiber.join(running)
      }).pipe(Effect.ensuring(held.restore))
      expect(Result.isFailure(result) && result.failure.message).toContain(
        "was reset while its saved state was loading",
      )
      expect(yield* fx.prog(sid, "after", "typeof s").run()).toMatchObject({ ok: true, value: "undefined" })
    }).pipe(Effect.scoped),
  )

  it.live("keeps a REPL row that replaced an unreadable one while it was decompressing", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_replace_restore")
      const source = Session.ID.make("ses_repl_replace_source")
      yield* fx.insertSession(sid)
      yield* fx.insertSession(source)
      yield* fx.prog(sid, "seed", "const x = 1; x").run()
      yield* fx.prog(source, "seed", "const x = 2; x").run()
      fx.repl.forget(sid)
      fx.repl.forget(source)
      yield* fx.db
        .update(CodeModeReplSessionTable)
        .set({ root_blob: Buffer.from("not zstd") })
        .where(eq(CodeModeReplSessionTable.session_id, sid))
        .run()
        .pipe(Effect.orDie)
      const held = holdZstd("zstdDecompress")
      const result = yield* Effect.gen(function* () {
        const running = yield* fx
          .prog(sid, "cold", "x")
          .run()
          .pipe(Effect.result, Effect.forkChild({ startImmediately: true }))
        yield* held.entered
        yield* fx.repl.fork(fx.db, source, sid, Number.MAX_SAFE_INTEGER)
        held.release()
        return yield* Fiber.join(running)
      }).pipe(Effect.ensuring(held.restore))
      expect(Result.isFailure(result) && result.failure.message).toContain(
        "was reset while its saved state was loading",
      )
      expect(yield* fx.prog(sid, "after", "x").run()).toMatchObject({ ok: true, value: 2 })
    }).pipe(Effect.scoped),
  )

  const badBlobs = [
    { name: "is undecodable", error: "Unreadable REPL blob", data: () => Buffer.from("not zstd") },
    {
      name: "decodes to other bytes",
      error: "Unreadable REPL blob",
      data: () => zstdCompressSync(Buffer.from("junk")),
    },
    { name: "is missing", error: "Missing REPL blob", data: () => undefined },
  ]
  for (const bad of badBlobs) {
    it.live(`keeps persisted REPL state when a blob ${bad.name} during fault-in`, () =>
      Effect.gen(function* () {
        const fx = yield* setupFaultDb
        const sid = Session.ID.make(`ses_repl_bad_blob_${bad.name.replaceAll(" ", "_")}`)
        yield* fx.insertSession(sid)
        yield* fx.prog(sid, "seed", `const big = "x".repeat(${BIG}); const keep = 99; keep`).run()
        yield* fx.prog(sid, "idle", "keep").run()
        fx.repl.forget(sid)
        const blobs = yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)
        expect(blobs).toHaveLength(1)
        const hash = blobs[0]!.hash
        const data = bad.data()
        yield* data === undefined
          ? fx.db.delete(CodeModeReplBlobTable).where(eq(CodeModeReplBlobTable.hash, hash)).run().pipe(Effect.orDie)
          : fx.db
              .update(CodeModeReplBlobTable)
              .set({ data })
              .where(eq(CodeModeReplBlobTable.hash, hash))
              .run()
              .pipe(Effect.orDie)

        const failed = yield* fx.prog(sid, "fault", "big.length").run()
        expect(failed).toMatchObject({ ok: false })
        if (failed.ok !== false) return
        expect(failed.error.message).toContain(`${bad.error} ${hash}`)
        expect(failed.error.message).toContain("under a new name")
        expect(yield* fx.prog(sid, "after", "keep").run()).toMatchObject({ ok: true, value: 99 })
        const row = yield* fx.db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, sid))
          .get()
          .pipe(Effect.orDie)
        expect(row).toBeDefined()
      }).pipe(Effect.scoped),
    )
  }

  it.effect("keeps dirty state on save failure and batches >100 SQLite params", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_batch_limit")
      const count = 105
      const msgIDs = Array.from({ length: count }, (_, i) => SessionMessage.ID.make(`msg_batch_${i + 1}`))
      yield* fx.insertSession(sid)
      for (const batch of DatabaseBatch.insertBatches(
        SessionMessageTable,
        msgIDs.map((id, i) => ({
          id,
          session_id: sid,
          seq: i + 1,
          type: "assistant" as const,
          data: {} as never,
          time_created: NOW,
          time_updated: NOW,
        })),
      )) {
        yield* fx.db.insert(SessionMessageTable).values(batch).run().pipe(Effect.orDie)
      }
      yield* fx.prog(sid, "seed", "let n = 0; n").run()
      const stale = Array.from({ length: count }, (_, i) => ({
        hash: `stale_${i}`,
        bytes: 1,
        data: zstdCompressSync(Buffer.from("x")),
      }))
      for (const batch of DatabaseBatch.batches(stale, 3))
        yield* fx.db.insert(CodeModeReplBlobTable).values(batch).run().pipe(Effect.orDie)
      for (const batch of DatabaseBatch.batches(stale, 2))
        yield* fx.db
          .insert(CodeModeReplBlobRefTable)
          .values(batch.map((b) => ({ session_id: sid, hash: b.hash })))
          .run()
          .pipe(Effect.orDie)
      fx.repl.forget(sid)

      fx.setFailTx(new Error("SQLITE_BUSY"))
      for (let i = 0; i < count; i++) yield* fx.prog(sid, `b_${i}`, "++n", { messageID: msgIDs[i] }).run()
      fx.setFailTx(undefined)

      // ParseError doesn't mark dirty; commit only flushes because dirty + pendingMessageIDs stayed set.
      yield* fx.prog(sid, "flush", "const broken = (").run()
      const row = yield* fx.db
        .select()
        .from(CodeModeReplSessionTable)
        .where(eq(CodeModeReplSessionTable.session_id, sid))
        .get()
        .pipe(Effect.orDie)
      expect(row?.visible_seq).toBe(count)
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
    }).pipe(Effect.scoped),
  )

  it.live("does not re-cache a suspended VM when post-suspend blob flush fails", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_suspend_flush_fail")
      const entered = Promise.withResolvers<void>()
      const gate = Promise.withResolvers<string>()
      const runtime = makeToolRuntime({
        wait: Tool.make({
          description: "wait",
          input: Schema.Struct({}),
          output: Schema.String,
          execute: Tool.idempotent(() => Effect.promise(() => (entered.resolve(), gate.promise))),
        }),
      })
      yield* fx.insertSession(sid)
      yield* fx.prog(sid, "base", "const base = 10; base", { runtime }).run()
      fx.setFailTx(new Error("SQLITE_BUSY"))
      yield* fx.prog(sid, "stage", `const big = "z".repeat(${BIG})`, { runtime }).run()
      yield* fx.prog(sid, "idle", "base", { runtime }).run()

      const p = fx.prog(sid, "blocked", "await tools.wait({})", { runtime })
      const fiber = yield* p.run().pipe(Effect.exit, Effect.forkChild)
      yield* Effect.promise(() => entered.promise)
      expect(Exit.isFailure(yield* p.suspend().pipe(Effect.exit))).toBe(true)
      expect(fx.repl.isWarm(sid)).toBe(false)

      gate.resolve("ok")
      yield* Fiber.join(fiber)
      fx.setFailTx(undefined)
      expect(yield* fx.prog(sid, "recover", "base", { runtime }).run()).toMatchObject({ ok: true, value: 10 })
    }).pipe(Effect.scoped),
  )

  it.live("fork overwrite prunes prior refs and a warm session whose cells declared nothing is not empty", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const [src, dst, empty] = [
        Session.ID.make("ses_fork_a"),
        Session.ID.make("ses_fork_b"),
        Session.ID.make("ses_empty"),
      ]
      const size = BIG
      yield* Effect.all([fx.insertSession(src), fx.insertSession(dst), fx.insertSession(empty)])
      yield* fx.prog(src, "s1", `const s = "a".repeat(${size})`).run()
      yield* fx.prog(src, "s2", "1").run()
      yield* fx.prog(dst, "d1", `const d = "b".repeat(${size})`).run()
      yield* fx.prog(dst, "d2", "1").run()
      yield* fx.repl.fork(fx.db, src, dst, 0)
      yield* fx.repl.fork(fx.db, src, src, 0)
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(1)

      yield* fx.prog(empty, "e1", "1 + 1").run()
      expect(yield* fx.repl.isEmpty(fx.db, empty, "full:plain")).toBe(false)
    }).pipe(Effect.scoped),
  )

  it.live("hands off two suspended cells and resumes both on a fresh REPL", () =>
    Effect.gen(function* () {
      const { db, insertSession, repl } = yield* setupDb
      const sid = Session.ID.make("ses_repl_handoff_pair")
      yield* insertSession(sid)
      const snapshots = yield* CodeModeSnapshots.Service
      const entered = [Promise.withResolvers<void>(), Promise.withResolvers<void>()]
      let resumed = false
      const Value = Schema.Struct({ value: Schema.Number })
      const slow = {
        name: "slow",
        description: "slow",
        input: Value,
        options: { codemode: true },
        execute: idempotent(() => Effect.never),
      }
      const phases = (service: CodeModeRepl.Interface) =>
        durablePhases(
          CodeModeTool.create({
            inventory: { tools: new Map([["slow", slow]]) },
            mode: { full: true, agents: false, repl: true },
            // A cell's first call waits for good; the call run again on resume answers.
            executeTool: (_name, _tool, input) => {
              const { value } = Schema.decodeUnknownSync(Value)(input)
              if (resumed) return Effect.succeed({ output: { value: value + 10 } })
              entered[value]!.resolve()
              return Effect.never
            },
            permission: permissionService({ assert: () => Effect.void }),
            db,
            repl: service,
          }).execute,
        )!
      const context = (id: string) => ({
        ...toolIdentity,
        sessionID: sid,
        id: CallID.make(id),
        progress: () => Effect.void,
        tool: noToolCalls,
      })
      const first = phases(repl)
      const a = yield* first.start({ code: "const a = (await tools.slow({ value: 0 })).value; a" }, context("call_a"))
      const b = yield* first.start({ code: "const b = (await tools.slow({ value: 1 })).value; b" }, context("call_b"))
      yield* Effect.promise(() => Promise.all(entered.map((item) => item.promise)))
      const runIDs = [a, b].map((data) => (data as { readonly runID: string }).runID)
      expect(yield* CodeModeTool.suspend(runIDs[0]!)).toBe(true)
      for (const runID of runIDs) expect(Option.isSome(yield* snapshots.read(runID))).toBe(true)

      repl.forget(sid)
      resumed = true
      const second = phases(yield* CodeModeRepl.make)
      const done = yield* Effect.all([second.wait(a, context("call_a")), second.wait(b, context("call_b"))], {
        concurrency: "unbounded",
      })
      expect(done.map((item) => item.output)).toMatchObject([{ output: "10" }, { output: "11" }])
      const after = yield* second.start({ code: "[a, b].join()" }, context("call_after"))
      expect((yield* second.wait(after, context("call_after"))).output).toMatchObject({ output: "10,11" })
    }).pipe(Effect.provide(CodeModeSnapshots.memoryLayer), Effect.scoped),
  )

  it.live("keeps the saved refs when a save fails and publishes old and new ones on the retry", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_publish_retry")
      yield* fx.insertSession(sid)
      const refs = fx.db
        .select()
        .from(CodeModeReplBlobRefTable)
        .all()
        .pipe(
          Effect.orDie,
          Effect.map((rows) => rows.map((row) => row.hash)),
        )
      yield* fx.prog(sid, "a", `const a = "a".repeat(${BIG})`).run()
      yield* fx.prog(sid, "b", `const b = "b".repeat(${BIG})`).run()
      const saved = yield* refs
      expect(saved).toHaveLength(1)
      // This cell leaves `b` idle too, but the save that would add its ref fails.
      fx.setFailTx(new Error("SQLITE_BUSY"))
      yield* fx.prog(sid, "n", "const n = 1").run()
      fx.setFailTx(undefined)
      expect(yield* refs).toEqual(saved)
      yield* fx.prog(sid, "retry", "n").run()
      const retried = yield* refs
      expect(retried).toHaveLength(2)
      expect(retried).toEqual(expect.arrayContaining(saved))
      fx.repl.forget(sid)
      expect(yield* fx.prog(sid, "after", "[a.length, b.length, n]").run()).toMatchObject({
        ok: true,
        value: [BIG, BIG, 1],
      })
    }).pipe(Effect.scoped),
  )

  it.live("prunes old and idle oversized persisted REPL state while keeping fresh state", () =>
    Effect.gen(function* () {
      const fx = yield* setupDb
      const stale = Session.ID.make("ses_retention_stale")
      const fresh = Session.ID.make("ses_retention_fresh")
      const oversized = Session.ID.make("ses_retention_oversized")
      const recent = Session.ID.make("ses_retention_recent")
      yield* Effect.all([
        fx.insertSession(stale),
        fx.insertSession(fresh),
        fx.insertSession(oversized),
        fx.insertSession(recent),
      ])
      const rt = makeToolRuntime()
      const run = (sessionID: Session.ID, runID: string, code: string) =>
        fx.repl
          .program({
            db: fx.db,
            sessionID,
            messageID: undefined,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()
      // Leave a cold binding so the session has an unloaded blob to release.
      yield* run(stale, "s1", `const staleValue = "s".repeat(${BIG}); staleValue.length`)
      yield* run(stale, "s2", "1")
      yield* run(fresh, "f1", "const freshValue = 1; freshValue")
      yield* run(oversized, "o1", "const big = 1; big")
      yield* run(recent, "r1", "const recentValue = 1; recentValue")

      const now = Date.now()
      const old = now - Duration.toMillis(CodeModeRepl.RETENTION) - 1000
      const idle = now - CodeModeRepl.IDLE_TTL_MS - 1000
      yield* fx.db
        .update(CodeModeReplSessionTable)
        .set({ time_updated: old })
        .where(eq(CodeModeReplSessionTable.session_id, stale))
        .run()
        .pipe(Effect.orDie)
      yield* fx.db
        .update(CodeModeReplSessionTable)
        .set({ time_updated: idle, bytes: CodeModeRepl.MAX_PERSISTED_BYTES + 1 })
        .where(eq(CodeModeReplSessionTable.session_id, oversized))
        .run()
        .pipe(Effect.orDie)
      yield* fx.db
        .update(CodeModeReplSessionTable)
        .set({ bytes: CodeModeRepl.MAX_PERSISTED_BYTES + 1 })
        .where(eq(CodeModeReplSessionTable.session_id, recent))
        .run()
        .pipe(Effect.orDie)

      expect(yield* fx.repl.sweepPersisted(fx.db, now)).toBe(2)
      const remaining = yield* fx.db
        .select({ sessionID: CodeModeReplSessionTable.session_id })
        .from(CodeModeReplSessionTable)
        .all()
        .pipe(Effect.orDie)
      expect(remaining.map((row) => row.sessionID).sort()).toEqual([fresh, recent].sort())
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobRefTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(fx.repl.isWarm(stale)).toBe(false)
      expect(fx.repl.isWarm(oversized)).toBe(false)

      fx.repl.forget(fresh)
      expect(yield* run(fresh, "f2", "freshValue")).toMatchObject({ ok: true, value: 1 })
      fx.repl.forget(recent)
      expect(yield* run(recent, "r2", "recentValue")).toMatchObject({ ok: true, value: 1 })
      yield* fx.repl.releaseSession(fx.db, fresh)
      yield* fx.repl.releaseSession(fx.db, recent)
    }).pipe(Effect.scoped),
  )

  it.live("counts unloaded blob bytes toward the per-session persistence cap", () =>
    Effect.gen(function* () {
      const fx = yield* setupDb
      const sid = Session.ID.make("ses_retention_blob_cap")
      yield* fx.insertSession(sid)
      const rt = makeToolRuntime()
      const run = (runID: string, code: string) =>
        fx.repl
          .program({
            db: fx.db,
            sessionID: sid,
            messageID: undefined,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()
      yield* run("b1", `const blobValue = "b".repeat(${BIG}); blobValue.length`)
      yield* run("b2", "1")
      const blob = (yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie))[0]
      if (blob === undefined) throw new Error("expected an unloaded REPL blob")
      const now = Date.now()
      yield* fx.db
        .update(CodeModeReplSessionTable)
        .set({ time_updated: now - CodeModeRepl.IDLE_TTL_MS - 1000 })
        .run()
        .pipe(Effect.orDie)
      yield* fx.db
        .update(CodeModeReplBlobTable)
        .set({ bytes: CodeModeRepl.MAX_PERSISTED_BYTES + 1 })
        .where(eq(CodeModeReplBlobTable.hash, blob.hash))
        .run()
        .pipe(Effect.orDie)

      expect(yield* fx.repl.sweepPersisted(fx.db, now)).toBe(1)
      expect(yield* fx.db.select().from(CodeModeReplSessionTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobRefTable).all().pipe(Effect.orDie)).toHaveLength(0)
    }).pipe(Effect.scoped),
  )

  it.live("skips persisting oversized snapshots and resets the warm REPL instead", () =>
    Effect.gen(function* () {
      const fx = yield* setupDb
      const sid = Session.ID.make("ses_persist_size_cap")
      yield* fx.insertSession(sid)
      const rt = makeToolRuntime()
      const run = (runID: string, code: string) =>
        fx.repl
          .program({
            db: fx.db,
            sessionID: sid,
            messageID: undefined,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()
      yield* run("c1", `const big = "x".repeat(${BIG}); big.length`)
      yield* run("c2", "1")
      const blob = (yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie))[0]
      if (blob === undefined) throw new Error("expected an unloaded REPL blob")
      yield* fx.db
        .update(CodeModeReplBlobTable)
        .set({ bytes: CodeModeRepl.MAX_PERSISTED_BYTES + 1 })
        .where(eq(CodeModeReplBlobTable.hash, blob.hash))
        .run()
        .pipe(Effect.orDie)

      expect(yield* run("c3", "const next = 2; next")).toMatchObject({ ok: true, value: 2 })
      expect(yield* fx.db.select().from(CodeModeReplSessionTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobRefTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(fx.repl.isWarm(sid)).toBe(false)
      expect(yield* fx.repl.isEmpty(fx.db, sid, "full:plain")).toBe(true)

      expect(yield* run("c4", "const recovered = 4; typeof big")).toMatchObject({ ok: true, value: "undefined" })
      fx.repl.forget(sid)
      expect(yield* run("c5", "recovered")).toMatchObject({ ok: true, value: 4 })
    }).pipe(Effect.scoped),
  )

  it.live("keeps saved state while an older interpreter is busy, then resets once the oversized REPL is idle", () =>
    Effect.gen(function* () {
      const fx = yield* setupDb
      const sid = Session.ID.make("ses_persist_size_cap_busy")
      yield* fx.insertSession(sid)
      const entered = Promise.withResolvers<void>()
      const gate = Promise.withResolvers<string>()
      const rt = makeToolRuntime({
        wait: Tool.make({
          description: "wait",
          input: Schema.Struct({}),
          output: Schema.String,
          execute: Tool.idempotent(() => Effect.promise(() => (entered.resolve(), gate.promise))),
        }),
      })
      const run = (runID: string, code: string) =>
        fx.repl
          .program({
            db: fx.db,
            sessionID: sid,
            messageID: undefined,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()
      yield* run("c1", `const big = "x".repeat(${BIG}); big.length`)
      yield* run("c2", "1")
      const blob = (yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie))[0]
      if (blob === undefined) throw new Error("expected an unloaded REPL blob")

      // An older interpreter keeps running across the reset and may still fault in the saved blob.
      const blocked = yield* run("blocked", "await tools.wait({})").pipe(Effect.forkChild)
      yield* Effect.promise(() => entered.promise)
      fx.repl.forget(sid)
      yield* fx.db
        .update(CodeModeReplBlobTable)
        .set({ bytes: CodeModeRepl.MAX_PERSISTED_BYTES + 1 })
        .where(eq(CodeModeReplBlobTable.hash, blob.hash))
        .run()
        .pipe(Effect.orDie)

      expect(yield* run("c3", "const next = 3; next")).toMatchObject({ ok: true, value: 3 })
      expect(yield* fx.db.select().from(CodeModeReplSessionTable).all().pipe(Effect.orDie)).toHaveLength(1)
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(1)
      expect(fx.repl.isWarm(sid)).toBe(true)

      gate.resolve("ok")
      yield* Fiber.join(blocked)
      expect(yield* run("c4", "next + 1")).toMatchObject({ ok: true, value: 4 })
      expect(yield* fx.db.select().from(CodeModeReplSessionTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(fx.repl.isWarm(sid)).toBe(false)
      expect(yield* fx.repl.isEmpty(fx.db, sid, "full:plain")).toBe(true)
    }).pipe(Effect.scoped),
  )
  it.live("sweep preserves blobs shared with a fork until the last reference is pruned", () =>
    Effect.gen(function* () {
      const fx = yield* setupDb
      const origin = Session.ID.make("ses_retention_origin")
      const fork = Session.ID.make("ses_retention_fork")
      yield* Effect.all([fx.insertSession(origin), fx.insertSession(fork)])
      const rt = makeToolRuntime()
      const run = (sessionID: Session.ID, runID: string, code: string) =>
        fx.repl
          .program({
            db: fx.db,
            sessionID,
            messageID: undefined,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()
      yield* run(origin, "s1", `const shared = "s".repeat(${BIG}); const keep = 7; shared.length`)
      yield* run(origin, "s2", "keep")
      const sharedHashes = yield* fx.db
        .select({ hash: CodeModeReplBlobTable.hash })
        .from(CodeModeReplBlobTable)
        .all()
        .pipe(Effect.orDie)
      expect(sharedHashes.length).toBeGreaterThan(0)

      yield* fx.repl.fork(fx.db, origin, fork, Number.MAX_SAFE_INTEGER)
      const now = Date.now()
      const old = now - Duration.toMillis(CodeModeRepl.RETENTION) - 1000
      yield* fx.db
        .update(CodeModeReplSessionTable)
        .set({ time_updated: old })
        .where(eq(CodeModeReplSessionTable.session_id, origin))
        .run()
        .pipe(Effect.orDie)
      yield* fx.db
        .update(CodeModeReplSessionTable)
        .set({ time_updated: now })
        .where(eq(CodeModeReplSessionTable.session_id, fork))
        .run()
        .pipe(Effect.orDie)

      expect(yield* fx.repl.sweepPersisted(fx.db, now)).toBe(1)
      expect(
        yield* fx.db
          .select()
          .from(CodeModeReplSessionTable)
          .where(eq(CodeModeReplSessionTable.session_id, origin))
          .get()
          .pipe(Effect.orDie),
      ).toBeUndefined()
      expect(
        yield* fx.db
          .select({ hash: CodeModeReplBlobRefTable.hash })
          .from(CodeModeReplBlobRefTable)
          .where(eq(CodeModeReplBlobRefTable.session_id, origin))
          .all()
          .pipe(Effect.orDie),
      ).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(
        sharedHashes.length,
      )

      fx.repl.forget(fork)
      expect(yield* run(fork, "f1", "shared.length + keep")).toMatchObject({ ok: true, value: BIG + 7 })

      yield* fx.db
        .update(CodeModeReplSessionTable)
        .set({ time_updated: old })
        .where(eq(CodeModeReplSessionTable.session_id, fork))
        .run()
        .pipe(Effect.orDie)
      expect(yield* fx.repl.sweepPersisted(fx.db, now)).toBe(1)
      expect(yield* fx.db.select().from(CodeModeReplSessionTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobRefTable).all().pipe(Effect.orDie)).toHaveLength(0)
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
    }).pipe(Effect.scoped),
  )

  it.live("sweep keeps persisted state for active claims and running Code Mode jobs", () =>
    Effect.gen(function* () {
      const fx = yield* setupDb
      const claimed = Session.ID.make("ses_retention_claimed")
      const background = Session.ID.make("ses_retention_background")
      const settled = Session.ID.make("ses_retention_settled")
      yield* Effect.all([fx.insertSession(claimed), fx.insertSession(background), fx.insertSession(settled)])
      const rt = makeToolRuntime()
      const run = (sessionID: Session.ID, runID: string, code: string) =>
        fx.repl
          .program({
            db: fx.db,
            sessionID,
            messageID: undefined,
            runID,
            runtime: rt,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          })
          .run()
      for (const [sessionID, prefix, tag] of [
        [claimed, "c", "c"],
        [background, "b", "b"],
        [settled, "s", "s"],
      ] as const) {
        yield* run(sessionID, `${tag}1`, `const kept = "${prefix}".repeat(${BIG}); kept.length`)
        yield* run(sessionID, `${tag}2`, "1")
      }

      const now = Date.now()
      const old = now - Duration.toMillis(CodeModeRepl.RETENTION) - 1000
      yield* fx.db.update(CodeModeReplSessionTable).set({ time_updated: old }).run().pipe(Effect.orDie)
      yield* fx.db
        .update(SessionTable)
        .set({ time_suspended: now })
        .where(eq(SessionTable.id, claimed))
        .run()
        .pipe(Effect.orDie)
      yield* fx.db
        .insert(JobTable)
        .values([
          {
            notification_id: SessionMessage.ID.make("msg_retention_background_job"),
            id: "cm_retention_background",
            session_id: background,
            kind: "codemode",
            title: "Code Mode script",
            status: "running",
            recovery: { kind: "codemode", sessionID: background, jobID: "cm_retention_background" },
            time_created: now,
            time_updated: now,
          },
          {
            notification_id: SessionMessage.ID.make("msg_retention_settled_job"),
            id: "cm_retention_settled",
            session_id: settled,
            kind: "codemode",
            title: "Code Mode script",
            status: "completed",
            recovery: { kind: "codemode", sessionID: settled, jobID: "cm_retention_settled" },
            time_created: now,
            time_updated: now,
          },
        ])
        .run()
        .pipe(Effect.orDie)

      expect(yield* fx.repl.sweepPersisted(fx.db, now)).toBe(1)
      const remaining = yield* fx.db
        .select({ sessionID: CodeModeReplSessionTable.session_id })
        .from(CodeModeReplSessionTable)
        .all()
        .pipe(Effect.orDie)
      expect(remaining.map((row) => row.sessionID).sort()).toEqual([background, claimed].sort())
      const refs = yield* fx.db
        .select({ sessionID: CodeModeReplBlobRefTable.session_id })
        .from(CodeModeReplBlobRefTable)
        .all()
        .pipe(Effect.orDie)
      expect(refs.map((row) => row.sessionID).sort()).toEqual([background, claimed].sort())
      expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(2)
    }).pipe(Effect.scoped),
  )

  it.live("starts empty once over a row an earlier psychoscript release saved", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_old_build")
      yield* fx.insertSession(sid)
      const metadata = { mode: "full:plain", build: "0.15.0+0123456789abcdef" }
      const root_blob = zstdCompressSync(Buffer.from("{}"))
      yield* fx.db
        .insert(CodeModeReplSessionTable)
        .values({ session_id: sid, visible_seq: 1, root_blob, bytes: 2, metadata, time_updated: NOW })
        .run()
        .pipe(Effect.orDie)
      expect(yield* fx.repl.isEmpty(fx.db, sid, "full:plain")).toBe(true)
      // The step before this cell already reported the old row, so a cell that declares nothing reports nothing more.
      expect(yield* fx.prog(sid, "first", "1 + 1").run()).toMatchObject({ ok: true, value: 2 })
      expect(yield* fx.repl.isEmpty(fx.db, sid, "full:plain")).toBe(false)
      expect(yield* fx.prog(sid, "fresh", "const fresh = 1; typeof prior").run()).toMatchObject({
        ok: true,
        value: "undefined",
      })
      fx.repl.forget(sid)
      expect(yield* fx.repl.isEmpty(fx.db, sid, "full:plain")).toBe(false)

      // A current row looks restorable before the cell, so the fresh REPL that replaces it when restore fails reports it.
      const broken = Session.ID.make("ses_repl_unrestorable")
      yield* fx.insertSession(broken)
      const build = (yield* CodeMode.make({}).experimental.session().save()).header.build
      yield* fx.db
        .insert(CodeModeReplSessionTable)
        .values({
          session_id: broken,
          visible_seq: 1,
          root_blob,
          bytes: 2,
          metadata: { mode: "full:plain", build },
          time_updated: NOW,
        })
        .run()
        .pipe(Effect.orDie)
      expect(yield* fx.repl.isEmpty(fx.db, broken, "full:plain")).toBe(false)
      expect(yield* fx.prog(broken, "after", "1 + 1").run()).toMatchObject({ ok: true, value: 2 })
      expect(yield* fx.repl.isEmpty(fx.db, broken, "full:plain")).toBe(true)
    }).pipe(Effect.scoped),
  )
})
