import { zstdDecompressSync } from "node:zlib"
import { describe, expect } from "bun:test"
import { zstdCompressSync } from "node:zlib"
import { TestClock } from "effect/testing"
import { CodeMode, Tool } from "@opencode/codemode"
import { Context, Effect, Exit, Fiber, Layer, Schema } from "effect"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeReplBlobRefTable, CodeModeReplBlobTable, CodeModeReplSessionTable } from "@opencode/core/codemode/sql"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { DatabaseBatch } from "@opencode/core/database/batch"
import { Database } from "@opencode/core/database/database"
import { sqliteLayer } from "@opencode/core/database/sqlite.workerd"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { eq } from "drizzle-orm"
import { makeDurableObjectStorage } from "../fixture/durable-object-storage"
import { tempGlobalLayer } from "../fixture/global"
import { testEffect } from "../lib/effect"

const it = testEffect(tempGlobalLayer)
const NOW = Date.parse("2026-12-05T12:00:00Z")

const setupDb = Effect.gen(function* () {
  const ctx = yield* Layer.build(Database.layer())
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

      // Advance past UNLOAD_AFTER_CELLS so `old` and `fn` spill into codemode_repl_blob.
      for (let i = 2; i <= CodeModeRepl.UNLOAD_AFTER_CELLS + 2; i++) {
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

  it.live(
    "spills oversized bindings immediately on cell 1 while keeping small bindings hot until UNLOAD_AFTER_CELLS",
    () =>
      Effect.gen(function* () {
        const { db, insertSession, insertMessage, repl } = yield* setupDb
        const sid = Session.ID.make("ses_repl_immediate_spill")
        const mid = SessionMessage.ID.make("msg_spill_1")
        yield* insertSession(sid)
        yield* insertMessage(sid, mid, 1)
        const rt = CodeMode.make({})
        const size = CodeModeRepl.UNLOAD_IMMEDIATE_SIZE_HINT

        const run = (runID: string, code: string) =>
          repl
            .program({
              db,
              sessionID: sid,
              messageID: mid,
              runID,
              runtime: rt,
              extensions: [],
              modeKey: "full:plain",
              code,
              bindings: undefined,
            })
            .run()

        const savedBindings = Effect.gen(function* () {
          const row = yield* db
            .select()
            .from(CodeModeReplSessionTable)
            .where(eq(CodeModeReplSessionTable.session_id, sid))
            .get()
            .pipe(Effect.orDie)
          expect(row).toBeDefined()
          const restored = yield* rt.experimental.restore(zstdDecompressSync(row!.root_blob), {
            extensions: [],
            store: {
              put: () => {
                throw new Error("unexpected put")
              },
              get: () => {
                throw new Error("unexpected get")
              },
            },
          })
          return { row: row!, bindings: new Map(restored.bindings().map((item) => [item.name, item])) }
        })

        try {
          // Cell 1 declares an oversized string alongside a small string.
          const c1 = yield* run(
            "r1",
            `const big = "a" + "x".repeat(${size - 2}) + "z"; const small = "warm"; big.length`,
          )
          expect(c1).toMatchObject({ ok: true, value: size })

          const after1 = yield* savedBindings
          expect(after1.bindings.get("big")?.loaded).toBe(false)
          expect(after1.bindings.get("big")?.storeKey).toBeDefined()
          expect(after1.bindings.get("small")?.loaded).toBe(true)
          expect(after1.row.bytes).toBeLessThan(size)

          const blobs1 = yield* db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)
          const refs1 = yield* db
            .select()
            .from(CodeModeReplBlobRefTable)
            .where(eq(CodeModeReplBlobRefTable.session_id, sid))
            .all()
            .pipe(Effect.orDie)
          expect(blobs1.length).toBe(1)
          expect(refs1.map((ref) => ref.hash)).toEqual([after1.bindings.get("big")!.storeKey!])

          // Cell 2 faults the spilled huge binding back in with its exact value; re-spilling deduplicates the blob.
          const c2 = yield* run("r2", `big === ("a" + "x".repeat(${size - 2}) + "z")`)
          expect(c2).toMatchObject({ ok: true, value: true })

          const after2 = yield* savedBindings
          expect(after2.bindings.get("big")?.loaded).toBe(false)
          expect(after2.bindings.get("big")?.storeKey).toBe(after1.bindings.get("big")?.storeKey)
          expect(after2.bindings.get("small")?.loaded).toBe(true)

          const blobs2 = yield* db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)
          expect(blobs2.length).toBe(1)

          // Small binding stays hot through cell UNLOAD_AFTER_CELLS, then spills on the next cell.
          for (let i = 3; i <= CodeModeRepl.UNLOAD_AFTER_CELLS; i++) {
            expect(yield* run(`r${i}`, `const v${i} = ${i}; v${i}`)).toMatchObject({ ok: true, value: i })
          }
          expect((yield* savedBindings).bindings.get("small")?.loaded).toBe(true)

          const spillCell = CodeModeRepl.UNLOAD_AFTER_CELLS + 1
          expect(yield* run(`r${spillCell}`, `const v${spillCell} = ${spillCell}; v${spillCell}`)).toMatchObject({
            ok: true,
            value: spillCell,
          })
          expect((yield* savedBindings).bindings.get("small")?.loaded).toBe(false)
        } finally {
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

        // Isolated across sessions and does not leak bare identifiers.
        expect(yield* run(sidA, "a2", "Object.keys(globalThis)")).toMatchObject({ ok: true, value: [] })
        expect(
          yield* run(sidB, "b2", "[globalThis.x, globalThis.fn(21), Object.keys(globalThis), typeof x]"),
        ).toMatchObject({ ok: true, value: [42, 42, ["x", "fn"], "undefined"] })

        // Warm eviction + SQLite restore preserves both data and guest closures.
        setup.repl.forget(sidB)
        expect(setup.repl.isWarm(sidB)).toBe(false)
        expect(yield* setup.repl.isEmpty(setup.db, sidB, "full:plain")).toBe(false)
        expect(yield* run(sidB, "b3", "[globalThis.x, globalThis.fn(10), Object.keys(globalThis)]")).toMatchObject({
          ok: true,
          value: [42, 20, ["x", "fn"]],
        })

        // Cold globalThis spills to blob store after UNLOAD_AFTER_CELLS untouched cells and faults back in.
        for (let i = 1; i <= CodeModeRepl.UNLOAD_AFTER_CELLS + 1; i++) {
          expect(yield* run(sidB, `b_idle_${i}`, `const k${i} = ${i}; k${i}`)).toMatchObject({ ok: true, value: i })
        }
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

  it.live("seeds globalThis when restoring a persisted snapshot created without it", () =>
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
              code: "globalThis.added = prior + 1; [prior, globalThis.added, Object.keys(globalThis)]",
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
  // Uses the real Durable Object SQLite fixture (which enforces the 100-parameter limit natively)
  // so error injection happens at the SQL boundary instead of mocking Drizzle builders.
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
        if (failTx !== undefined) return Promise.reject(failTx)
        return inner.transaction(closure)
      },
    }
    const ctx = yield* Layer.build(Database.layerFromClient.pipe(Layer.provide(sqliteLayer({ storage }))))
    const db = Context.get(ctx, Database.Service).db
    yield* db
      .insert(ProjectTable)
      .values({ id: Project.ID.global, worktree: AbsolutePath.make("/project"), sandboxes: [] })
      .run()
      .pipe(Effect.orDie)
    const repl = yield* CodeModeRepl.make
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
    const sessionRow = (id: Session.ID) =>
      db
        .select()
        .from(CodeModeReplSessionTable)
        .where(eq(CodeModeReplSessionTable.session_id, id))
        .get()
        .pipe(Effect.orDie)
    const run = (
      sessionID: Session.ID,
      runID: string,
      code: string,
      opts?: { runtime?: CodeMode.Runtime<never>; messageID?: SessionMessage.ID; db?: typeof db | undefined },
    ) =>
      repl
        .program({
          db: opts && "db" in opts ? opts.db : db,
          sessionID,
          messageID: opts?.messageID,
          runID,
          runtime: opts?.runtime ?? CodeMode.make({}),
          extensions: [],
          modeKey: "full:plain",
          code,
          bindings: undefined,
        })
        .run()
    return {
      db,
      repl,
      insertSession,
      insertMessage,
      sessionRow,
      run,
      setFailSql: (fn: typeof failSql) => {
        failSql = fn
      },
      setFailTx: (err: Error | undefined) => {
        failTx = err
      },
    }
  })

  const makeWaitRuntime = () => {
    const entered = Promise.withResolvers<void>()
    const gate = Promise.withResolvers<string>()
    const runtime = CodeMode.make({
      tools: {
        wait: Tool.make({
          description: "idempotent block",
          input: Schema.Struct({}),
          output: Schema.String,
          execute: Tool.idempotent(() =>
            Effect.promise(async () => {
              entered.resolve()
              return gate.promise
            }),
          ),
        }),
      },
    })
    return { entered, gate, runtime }
  }

  it.live(
    "preserves persisted REPL checkpoints on transient SQLite blob read errors but clears missing snapshots",
    () =>
      Effect.gen(function* () {
        const fx = yield* setupFaultDb
        const sid = Session.ID.make("ses_repl_transient_read")
        const rt = CodeMode.make({})
        const size = CodeModeRepl.UNLOAD_IMMEDIATE_SIZE_HINT
        yield* fx.insertSession(sid)

        const eagerRestoreRt = (hash: string): typeof rt => ({
          ...rt,
          experimental: {
            ...rt.experimental,
            restore: (state, opts) =>
              Effect.tryPromise({
                try: async () => {
                  await opts?.store?.get(hash)
                },
                catch: (error) =>
                  error instanceof CodeMode.SnapshotError ? error : new CodeMode.SnapshotError(String(error)),
              }).pipe(Effect.andThen(rt.experimental.restore(state, opts))),
          },
        })

        try {
          expect(
            yield* fx.run(sid, "seed", `const big = "x".repeat(${size}); const keep = 99; keep`, { runtime: rt }),
          ).toMatchObject({
            ok: true,
            value: 99,
          })
          const [blob] = yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)
          fx.repl.forget(sid)

          fx.setFailSql((q) =>
            /^select\b.*from\s+"codemode_repl_blob"(?:\s|$)/i.test(q) ? new Error("SQLITE_BUSY") : undefined,
          )
          const failed = yield* fx
            .run(sid, "read_fail", "keep", { runtime: eagerRestoreRt(blob!.hash) })
            .pipe(Effect.exit)
          fx.setFailSql(undefined)
          expect(Exit.isFailure(failed)).toBe(true)
          expect(yield* fx.sessionRow(sid)).toBeDefined()
          expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(1)
          expect(
            yield* fx.run(sid, "read_ok", "[keep, big.length]", { runtime: eagerRestoreRt(blob!.hash) }),
          ).toMatchObject({
            ok: true,
            value: [99, size],
          })

          // A genuinely missing blob still clears persisted state and resets cleanly.
          fx.repl.forget(sid)
          expect(
            yield* fx.run(sid, "missing", "typeof keep", { runtime: eagerRestoreRt("missing_hash") }),
          ).toMatchObject({
            ok: true,
            value: "undefined",
          })
          expect(yield* fx.sessionRow(sid)).toBeUndefined()
        } finally {
          fx.setFailSql(undefined)
          fx.repl.forget(sid)
        }
      }).pipe(Effect.scoped),
  )

  it.effect("preserves dirty state and pendingMessageIDs across failed saveRow and session.save()", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sidTx = Session.ID.make("ses_repl_dirty_tx")
      const sidSave = Session.ID.make("ses_repl_dirty_save")
      const midTx = SessionMessage.ID.make("msg_dirty_tx")
      const midSave = SessionMessage.ID.make("msg_dirty_save")
      yield* Effect.all([
        fx.insertSession(sidTx),
        fx.insertSession(sidSave),
        fx.insertMessage(sidTx, midTx, 10),
        fx.insertMessage(sidSave, midSave, 15),
      ])

      const rt = CodeMode.make({})
      let failSave = true
      const flakySaveRt: typeof rt = {
        ...rt,
        experimental: {
          ...rt.experimental,
          session: (...args) => {
            const inner = rt.experimental.session(...args)
            return {
              ...inner,
              save: () =>
                failSave
                  ? Effect.fail(new CodeMode.SuspendError({ message: "save failed", running: [] }))
                  : inner.save(),
            }
          },
        },
      }

      try {
        fx.setFailTx(new Error("SQLITE_FULL"))
        expect(yield* fx.run(sidTx, "tx_1", "const a = 7; a", { runtime: rt, messageID: midTx })).toMatchObject({
          ok: true,
          value: 7,
        })
        expect(yield* fx.sessionRow(sidTx)).toBeUndefined()

        // A ParseError does not mark the entry dirty; commit only runs because dirty stayed true.
        fx.setFailTx(undefined)
        expect(yield* fx.run(sidTx, "tx_2", "const broken = (", { runtime: rt })).toMatchObject({
          ok: false,
          error: { kind: "ParseError" },
        })
        expect((yield* fx.sessionRow(sidTx))?.visible_seq).toBe(10)

        expect(
          yield* fx.run(sidSave, "s_1", "const b = 42; b", { runtime: flakySaveRt, messageID: midSave }),
        ).toMatchObject({
          ok: true,
          value: 42,
        })
        expect(yield* fx.sessionRow(sidSave)).toBeUndefined()

        failSave = false
        expect(yield* fx.run(sidSave, "s_2", "const broken = (", { runtime: flakySaveRt })).toMatchObject({
          ok: false,
          error: { kind: "ParseError" },
        })
        expect((yield* fx.sessionRow(sidSave))?.visible_seq).toBe(15)
      } finally {
        fx.setFailTx(undefined)
        fx.repl.forget(sidTx)
        fx.repl.forget(sidSave)
      }
    }).pipe(Effect.scoped),
  )

  it.live("does not re-cache a permanently suspended VM when flushSuspendedOnce fails", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_suspend_flush_fail")
      const { entered, gate, runtime } = makeWaitRuntime()
      yield* fx.insertSession(sid)

      try {
        yield* fx.run(sid, "base", "const base = 10; base", { runtime })
        // Leave an oversized binding staged in store.pending by failing the commit transaction.
        fx.setFailTx(new Error("SQLITE_BUSY_FLUSH"))
        yield* fx.run(sid, "stage", `const big = "z".repeat(${CodeModeRepl.UNLOAD_IMMEDIATE_SIZE_HINT}); big.length`, {
          runtime,
        })

        const prog = fx.repl.program({
          db: fx.db,
          sessionID: sid,
          messageID: undefined,
          runID: "blocked",
          runtime,
          extensions: [],
          modeKey: "full:plain",
          code: "await tools.wait({})",
          bindings: undefined,
        })
        const runFiber = yield* prog.run().pipe(Effect.exit, Effect.forkChild)
        yield* Effect.promise(() => entered.promise)

        const suspendExit = yield* prog.suspend().pipe(Effect.exit)
        expect(Exit.isFailure(suspendExit)).toBe(true)
        expect(String(suspendExit)).toContain("SQLITE_BUSY_FLUSH")
        expect(fx.repl.isWarm(sid)).toBe(false)

        gate.resolve("ok")
        yield* Fiber.join(runFiber)
        fx.setFailTx(undefined)
        expect(yield* fx.run(sid, "recover", "base", { runtime })).toMatchObject({ ok: true, value: 10 })
      } finally {
        fx.setFailTx(undefined)
        gate.resolve("ok")
        fx.repl.forget(sid)
      }
    }).pipe(Effect.scoped),
  )

  it.effect("stays within the 100-parameter SQLite limit when pruning blob refs and resolving message seqs", () =>
    Effect.gen(function* () {
      const fx = yield* setupFaultDb
      const sid = Session.ID.make("ses_repl_batch_limit")
      const count = 105
      const msgIDs = Array.from({ length: count }, (_, i) => SessionMessage.ID.make(`msg_batch_${i + 1}`))
      const rt = CodeMode.make({})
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

      try {
        yield* fx.run(sid, "seed", "let n = 0; n", { runtime: rt })
        const stale = Array.from({ length: count }, (_, i) => ({
          hash: `stale_hash_${i}`,
          bytes: 1,
          data: zstdCompressSync(Buffer.from("x")),
        }))
        for (const batch of DatabaseBatch.batches(stale, 3)) {
          yield* fx.db.insert(CodeModeReplBlobTable).values(batch).run().pipe(Effect.orDie)
        }
        for (const batch of DatabaseBatch.batches(stale, 2)) {
          yield* fx.db
            .insert(CodeModeReplBlobRefTable)
            .values(batch.map((b) => ({ session_id: sid, hash: b.hash })))
            .run()
            .pipe(Effect.orDie)
        }
        fx.repl.forget(sid)

        fx.setFailTx(new Error("SQLITE_BUSY"))
        for (let i = 0; i < count; i++) {
          yield* fx.run(sid, `b_${i}`, "++n", { runtime: rt, messageID: msgIDs[i] })
        }

        // Message seq lookup failure must stay inside the Effect.exit boundary without defecting the finalizer.
        fx.setFailTx(undefined)
        fx.setFailSql((q) => (q.includes("session_message") ? new Error("SQLITE_BUSY") : undefined))
        expect(yield* fx.run(sid, "msg_fail", "n", { runtime: rt })).toMatchObject({ ok: true, value: count })

        fx.setFailSql(undefined)
        yield* fx.run(sid, "flush", "const broken = (", { runtime: rt })
        expect((yield* fx.sessionRow(sid))?.visible_seq).toBe(count)
        expect(yield* fx.db.select().from(CodeModeReplBlobRefTable).all().pipe(Effect.orDie)).toHaveLength(0)
        expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(0)
      } finally {
        fx.setFailSql(undefined)
        fx.setFailTx(undefined)
        fx.repl.forget(sid)
      }
    }).pipe(Effect.scoped),
  )

  it.live(
    "prunes prior target blob refs on fork overwrite, reports warm-empty as empty, and skips unloadCold without db",
    () =>
      Effect.gen(function* () {
        const fx = yield* setupFaultDb
        const src = Session.ID.make("ses_repl_fork_src")
        const dst = Session.ID.make("ses_repl_fork_dst")
        const emptyWarm = Session.ID.make("ses_repl_warm_empty")
        const noDb = Session.ID.make("ses_repl_no_db")
        const size = CodeModeRepl.UNLOAD_IMMEDIATE_SIZE_HINT
        const rt = CodeMode.make({})
        const wait = makeWaitRuntime()
        yield* Effect.all([fx.insertSession(src), fx.insertSession(dst), fx.insertSession(emptyWarm)])

        try {
          yield* fx.run(src, "src_1", `const s = "a".repeat(${size}); s.length`, { runtime: rt })
          yield* fx.run(dst, "dst_1", `const d = "b".repeat(${size}); d.length`, { runtime: rt })
          const srcRefs = yield* fx.db
            .select({ hash: CodeModeReplBlobRefTable.hash })
            .from(CodeModeReplBlobRefTable)
            .where(eq(CodeModeReplBlobRefTable.session_id, src))
            .all()
            .pipe(Effect.orDie)

          yield* fx.repl.fork(fx.db, src, dst, 0)
          const dstRefs = yield* fx.db
            .select({ hash: CodeModeReplBlobRefTable.hash })
            .from(CodeModeReplBlobRefTable)
            .where(eq(CodeModeReplBlobRefTable.session_id, dst))
            .all()
            .pipe(Effect.orDie)
          expect(dstRefs).toEqual(srcRefs)
          expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(1)

          // Self-fork is a no-op.
          yield* fx.repl.fork(fx.db, src, src, 0)
          expect(yield* fx.db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)).toHaveLength(1)

          // Warm-empty interpreter reports isEmpty() === true before forget().
          yield* fx.run(emptyWarm, "ew_1", "1 + 1", { runtime: rt })
          expect(fx.repl.isWarm(emptyWarm)).toBe(true)
          expect(yield* fx.repl.isEmpty(fx.db, emptyWarm, "full:plain")).toBe(true)

          // db === undefined skips unloadCold so oversized bindings stay inline across suspend -> resume.
          yield* fx.run(noDb, "nd_1", `const big = "q".repeat(${size}); big.length`, {
            runtime: wait.runtime,
            db: undefined,
          })
          const prog = fx.repl.program({
            db: undefined,
            sessionID: noDb,
            messageID: undefined,
            runID: "nd_2",
            runtime: wait.runtime,
            extensions: [],
            modeKey: "full:plain",
            code: "await tools.wait({}); big.length",
            bindings: undefined,
          })
          const runFiber = yield* prog.run().pipe(Effect.forkChild)
          yield* Effect.promise(() => wait.entered.promise)
          const suspended = yield* prog.suspend()
          yield* Fiber.join(runFiber)

          wait.gate.resolve("done")
          const resumed = yield* fx.repl
            .resume({
              db: undefined,
              sessionID: noDb,
              messageID: undefined,
              runID: "nd_2",
              runtime: wait.runtime,
              extensions: [],
              modeKey: "full:plain",
              state: (suspended as CodeMode.Suspended).state,
            })
            .run()
          expect(resumed).toMatchObject({ ok: true, value: size })
        } finally {
          wait.gate.resolve("done")
          fx.repl.forget(src)
          fx.repl.forget(dst)
          fx.repl.forget(emptyWarm)
          fx.repl.forget(noDb)
        }
      }).pipe(Effect.scoped),
  )
})
