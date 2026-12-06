import { describe, expect } from "bun:test"
import { CodeMode, Tool } from "@opencode/codemode"
import { Context, Effect, Fiber, Layer, Schema } from "effect"
import { CodeModeRepl } from "@opencode/core/codemode/repl"
import { CodeModeReplBlobRefTable, CodeModeReplBlobTable, CodeModeReplSessionTable } from "@opencode/core/codemode/sql"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Database } from "@opencode/core/database/database"
import { Project } from "@opencode/core/project"
import { ProjectTable } from "@opencode/core/project/sql"
import { AbsolutePath } from "@opencode/core/schema"
import { Session } from "@opencode/core/session"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionMessageTable, SessionTable } from "@opencode/core/session/sql"
import { eq } from "drizzle-orm"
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
  return { db, insertSession, insertMessage }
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
      const { db, insertSession, insertMessage } = yield* setupDb
      const sid = Session.ID.make("ses_repl_1")
      const mid1 = SessionMessage.ID.make("msg_1")
      yield* insertSession(sid)
      yield* insertMessage(sid, mid1, 1)
      const rt = makeToolRuntime()

      const run = (runID: string, code: string, messageID = mid1, runtime = rt) =>
        Effect.gen(function* () {
          const notice = yield* CodeModeRepl.consumeNotice(db, sid, "full:plain", [])
          const outcome = yield* CodeModeRepl.program({
            db,
            sessionID: sid,
            messageID,
            runID,
            runtime,
            extensions: [],
            modeKey: "full:plain",
            code,
            bindings: undefined,
          }).run()
          expect(outcome.ok).not.toBe("suspended")
          return { outcome: outcome as CodeMode.Result, notice }
        })

      // Cell 1 declares a big string + closure using a tool.
      const c1 = yield* run("r1", "const old = 'x'.repeat(20000); const fn = async () => old.length + (await tools.ping({ n: 4 })).out; old.length")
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
      CodeModeRepl.forget(sid)
      const afterRestart = yield* run("r_after", "await fn()")
      expect(afterRestart.outcome).toMatchObject({ ok: true, value: 20005 })
      expect(afterRestart.notice).toBeUndefined()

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
      expect(swapped.notice).toBeUndefined()

      // Fork shares blobs zero-copy and isolates subsequent mutations.
      const forkID = Session.ID.make("ses_repl_fork")
      yield* insertSession(forkID)
      yield* CodeModeRepl.fork(db, sid, forkID, 1)
      const blobsBeforeFork = blobs.length

      // Delete parent session; fork still owns the shared blobs!
      yield* CodeModeRepl.releaseSession(db, sid)
      const forkRow = yield* db
        .select()
        .from(CodeModeReplSessionTable)
        .where(eq(CodeModeReplSessionTable.session_id, forkID))
        .get()
        .pipe(Effect.orDie)
      expect(forkRow).toBeDefined()
      const forkRead = yield* CodeModeRepl.program({
        db,
        sessionID: forkID,
        messageID: undefined,
        runID: "rf1",
        runtime: rt2,
        extensions: [],
        modeKey: "full:plain",
        code: "v2 + old.length",
        bindings: undefined,
      }).run()
      expect(forkRead).toMatchObject({ ok: true, value: 20002 })
      expect(blobsBeforeFork).toBeGreaterThan(0)

      // Mid-history fork (before latest visible_seq) emits a proactive reset notice before the next execute.
      const earlyForkID = Session.ID.make("ses_repl_early_fork")
      yield* insertSession(earlyForkID)
      yield* CodeModeRepl.fork(db, forkID, earlyForkID, -1)
      const earlyNotice = yield* CodeModeRepl.consumeNotice(db, earlyForkID, "full:plain", [])
      expect(earlyNotice).toContain("<system-update>")
      expect(earlyNotice).toContain("forked before latest REPL state")
      expect(earlyNotice).toContain("old")
      expect(yield* CodeModeRepl.consumeNotice(db, earlyForkID, "full:plain", [])).toBeUndefined()
      const earlyRead = yield* CodeModeRepl.program({
        db,
        sessionID: earlyForkID,
        messageID: undefined,
        runID: "ref1",
        runtime: rt2,
        extensions: [],
        modeKey: "full:plain",
        code: "typeof old",
        bindings: undefined,
      }).run()
      expect(earlyRead).toMatchObject({ ok: true, value: "undefined" })

      // Revert past visible_seq deletes unreferenced blobs AND emits a proactive reset notice (survives double revert).
      yield* CodeModeRepl.releaseFrom(db, forkID, 0)
      yield* CodeModeRepl.releaseFrom(db, forkID, 0)
      const remainingBlobs = yield* db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)
      expect(remainingBlobs).toHaveLength(0)
      const revertNotice = yield* CodeModeRepl.consumeNotice(db, forkID, "full:plain", [])
      expect(revertNotice).toContain("<system-update>")
      expect(revertNotice).toContain("session reverted")
      expect(revertNotice).toContain("old")
      const afterRevert = yield* CodeModeRepl.program({
        db,
        sessionID: forkID,
        messageID: undefined,
        runID: "rf_after_revert",
        runtime: rt2,
        extensions: [],
        modeKey: "full:plain",
        code: "typeof old",
        bindings: undefined,
      }).run()
      expect(afterRevert).toMatchObject({ ok: true, value: "undefined" })
      yield* CodeModeRepl.releaseSession(db, forkID)
      yield* CodeModeRepl.releaseSession(db, earlyForkID)
    }).pipe(Effect.scoped),
  )

  it.live("resets cleanly with a notice when modeKey changes and preserves per-cell inputs scoping", () =>
    Effect.gen(function* () {
      const { db, insertSession } = yield* setupDb
      const sid = Session.ID.make("ses_repl_2")
      yield* insertSession(sid)
      const rt = makeToolRuntime()

      const r1 = yield* CodeModeRepl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "a1",
        runtime: rt,
        extensions: [],
        modeKey: "full:plain",
        code: "const keep = inputs.text; keep",
        bindings: { inputs: { text: "hello" } },
      }).run()
      expect(r1).toMatchObject({ ok: true, value: "hello" })

      // Next cell sees `keep`, NOT `inputs`.
      const r2 = yield* CodeModeRepl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "a2",
        runtime: rt,
        extensions: [],
        modeKey: "full:plain",
        code: "[keep, typeof inputs]",
        bindings: undefined,
      }).run()
      expect(r2).toMatchObject({ ok: true, value: ["hello", "undefined"] })

      // Mode key change emits a proactive reset notice and resets persisted state before the next execute.
      const modeNotice = yield* CodeModeRepl.consumeNotice(db, sid, "full:agents", [])
      expect(modeNotice).toContain("<system-update>")
      expect(modeNotice).toContain("runtime configuration changed")
      expect(modeNotice).toContain("keep")
      const r3 = yield* CodeModeRepl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "a3",
        runtime: rt,
        extensions: [],
        modeKey: "full:agents",
        code: "const fresh = 7; [typeof keep, fresh]",
        bindings: undefined,
      }).run()
      expect(r3).toMatchObject({ ok: true, value: ["undefined", 7] })

      CodeModeRepl.forget(sid)
      const r4 = yield* CodeModeRepl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "a4",
        runtime: rt,
        extensions: [],
        modeKey: "full:agents",
        code: "fresh",
        bindings: undefined,
      }).run()
      expect(r4).toMatchObject({ ok: true, value: 7 })

      yield* CodeModeRepl.releaseSession(db, sid)
    }).pipe(Effect.scoped),
  )

  it.live("suspends and resumes mid-cell across a simulated handoff with staged blobs and unloaded vars", () =>
    Effect.gen(function* () {
      const { db, insertSession } = yield* setupDb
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
      yield* CodeModeRepl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "s_seed",
        runtime: rt1,
        extensions: [],
        modeKey: "full:plain",
        code: "const seed = 'z'.repeat(4096); seed.length",
        bindings: undefined,
      }).run()

      // Swap runtime right before starting the suspendable cell so `seed` is staged in pending blobs.
      const rt2 = makeSuspendRuntime(true)
      const prog = CodeModeRepl.program({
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
      const resumed = CodeModeRepl.resume({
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
      CodeModeRepl.forget(sid)
      const after = yield* CodeModeRepl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "s_after",
        runtime: rt3,
        extensions: [],
        modeKey: "full:plain",
        code: "[typeof inputs, part, got, seed.length]",
        bindings: undefined,
      }).run()
      expect(after).toMatchObject({ ok: true, value: ["undefined", "hi", 42, 4096] })
      expect(CodeModeTool.plain.repl).toBeUndefined()

      // Cleanup releases all blobs including the ones flushed during suspend.
      yield* CodeModeRepl.releaseSession(db, sid)
      const leftovers = yield* db.select().from(CodeModeReplBlobTable).all().pipe(Effect.orDie)
      expect(leftovers).toHaveLength(0)
    }).pipe(Effect.scoped),
  )

  it.live("emits a one-time notice when REPL starts empty after prior execute calls or compaction", () =>
    Effect.gen(function* () {
      const { db, insertSession } = yield* setupDb
      const sid = Session.ID.make("ses_repl_midsession")
      yield* insertSession(sid)

      expect(yield* CodeModeRepl.consumeNotice(db, sid, "full:plain", [])).toBeUndefined()

      const checkpoint = {
        type: "compaction",
        status: "completed",
      } as unknown as SessionMessage.Info
      const first = yield* CodeModeRepl.consumeNotice(db, sid, "full:plain", [checkpoint])
      expect(first).toContain("<system-update>")
      expect(first).toContain("starts empty")

      const emitted = {
        type: "synthetic",
        metadata: { notice: CodeModeRepl.NOTICE_KIND },
      } as unknown as SessionMessage.Info
      expect(yield* CodeModeRepl.consumeNotice(db, sid, "full:plain", [checkpoint, emitted])).toBeUndefined()

      const priorExecute = {
        type: "assistant",
        content: [{ type: "tool", name: "execute", state: { status: "completed" } }],
      } as unknown as SessionMessage.Info
      const again = yield* CodeModeRepl.consumeNotice(db, sid, "full:plain", [checkpoint, emitted, priorExecute])
      expect(again).toContain("starts empty")

      // Fallback reset during acquire() (e.g. host mismatch or mode flip after pre-step check) survives saveRow().
      const rt = makeToolRuntime()
      yield* CodeModeRepl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "ms_1",
        runtime: rt,
        extensions: [],
        modeKey: "full:plain",
        code: "const keep = 1; keep",
        bindings: undefined,
      }).run()
      CodeModeRepl.forget(sid)
      yield* CodeModeRepl.program({
        db,
        sessionID: sid,
        messageID: undefined,
        runID: "ms_2",
        runtime: rt,
        extensions: [],
        modeKey: "full:agents",
        code: "const next = 2; next",
        bindings: undefined,
      }).run()
      const deferred = yield* CodeModeRepl.consumeNotice(db, sid, "full:agents", [])
      expect(deferred).toContain("runtime configuration changed")
      expect(deferred).toContain("keep")
      expect(yield* CodeModeRepl.consumeNotice(db, sid, "full:agents", [])).toBeUndefined()
      yield* CodeModeRepl.releaseSession(db, sid)
    }).pipe(Effect.scoped),
  )
})