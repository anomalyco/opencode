import { describe, expect, test } from "bun:test"
import { App } from "@opencode/core/app"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { ServerHandoff } from "@opencode/core/codemode/handoff-signal"
import { CodeModeSnapshots } from "@opencode/core/codemode/snapshots"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Job } from "@opencode/core/job"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { CallID, durable as durableExecute, durablePhases, idempotent, type Info } from "@opencode/schema/tool"
import { Duration, Effect, Exit, Fiber, Option, Schema } from "effect"
import { permissionService } from "../lib/permission"
import { noToolCalls } from "../lib/tool"

// An execute call is a durable tool: a suspended run is saved to the snapshot store and resumed by a later wait in a
// fresh runtime.

const Value = Schema.Struct({ value: Schema.Number })

const unreached: Info["execute"] = () => Effect.die("The runtime runs tool calls through Run.")

const registration = (name: string, execute: Info["execute"]): Info => ({
  name,
  description: `The ${name} tool`,
  input: Value,
  options: { codemode: true },
  execute,
})

const durableTool = durableExecute({
  start: ({ value }: { value: number }) => Effect.succeed({ value }),
  wait: (data) => Effect.succeed({ output: { value: data.value } }),
  cancel: () => Effect.void,
})

const allowAll = permissionService({ assert: () => Effect.void })

const context = {
  sessionID: Session.ID.make("ses_execute_durable"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_execute_durable"),
  id: CallID.make("call_execute_durable"),
  progress: () => Effect.void,
  tool: noToolCalls,
}

type Runner = {
  readonly executeTool?: Parameters<typeof CodeModeTool.create>[0]["executeTool"]
  readonly durable?: CodeModeTool.Durable
  readonly agents?: CodeModeAgents.Interface
}

// A fresh inventory each time, so each execute tool runs its own runtime, as in a fresh process.
const executeTool = (
  tool: Info | ReadonlyArray<Info>,
  runner: Runner,
  full = false,
  handoff?: ServerHandoff.Interface,
) => {
  const tools = Array.isArray(tool) ? tool : [tool]
  const created = CodeModeTool.create({
    inventory: { tools: new Map(tools.map((item) => [item.name, item])) },
    mode:
      runner.agents === undefined
        ? full
          ? { full: true, agents: false }
          : CodeModeTool.plain
        : { full: false, agents: true },
    executeTool: (name, _tool, input, call) =>
      runner.executeTool?.(name, _tool, input, call) ?? Effect.die("no tool runner"),
    permission: allowAll,
    durable: runner.durable,
    ...(runner.agents === undefined ? {} : { agents: runner.agents }),
    handoff,
  })
  const phases = durablePhases(created.execute)
  if (phases === undefined) throw new Error("execute is not durable")
  return { created, phases }
}

// A run with no tools of its own, for programs that only use the fetch global.
const fetchPhases = () => {
  const created = CodeModeTool.create({
    inventory: { tools: new Map() },
    mode: CodeModeTool.plain,
    executeTool: () => Effect.die("The runtime runs tool calls through Run."),
    permission: allowAll,
  })
  const phases = durablePhases(created.execute)
  if (phases === undefined) throw new Error("execute is not durable")
  return phases
}

const run = <A, E>(
  effect: Effect.Effect<A, E, CodeModeSnapshots.Service | App.Service>,
  store: CodeModeSnapshots.Interface,
  version = "1.0.0",
) =>
  Effect.runPromise(
    effect.pipe(
      Effect.provideService(CodeModeSnapshots.Service, store),
      Effect.provideService(App.Service, App.make({ version })),
    ),
  )

const runExit = <A, E>(
  effect: Effect.Effect<A, E, CodeModeSnapshots.Service | App.Service>,
  store: CodeModeSnapshots.Interface,
  version?: string,
) => run(Effect.exit(effect), store, version)

const startData = (data: unknown) =>
  Schema.decodeUnknownSync(Schema.Struct({ runID: Schema.String, failed: Schema.optionalKey(Schema.String) }))(data)

type SnapshotRecord = { t?: string; f?: unknown[]; e?: unknown[]; [key: string]: unknown }

// Replaces the data saved for a durable host call in a snapshot, as an older build would have written it.
const rewriteHostData = (bytes: Uint8Array, rewrite: (record: SnapshotRecord) => SnapshotRecord, label?: string) => {
  const snapshot = JSON.parse(new TextDecoder().decode(bytes)) as { records: Array<SnapshotRecord> }
  const call = snapshot.records.find(
    (record) =>
      record.t === "HostCall" &&
      Array.isArray(record.f) &&
      record.f[0] === "started" &&
      (label === undefined || record.f[4] === label),
  )
  if (call === undefined) throw new Error("no started durable host call in the snapshot")
  const ref = call.f![1]
  if (!Array.isArray(ref) || ref[0] !== "r" || typeof ref[1] !== "number")
    throw new Error("the durable host call data is not a record")
  snapshot.records[ref[1]] = rewrite(snapshot.records[ref[1]]!)
  return new TextEncoder().encode(JSON.stringify(snapshot))
}

// A slow idempotent tool: its first call waits for good, and a call run again on resume answers.
const slow = () => {
  const called = Promise.withResolvers<void>()
  let attempts = 0
  return {
    called: called.promise,
    runner: {
      executeTool: (_name: string, _tool: Info, input: unknown) =>
        Effect.suspend(() => {
          attempts++
          called.resolve()
          if (attempts === 1) return Effect.never
          const { value } = Schema.decodeUnknownSync(Value)(input)
          return Effect.succeed({ output: { value: value * 2 } })
        }),
    } satisfies Runner,
  }
}

// Shell-like durable work, kept outside any runtime and reconnected to through its data.
const shellWork = () => {
  const work = new Map<number, PromiseWithResolvers<number>>()
  const waits: Array<number> = []
  const cancelled: Array<Schema.Json> = []
  let waited = Promise.withResolvers<void>()
  const durable: CodeModeTool.Durable = {
    data: Schema.Struct({ id: Schema.Number }),
    start: (_name, _tool, input) =>
      Effect.sync(() => {
        const { value } = Schema.decodeUnknownSync(Value)(input)
        work.set(value, Promise.withResolvers<number>())
        return { id: value }
      }),
    wait: (_name, _tool, data) =>
      Effect.gen(function* () {
        const { id } = Schema.decodeUnknownSync(Schema.Struct({ id: Schema.Number }))(data)
        waits.push(id)
        waited.resolve()
        const value = yield* Effect.promise(() => work.get(id)!.promise)
        return {
          output: { value },
          content: [
            {
              type: "file" as const,
              uri: `data:text/plain;base64,${btoa(String(value))}`,
              mime: "text/plain",
              name: `f${id}`,
            },
          ],
        }
      }),
    cancel: (_name, _tool, data) => Effect.sync(() => void cancelled.push(data)),
  }
  return {
    durable,
    work,
    waits,
    cancelled,
    waited: () => waited.promise,
    reset: () => {
      waited = Promise.withResolvers<void>()
    },
  }
}

describe("execute as a durable tool", () => {
  test("a run under another blocking job keeps a fresh cmr_ run ID", async () => {
    const store = CodeModeSnapshots.memory()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), {})
    const data = startData(
      await run(
        phases.start({ code: "return 1" }, context).pipe(Effect.provideService(Job.BlockingParent, "cm_another_job")),
        store,
      ),
    )
    expect(data.runID).toStartWith("cmr_")
  })

  test("a run suspended during a slow call resumes in a fresh runtime with the same result and rows", async () => {
    const store = CodeModeSnapshots.memory()
    const tool = registration("slow", idempotent(unreached))
    const first = slow()
    const { phases } = executeTool(tool, first.runner)
    const data = startData(
      await run(phases.start({ code: "const a = await tools.slow({ value: 1 }); return a.value + 1" }, context), store),
    )
    await first.called
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
    const saved = await run(store.read(data.runID), store)
    expect(Option.isSome(saved)).toBe(true)
    expect(Option.getOrThrow(saved).header).toMatchObject({
      fingerprint: "run-state/1",
      runID: data.runID,
      sessionID: context.sessionID,
      state: { toolCalls: [{ tool: "slow", status: "running", input: { value: 1 } }] },
      repl: false,
    })

    const resumed = executeTool(tool, first.runner)
    const result = await run(resumed.phases.wait(data, context), store)
    expect(result.output).toMatchObject({
      output: "3",
      toolCalls: [{ tool: "slow", status: "completed", input: { value: 1 } }],
    })
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a suspend saves an idempotent call's before-hook outcome and a resume restores it", async () => {
    const store = CodeModeSnapshots.memory()
    const called = Promise.withResolvers<void>()
    const calls: Array<{ id: string; recorded: unknown }> = []
    const tool = registration("slow", idempotent(unreached))
    const first = executeTool(tool, {
      executeTool: (_name, _tool, _input, call) => {
        calls.push({ id: call.id, recorded: call.before?.recorded })
        call.before?.record("slow", { value: 10 })
        called.resolve()
        return Effect.never
      },
    })
    const data = startData(
      await run(first.phases.start({ code: "return (await tools.slow({ value: 1 })).value" }, context), store),
    )
    await called.promise
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)

    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    const state = Schema.decodeUnknownSync(
      Schema.Struct({
        before: Schema.Record(
          Schema.String,
          Schema.Struct({ callID: Schema.String, tool: Schema.String, input: Value }),
        ),
      }),
    )(saved.header.state)
    expect(Object.values(state.before)).toEqual([{ callID: calls[0]!.id, tool: "slow", input: { value: 10 } }])

    // A fresh runtime resumes from the saved run, and its runner sees the call ID and input the hook produced.
    const resumed = executeTool(tool, {
      executeTool: (_name, _tool, _input, call) => {
        calls.push({ id: call.id, recorded: call.before?.recorded })
        return Effect.succeed({ output: { value: 20 } })
      },
    })
    expect((await run(resumed.phases.wait(data, context), store)).output).toMatchObject({ output: "20" })
    expect(calls).toHaveLength(2)
    expect(calls[1]).toMatchObject({
      id: calls[0]!.id,
      recorded: { tool: "slow", input: { value: 10 } },
    })
  })

  test("a before-hook outcome JSON cannot hold is not saved and is not replayed", async () => {
    const store = CodeModeSnapshots.memory()
    const called = Promise.withResolvers<void>()
    const calls: Array<{ id: string; recorded: unknown }> = []
    const cyclic: Record<string, unknown> = {}
    cyclic.self = cyclic
    const tool = registration("slow", idempotent(unreached))
    const first = executeTool(tool, {
      executeTool: (_name, _tool, _input, call) => {
        calls.push({ id: call.id, recorded: call.before?.recorded })
        call.before?.record("slow", cyclic)
        called.resolve()
        return Effect.never
      },
    })
    const data = startData(
      await run(first.phases.start({ code: "return (await tools.slow({ value: 1 })).value" }, context), store),
    )
    await called.promise
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)

    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    const state = Schema.decodeUnknownSync(Schema.Struct({ before: Schema.Record(Schema.String, Schema.Unknown) }))(
      saved.header.state,
    )
    expect(state.before).toEqual({})

    // With nothing saved, the resumed call is a new call rather than a replay.
    const resumed = executeTool(tool, {
      executeTool: (_name, _tool, _input, call) => {
        calls.push({ id: call.id, recorded: call.before?.recorded })
        return Effect.succeed({ output: { value: 20 } })
      },
    })
    expect((await run(resumed.phases.wait(data, context), store)).output).toMatchObject({ output: "20" })
    expect(calls).toHaveLength(2)
    expect(calls[1]!.recorded).toBeUndefined()
    expect(calls[1]!.id).not.toBe(calls[0]!.id)
  })

  test("a before-hook outcome the JSON round trip changes is not saved and is not replayed", async () => {
    const store = CodeModeSnapshots.memory()
    const called = Promise.withResolvers<void>()
    const calls: Array<{ id: string; recorded: unknown }> = []
    const tool = registration("slow", idempotent(unreached))
    const first = executeTool(tool, {
      executeTool: (_name, _tool, _input, call) => {
        calls.push({ id: call.id, recorded: call.before?.recorded })
        call.before?.record("slow", { value: 1, at: new Date(0) })
        called.resolve()
        return Effect.never
      },
    })
    const data = startData(
      await run(first.phases.start({ code: "return (await tools.slow({ value: 1 })).value" }, context), store),
    )
    await called.promise
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)

    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    const state = Schema.decodeUnknownSync(Schema.Struct({ before: Schema.Record(Schema.String, Schema.Unknown) }))(
      saved.header.state,
    )
    expect(state.before).toEqual({})

    // A Date would come back as a string, so the resumed call fires the hook again as a new call.
    const resumed = executeTool(tool, {
      executeTool: (_name, _tool, _input, call) => {
        calls.push({ id: call.id, recorded: call.before?.recorded })
        return Effect.succeed({ output: { value: 20 } })
      },
    })
    expect((await run(resumed.phases.wait(data, context), store)).output).toMatchObject({ output: "20" })
    expect(calls).toHaveLength(2)
    expect(calls[1]!.recorded).toBeUndefined()
    expect(calls[1]!.id).not.toBe(calls[0]!.id)
  })

  test("a run suspended during a durable call reconnects to its work on resume", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(
      await run(phases.start({ code: "return (await tools.sh({ value: 2 })).value" }, context), store),
    )
    await shell.waited()
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
    shell.reset()

    const resumed = executeTool(tool, { durable: shell.durable })
    const result = run(resumed.phases.wait(data, context), store)
    await shell.waited()
    shell.work.get(2)!.resolve(2)
    expect((await result).output).toMatchObject({
      output: "2",
      toolCalls: [{ tool: "sh", status: "completed", input: { value: 2 } }],
      files: [{ name: "f2" }],
    })
    expect(shell.waits).toEqual([2, 2])
    expect(shell.cancelled).toEqual([])
  })

  test("a cancelled suspended run loses its snapshot and wait, and cancels the work its calls started", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(await run(phases.start({ code: "return await tools.sh({ value: 11 })" }, context), store))
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    expect(shell.cancelled).toEqual([])
    await run(phases.cancel(data, context), store)
    expect(shell.cancelled).toEqual([{ id: 11 }])
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
    const exit = await runExit(phases.wait(data, context), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
  })

  test("a run suspended by one OpenCode version resumes in the next", async () => {
    const store = CodeModeSnapshots.memory()
    const tool = registration("slow", idempotent(unreached))
    const first = slow()
    const { phases } = executeTool(tool, first.runner)
    const data = startData(
      await run(phases.start({ code: "const a = await tools.slow({ value: 1 }); return a.value + 1" }, context), store),
    )
    await first.called
    expect(await run(CodeModeTool.suspend(data.runID), store, "1.0.0")).toBe(true)
    const result = await run(executeTool(tool, first.runner).phases.wait(data, context), store, "2.0.0")
    expect(result.output).toMatchObject({
      output: "3",
      toolCalls: [{ tool: "slow", status: "completed", input: { value: 1 } }],
    })
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a snapshot in another run state format is lost, discarded, and cancels the work its calls started", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const missing = await runExit(phases.wait({ runID: "cmr_missing" }, context), store)
    expect(Exit.isFailure(missing)).toBe(true)

    const data = startData(await run(phases.start({ code: "return await tools.sh({ value: 12 })" }, context), store))
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    // Builds before the run state format saved their OpenCode version in its place.
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    await run(store.write(data.runID, { ...saved.header, fingerprint: "1.0.0" }, saved.bytes), store)
    const exit = await runExit(executeTool(tool, { durable: shell.durable }).phases.wait(data, context), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
    expect(shell.cancelled).toEqual([{ id: 12 }])
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a snapshot whose agent() host data has an old shape is lost, interrupted, and removes its snapshot", async () => {
    const store = CodeModeSnapshots.memory()
    const waits: Array<CodeModeAgents.AgentData> = []
    const cancels: Array<CodeModeAgents.AgentData> = []
    const waiting = Promise.withResolvers<void>()
    const implementation: CodeModeAgents.Implementation["agent"] = {
      start: () => Effect.succeed({ childSessionID: "ses_child" }),
      wait: (data) =>
        Effect.suspend(() => {
          waits.push(data)
          if (waits.length > 1) return Effect.succeed("stale")
          waiting.resolve()
          return Effect.never
        }),
      cancel: (data) => Effect.sync(() => void cancels.push(data)),
    }
    const agents = (): CodeModeAgents.Interface => ({
      register: () => Effect.void,
      current: Effect.succeed({
        agent: implementation,
        start: () => Effect.die("agent.start is not used"),
        llm: () => Effect.die("llm is not used"),
      }),
    })
    const { phases } = executeTool([], { agents: agents() })
    const data = startData(await run(phases.start({ code: 'return await agent("task")' }, context), store))
    await waiting.promise
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    // An older AgentData called the child session field something else.
    const bytes = rewriteHostData(saved.bytes, (record) => ({ ...record, e: ["childID", "ses_child"] }), "agent")
    await run(store.write(data.runID, saved.header, bytes), store)
    const exit = await runExit(executeTool([], { agents: agents() }).phases.wait(data, context), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
    expect(waits).toHaveLength(1)
    expect(cancels).toEqual([])
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a snapshot whose durable tool host data has an old shape is lost, cancels its work, and removes its snapshot", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(await run(phases.start({ code: "return await tools.sh({ value: 21 })" }, context), store))
    await shell.waited()
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    // An older durable tool stored its id under another name.
    const bytes = rewriteHostData(saved.bytes, (record) => ({ ...record, e: ["oldId", 21] }))
    await run(store.write(data.runID, saved.header, bytes), store)
    const exit = await runExit(executeTool(tool, { durable: shell.durable }).phases.wait(data, context), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
    expect(shell.cancelled).toEqual([{ id: 21 }])
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a snapshot whose agent() host data has an old shape stays lost even if the script catches it", async () => {
    const store = CodeModeSnapshots.memory()
    const waits: Array<CodeModeAgents.AgentData> = []
    const cancels: Array<CodeModeAgents.AgentData> = []
    const waiting = Promise.withResolvers<void>()
    const implementation: CodeModeAgents.Implementation["agent"] = {
      start: () => Effect.succeed({ childSessionID: "ses_child" }),
      wait: (data) =>
        Effect.suspend(() => {
          waits.push(data)
          if (waits.length > 1) return Effect.succeed("stale")
          waiting.resolve()
          return Effect.never
        }),
      cancel: (data) => Effect.sync(() => void cancels.push(data)),
    }
    const agents = (): CodeModeAgents.Interface => ({
      register: () => Effect.void,
      current: Effect.succeed({
        agent: implementation,
        start: () => Effect.die("agent.start is not used"),
        llm: () => Effect.die("llm is not used"),
      }),
    })
    const code = 'try { return await agent("task") } catch { return "fallback" }'
    const { phases } = executeTool([], { agents: agents() })
    const data = startData(await run(phases.start({ code }, context), store))
    await waiting.promise
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    // An older AgentData called the child session field something else.
    const bytes = rewriteHostData(saved.bytes, (record) => ({ ...record, e: ["childID", "ses_child"] }), "agent")
    await run(store.write(data.runID, saved.header, bytes), store)
    const exit = await runExit(executeTool([], { agents: agents() }).phases.wait(data, context), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
    expect(waits).toHaveLength(1)
    expect(cancels).toEqual([])
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a snapshot whose durable tool host data has an old shape stays lost even if the script catches it", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const code = 'try { return await tools.sh({ value: 21 }) } catch { return "fallback" }'
    const data = startData(await run(phases.start({ code }, context), store))
    await shell.waited()
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    // An older durable tool stored its id under another name.
    const bytes = rewriteHostData(saved.bytes, (record) => ({ ...record, e: ["oldId", 21] }))
    await run(store.write(data.runID, saved.header, bytes), store)
    const exit = await runExit(executeTool(tool, { durable: shell.durable }).phases.wait(data, context), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
    expect(shell.cancelled).toEqual([{ id: 21 }])
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("another session's snapshot is left for its own caller", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(await run(phases.start({ code: "return await tools.sh({ value: 14 })" }, context), store))
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    const exit = await runExit(phases.wait(data, { ...context, sessionID: Session.ID.make("ses_other") }), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
    // Another session's run is not this caller's to stop, so its snapshot and the work behind it stay.
    expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)
    expect(shell.cancelled).toEqual([])
  })

  test("a cancel from another session leaves the snapshot and its work alone", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(await run(phases.start({ code: "return await tools.sh({ value: 15 })" }, context), store))
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    const other = { ...context, sessionID: Session.ID.make("ses_other_session") }
    await run(phases.cancel(data, other), store)
    expect(shell.cancelled).toEqual([])
    expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a resume that fails as lost cancels the work its calls started", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(await run(phases.start({ code: "return await tools.sh({ value: 13 })" }, context), store))
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    await run(store.write(data.runID, saved.header, new Uint8Array([1, 2, 3])), store)
    const exit = await runExit(executeTool(tool, { durable: shell.durable }).phases.wait(data, context), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
    expect(shell.cancelled).toEqual([{ id: 13 }])
  })

  test("a wait registers the resumed run before removing its snapshot", async () => {
    const memory = CodeModeSnapshots.memory()
    const removing = Promise.withResolvers<void>()
    const release = Promise.withResolvers<void>()
    const store: CodeModeSnapshots.Interface = {
      ...memory,
      remove: (runID) =>
        Effect.andThen(
          Effect.promise(() => {
            removing.resolve()
            return release.promise
          }),
          memory.remove(runID),
        ),
    }
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(
      await run(phases.start({ code: "return (await tools.sh({ value: 10 })).value" }, context), store),
    )
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    shell.reset()
    const waits = shell.waits.length
    const first = run(executeTool(tool, { durable: shell.durable }).phases.wait(data, context), store)
    await removing.promise
    // With the snapshot still there, the second wait finds the run this process already registered and joins it.
    const second = run(executeTool(tool, { durable: shell.durable }).phases.wait(data, context), store)
    await shell.waited()
    shell.work.get(10)!.resolve(10)
    release.resolve()
    expect((await first).output).toMatchObject({ output: "10" })
    expect((await second).output).toMatchObject({ output: "10" })
    // Both waits joined one resumed run, which reconnected to the saved work once.
    expect(shell.waits).toHaveLength(waits + 1)
  })

  test("concurrent durable calls keep their output files in start order", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { created } = executeTool(tool, { durable: shell.durable })
    const result = run(
      created.execute(
        { code: "await Promise.all([tools.sh({ value: 1 }), tools.sh({ value: 2 })]); return 'done'" },
        context,
      ),
      store,
    )
    while (shell.waits.length < 2) {
      shell.reset()
      await shell.waited()
    }
    shell.work.get(2)!.resolve(2)
    await Bun.sleep(10)
    shell.work.get(1)!.resolve(1)
    expect((await result).output.files.map((file) => file.name)).toEqual(["f1", "f2"])
  })

  test("a durable edit-like call records the changes its result reports", async () => {
    const store = CodeModeSnapshots.memory()
    const tool = registration("edit", durableTool)
    const durable: CodeModeTool.Durable = {
      start: () => Effect.succeed({}),
      wait: () =>
        Effect.succeed({
          output: "Edited",
          metadata: { files: [{ file: "a.txt", status: "modified", additions: 1, deletions: 0, patch: "+a" }] },
        }),
      cancel: () => Effect.void,
    }
    const result = await run(
      executeTool(tool, { durable }).created.execute({ code: "return await tools.edit({ value: 1 })" }, context),
      store,
    )
    expect(result.metadata.files).toEqual([
      { file: "a.txt", status: "modified", additions: 1, deletions: 0, patch: "+a" },
    ])
  })

  test("a call's row keeps its metadata for the app, without the diffs the execute call lists", async () => {
    const store = CodeModeSnapshots.memory()
    const artifact = { id: "art_a", title: "Report" }
    const { created } = executeTool(registration("publish", unreached), {
      executeTool: () =>
        Effect.succeed({ output: "Published", metadata: { artifact, files: [{ file: "a.txt", status: "added" }] } }),
    })
    const result = await run(created.execute({ code: "return await tools.publish({ value: 1 })" }, context), store)
    expect(result.metadata.toolCalls).toMatchObject([{ status: "completed", metadata: { artifact } }])
    expect(result.metadata.toolCalls[0]?.metadata).not.toHaveProperty("files")
    // The model reads the output's rows, which leave the metadata out.
    expect(result.output.toolCalls[0]).not.toHaveProperty("metadata")
  })

  test("a script that ends before its wait, or doesn't compile, still settles on wait", async () => {
    const store = CodeModeSnapshots.memory()
    const { phases } = executeTool(registration("sh", durableTool), {})
    // Something async between start and wait, as the registry's publish of the call's data.
    const settle = (code: string) =>
      run(
        Effect.flatMap(phases.start({ code }, context), (data) =>
          Effect.andThen(Effect.sleep(5), phases.wait(startData(data), context)),
        ),
        store,
      )
    expect((await settle("return 1 + 1")).output).toMatchObject({ output: "2" })
    expect((await settle("return (")).output).toMatchObject({ error: true })
  })

  test("a wait or cancel during a slow save neither loses the run nor leaves its snapshot", async () => {
    const memory = CodeModeSnapshots.memory()
    let gate = Promise.withResolvers<void>()
    let writing = Promise.withResolvers<void>()
    const store: CodeModeSnapshots.Interface = {
      ...memory,
      write: (...args) =>
        Effect.andThen(
          Effect.promise(() => {
            writing.resolve()
            return gate.promise
          }),
          memory.write(...args),
        ),
    }
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })

    const waited = startData(await run(phases.start({ code: "return await tools.sh({ value: 5 })" }, context), store))
    await shell.waited()
    shell.reset()
    const suspending = run(CodeModeTool.suspend(waited.runID), store)
    await writing.promise
    const wait = runExit(phases.wait(waited, context), store)
    gate.resolve()
    expect(await suspending).toBe(true)
    const exit = await wait
    expect(Exit.isFailure(exit) && Exit.hasInterrupts(exit)).toBe(true)
    expect(Option.isSome(await run(store.read(waited.runID), store))).toBe(true)

    gate = Promise.withResolvers<void>()
    writing = Promise.withResolvers<void>()
    const cancelled = startData(
      await run(phases.start({ code: "return await tools.sh({ value: 6 })" }, context), store),
    )
    await shell.waited()
    const suspended = run(CodeModeTool.suspend(cancelled.runID), store)
    await writing.promise
    const cancel = run(phases.cancel(cancelled, context), store)
    gate.resolve()
    await Promise.all([suspended, cancel])
    expect(Option.isNone(await run(store.read(cancelled.runID), store))).toBe(true)
  })

  test("a suspend interrupted during its save leaves no wait or cancel hanging", async () => {
    const memory = CodeModeSnapshots.memory()
    const gate = Promise.withResolvers<void>()
    const writing = Promise.withResolvers<void>()
    const store: CodeModeSnapshots.Interface = {
      ...memory,
      write: (...args) =>
        Effect.andThen(
          Effect.promise(() => {
            writing.resolve()
            return gate.promise
          }),
          memory.write(...args),
        ),
    }
    const shell = shellWork()
    const { phases } = executeTool(registration("sh", durableTool), { durable: shell.durable })
    const waited = startData(await run(phases.start({ code: "return await tools.sh({ value: 7 })" }, context), store))
    await shell.waited()
    const fiber = Effect.runFork(
      CodeModeTool.suspend(waited.runID).pipe(Effect.provideService(CodeModeSnapshots.Service, store)),
    )
    await writing.promise
    const interrupted = Effect.runPromise(Fiber.interrupt(fiber))
    const wait = runExit(phases.wait(waited, context), store)
    const cancel = run(phases.cancel(waited, context), store)
    gate.resolve()
    await Promise.all([interrupted, cancel])
    const exit = await wait
    expect(Exit.isFailure(exit) && Exit.hasInterrupts(exit)).toBe(true)
    expect(Option.isNone(await run(store.read(waited.runID), store))).toBe(true)
  })

  test("a run whose snapshot can't be written ends unsaved instead of continuing here", async () => {
    const memory = CodeModeSnapshots.memory()
    const store: CodeModeSnapshots.Interface = { ...memory, write: () => Effect.die(new Error("disk full")) }
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner)
    const data = startData(
      await run(phases.start({ code: "const a = await tools.slow({ value: 1 }); return a.value + 1" }, context), store),
    )
    await first.called
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(false)
    // Nothing was saved, so the run is not relaunched and cannot be waited on.
    const exit = await runExit(phases.wait(data, context), store)
    expect(Exit.isFailure(exit) && Option.getOrUndefined(Exit.findErrorOption(exit))?.message).toContain("was lost")
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a cancel after a resumed run suspends again removes its snapshot", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(await run(phases.start({ code: "return await tools.sh({ value: 7 })" }, context), store))
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    shell.reset()
    const resumed = executeTool(tool, { durable: shell.durable })
    const wait = runExit(resumed.phases.wait(data, context), store)
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    expect(Exit.hasInterrupts(await wait)).toBe(true)
    // A real cancel, from the call's saved data rather than the waiter that saw the suspend.
    await run(resumed.phases.cancel({ ...data }, context), store)
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("a suspended run saves only its unsettled durable calls", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(
      await run(
        phases.start(
          {
            code: "await tools.sh({ value: 1 }); return await tools.sh({ value: 2 })",
          },
          context,
        ),
        store,
      ),
    )
    await shell.waited()
    shell.reset()
    shell.work.get(1)!.resolve(1)
    await shell.waited()
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    expect(
      Object.values(
        Schema.decodeUnknownSync(
          Schema.Struct({ state: Schema.Struct({ durable: Schema.Record(Schema.String, Schema.Unknown) }) }),
        )(saved.header).state.durable,
      ),
    ).toEqual([{ index: 1, input: { value: 2 }, name: "sh", data: { id: 2 } }])
  })

  test("a suspend saves an edit's change whose result left optional fields undefined", async () => {
    const store = CodeModeSnapshots.memory()
    const tool = registration("edit", durableTool)
    const durable: CodeModeTool.Durable = {
      start: () => Effect.succeed({}),
      wait: (_name, _tool, data) =>
        data === "first"
          ? Effect.succeed({
              output: "Edited",
              metadata: { files: [{ file: "a.txt", status: "modified", additions: undefined, patch: undefined }] },
            })
          : Effect.never,
      cancel: () => Effect.void,
    }
    let starts = 0
    const started = Promise.withResolvers<void>()
    const counting: CodeModeTool.Durable = {
      ...durable,
      start: () => Effect.sync(() => (++starts === 1 ? "first" : (started.resolve(), "second"))),
    }
    const { phases } = executeTool(tool, { durable: counting })
    const data = startData(
      await run(
        phases.start({ code: "await tools.edit({ value: 1 }); return await tools.edit({ value: 2 })" }, context),
        store,
      ),
    )
    await started.promise
    await Bun.sleep(10)
    expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
  })

  test("a durable call's saved input is null when it isn't JSON", () => {
    const cyclic: Record<string, unknown> = { value: 1 }
    cyclic.self = cyclic
    expect(CodeModeTool.jsonClone(cyclic)).toBeNull()
    expect(CodeModeTool.jsonClone(10n)).toBeNull()
    expect(CodeModeTool.jsonClone(undefined)).toBeNull()
    expect(CodeModeTool.jsonClone({ value: 1 })).toEqual({ value: 1 })
  })

  test("a resumed run whose saved rows point past its calls still gives every call a row", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(
      await run(phases.start({ code: "return (await tools.sh({ value: 5 })).value" }, context), store),
    )
    await shell.waited()
    await run(CodeModeTool.suspend(data.runID), store)
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    const state = saved.header.state as { rows: Record<string, number> }
    const rows = Object.fromEntries(Object.keys(state.rows).map((key) => [key, 5]))
    await run(store.write(data.runID, { ...saved.header, state: { ...state, rows } }, saved.bytes), store)
    shell.reset()

    const result = run(executeTool(tool, { durable: shell.durable }).phases.wait(data, context), store)
    await shell.waited()
    shell.work.get(5)!.resolve(5)
    const calls = (await result).output.toolCalls
    expect(calls.length).toBeLessThanOrEqual(2)
    expect(calls.every((call: unknown) => call !== undefined)).toBe(true)
  })

  test("a durable call that settles as its run suspends gives its output files once", async () => {
    const store = CodeModeSnapshots.memory()
    const shell = shellWork()
    const tool = registration("sh", durableTool)
    const { phases } = executeTool(tool, { durable: shell.durable })
    const data = startData(
      await run(phases.start({ code: "return (await tools.sh({ value: 6 })).value" }, context), store),
    )
    await shell.waited()
    const suspended = run(CodeModeTool.suspend(data.runID), store)
    shell.work.get(6)!.resolve(6)
    expect(await suspended).toBe(true)
    // Whether the result made it into the saved run or the resume waits again, its file is kept once.
    const result = await run(executeTool(tool, { durable: shell.durable }).phases.wait(data, context), store)
    expect(result.output).toMatchObject({ output: "6", files: [{ name: "f6" }] })
  })
  test("a durable call that settles while its run suspends records its change and files only on resume", async () => {
    const store = CodeModeSnapshots.memory()
    const tool = registration("edit", durableTool)
    let work = Promise.withResolvers<void>()
    let waited = Promise.withResolvers<void>()
    const durable: CodeModeTool.Durable = {
      start: () => Effect.succeed({}),
      // Not interruptible, so it can settle while the suspend stops the run.
      wait: () =>
        Effect.uninterruptible(
          Effect.promise(() => {
            waited.resolve()
            return work.promise
          }),
        ).pipe(
          Effect.as({
            output: "Edited",
            content: [
              { type: "file" as const, uri: `data:text/plain;base64,${btoa("a")}`, mime: "text/plain", name: "a" },
            ],
            metadata: { files: [{ file: "a.txt", status: "modified", additions: 1, deletions: 0, patch: "+a" }] },
          }),
        ),
      cancel: () => Effect.void,
    }
    const { phases } = executeTool(tool, { durable })
    const data = startData(
      await run(phases.start({ code: "await tools.edit({ value: 1 }); return 1" }, context), store),
    )
    await waited.promise
    const suspended = run(CodeModeTool.suspend(data.runID), store)
    // One tick in, the suspend has begun but not yet stopped the run: its wait settles and its result is dropped.
    await Promise.resolve()
    work.resolve()
    expect(await suspended).toBe(true)
    const saved = Option.getOrThrow(await run(store.read(data.runID), store))
    const state = saved.header.state as {
      diffs: { files: Array<unknown> }
      files: Array<unknown>
      durable: Record<string, unknown>
    }
    expect(state.diffs.files).toEqual([])
    expect(state.files).toEqual([])
    expect(Object.values(state.durable)).toEqual([{ index: 0, input: { value: 1 }, name: "edit", data: {} }])

    work = Promise.withResolvers<void>()
    waited = Promise.withResolvers<void>()
    const result = run(executeTool(tool, { durable }).phases.wait(data, context), store)
    await waited.promise
    work.resolve()
    const settled = await result
    expect(settled.metadata?.files).toEqual([
      { file: "a.txt", status: "modified", additions: 1, deletions: 0, patch: "+a" },
    ])
    expect(settled.output.files).toEqual([expect.objectContaining({ name: "a" })])
  })

  test("a GET in flight is aborted and the body comes from the request sent again on resume", async () => {
    const store = CodeModeSnapshots.memory()
    const requests: Array<string> = []
    const arrived = Promise.withResolvers<void>()
    // The first request never answers until the suspend aborts it; the resumed run's request answers at once.
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        requests.push(request.method)
        if (requests.length > 1) return new Response("again")
        arrived.resolve()
        return new Promise((resolve) =>
          request.signal.addEventListener("abort", () => resolve(new Response("aborted")), { once: true }),
        )
      },
    })
    try {
      const url = `http://127.0.0.1:${server.port}/`
      const phases = fetchPhases()
      const data = startData(
        await run(
          phases.start(
            { code: `const response = await fetch(${JSON.stringify(url)}); return await response.text()` },
            context,
          ),
          store,
        ),
      )
      await arrived.promise
      expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
      expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)

      const resumed = await run(fetchPhases().wait(data, context), store)
      expect(resumed.output).toMatchObject({ output: "again" })
      expect(requests).toEqual(["GET", "GET"])
    } finally {
      server.stop(true)
    }
  })

  test("a HEAD in flight is aborted and sent again when the run resumes", async () => {
    const store = CodeModeSnapshots.memory()
    const requests: Array<string> = []
    const arrived = Promise.withResolvers<void>()
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        requests.push(request.method)
        if (requests.length > 1) return new Response(null, { status: 204 })
        arrived.resolve()
        return new Promise((resolve) =>
          request.signal.addEventListener("abort", () => resolve(new Response(null, { status: 204 })), {
            once: true,
          }),
        )
      },
    })
    try {
      const url = `http://127.0.0.1:${server.port}/`
      const phases = fetchPhases()
      const data = startData(
        await run(
          phases.start({ code: `return (await fetch(${JSON.stringify(url)}, { method: "HEAD" })).status` }, context),
          store,
        ),
      )
      await arrived.promise
      expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
      expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)

      const resumed = await run(fetchPhases().wait(data, context), store)
      expect(resumed.output).toMatchObject({ output: "204" })
      expect(requests).toEqual(["HEAD", "HEAD"])
    } finally {
      server.stop(true)
    }
  })

  test("a lowercase post in flight blocks the suspend and runs on without a resume", async () => {
    const store = CodeModeSnapshots.memory()
    const requests: Array<string> = []
    const signals: Array<AbortSignal> = []
    const arrived = Promise.withResolvers<void>()
    const release = Promise.withResolvers<void>()
    const server = Bun.serve({
      port: 0,
      fetch: async (request) => {
        requests.push(request.method)
        signals.push(request.signal)
        arrived.resolve()
        await release.promise
        return new Response("posted")
      },
    })
    try {
      const url = `http://127.0.0.1:${server.port}/`
      const phases = fetchPhases()
      const data = startData(
        await run(
          phases.start(
            { code: `return (await fetch(${JSON.stringify(url)}, { method: "post", body: "hi" })).status` },
            context,
          ),
          store,
        ),
      )
      await arrived.promise
      const suspended = await runExit(CodeModeTool.suspend(data.runID), store)
      expect(Exit.isFailure(suspended) && String(Exit.findErrorOption(suspended).pipe(Option.getOrThrow))).toContain(
        "can't be suspended while fetch is running",
      )
      expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
      // A failed suspend must not abort the request it could not save, so the run can carry on unchanged.
      expect(signals.map((signal) => signal.aborted)).toEqual([false])

      release.resolve()
      const result = await run(phases.wait(data, context), store)
      expect(result.output).toMatchObject({ output: "200" })
      expect(requests).toEqual(["POST"])
    } finally {
      server.stop(true)
    }
  })

  test("an unconsumed response blocks a suspend without sending the request again", async () => {
    const store = CodeModeSnapshots.memory()
    const requests: Array<string> = []
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        requests.push(request.method)
        return new Response("posted")
      },
    })
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner)
    try {
      const url = `http://127.0.0.1:${server.port}/`
      const data = startData(
        await run(
          phases.start(
            {
              code: `const response = await fetch(${JSON.stringify(url)}, { method: "POST", body: "hi" }); await tools.slow({ value: 1 }); return await response.text()`,
            },
            context,
          ),
          store,
        ),
      )
      await first.called
      const suspended = await runExit(CodeModeTool.suspend(data.runID), store)
      expect(Exit.isFailure(suspended) && String(Exit.findErrorOption(suspended).pipe(Option.getOrThrow))).toContain(
        "body is still live",
      )
      expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
      // The refused suspend leaves the run and its response alone: no snapshot, no retry of the POST.
      expect(requests).toEqual(["POST"])
      await run(phases.cancel(data, context), store)
    } finally {
      server.stop(true)
    }
  })

  test("a response whose body was consumed does not block a later suspend", async () => {
    const store = CodeModeSnapshots.memory()
    const server = Bun.serve({ port: 0, fetch: () => new Response("posted") })
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner)
    try {
      const data = startData(
        await run(
          phases.start(
            {
              code: `const response = await fetch(${JSON.stringify(server.url.href)}); const text = await response.text(); await tools.slow({ value: 1 }); return { text, status: response.status }`,
            },
            context,
          ),
          store,
        ),
      )
      await first.called
      expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
      expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)
      const resumed = await run(
        executeTool(registration("slow", idempotent(unreached)), first.runner).phases.wait(data, context),
        store,
      )
      expect(resumed.output.output).toBe('{"text":"posted","status":200}')
    } finally {
      server.stop(true)
    }
  })

  test("a response the script dropped does not block a suspend", async () => {
    const store = CodeModeSnapshots.memory()
    const requests: Array<string> = []
    const server = Bun.serve({
      port: 0,
      fetch: (request) => {
        requests.push(request.method)
        return new Response("posted")
      },
    })
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner, true)
    try {
      const url = `http://127.0.0.1:${server.port}/`
      const data = startData(
        await run(
          phases.start(
            {
              code: `await fetch(${JSON.stringify(url)}, { method: "POST", body: "hi" }); await tools.slow({ value: 1 }); return 1`,
            },
            context,
          ),
          store,
        ),
      )
      await first.called
      // The script no longer holds the response; a handoff must not let its host body block the save.
      expect(await run(CodeModeTool.suspendAll, store)).toBe(true)
      expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)
      const resumed = await run(
        executeTool(registration("slow", idempotent(unreached)), first.runner, true).phases.wait(data, context),
        store,
      )
      expect(resumed.output.output).toBe("1")
      expect(requests).toEqual(["POST"])
    } finally {
      server.stop(true)
    }
  })

  test("a body reader the script still holds blocks a suspend", async () => {
    const store = CodeModeSnapshots.memory()
    const server = Bun.serve({ port: 0, fetch: () => new Response("posted") })
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner)
    try {
      const data = startData(
        await run(
          phases.start(
            {
              code: `const reader = (await fetch(${JSON.stringify(server.url.href)})).body.getReader(); await tools.slow({ value: 1 }); return (await reader.read()).value.byteLength`,
            },
            context,
          ),
          store,
        ),
      )
      await first.called
      // The script holds only the reader, which still reaches the response's live body.
      const suspended = await runExit(CodeModeTool.suspend(data.runID), store)
      expect(Exit.isFailure(suspended) && String(Exit.findErrorOption(suspended).pipe(Option.getOrThrow))).toContain(
        "body is still live",
      )
      expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
      await run(phases.cancel(data, context), store)
    } finally {
      server.stop(true)
    }
  })

  test("a body reader the script read to the end does not block a suspend", async () => {
    const store = CodeModeSnapshots.memory()
    const server = Bun.serve({ port: 0, fetch: () => new Response("posted") })
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner)
    try {
      const data = startData(
        await run(
          phases.start(
            {
              code: `const reader = (await fetch(${JSON.stringify(server.url.href)})).body.getReader(); let n = 0; for (let step = await reader.read(); !step.done; step = await reader.read()) n += step.value.byteLength; await tools.slow({ value: 1 }); return n`,
            },
            context,
          ),
          store,
        ),
      )
      await first.called
      // The reader came back done, so the body it still holds has nothing left to deliver.
      expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
      const resumed = await run(
        executeTool(registration("slow", idempotent(unreached)), first.runner).phases.wait(data, context),
        store,
      )
      expect(resumed.output.output).toBe("6")
    } finally {
      server.stop(true)
    }
  })

  test("invalid JSON consumes the body, so it does not block a later suspend", async () => {
    const store = CodeModeSnapshots.memory()
    const server = Bun.serve({ port: 0, fetch: () => new Response("not json") })
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner)
    try {
      const data = startData(
        await run(
          phases.start(
            {
              code: `const response = await fetch(${JSON.stringify(server.url.href)}); try { await response.json() } catch {} await tools.slow({ value: 1 }); return 1`,
            },
            context,
          ),
          store,
        ),
      )
      await first.called
      // json() reads the whole body before it rejects, so the response cannot deliver anything after the restart.
      expect(await run(CodeModeTool.suspend(data.runID), store)).toBe(true)
      expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)
      const resumed = await run(
        executeTool(registration("slow", idempotent(unreached)), first.runner).phases.wait(data, context),
        store,
      )
      expect(resumed.output.output).toBe("1")
    } finally {
      server.stop(true)
    }
  })

  test("calling text on a body a reader already locked does not mark it read", async () => {
    const store = CodeModeSnapshots.memory()
    const server = Bun.serve({ port: 0, fetch: () => new Response("posted") })
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner)
    try {
      const data = startData(
        await run(
          phases.start(
            {
              code: `const response = await fetch(${JSON.stringify(server.url.href)}); const reader = response.body.getReader(); try { await response.text() } catch {} await tools.slow({ value: 1 }); return 1`,
            },
            context,
          ),
          store,
        ),
      )
      await first.called
      const suspended = await runExit(CodeModeTool.suspend(data.runID), store)
      expect(Exit.isFailure(suspended) && String(Exit.findErrorOption(suspended).pipe(Option.getOrThrow))).toContain(
        "body is still live",
      )
      expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
      await run(phases.cancel(data, context), store)
    } finally {
      server.stop(true)
    }
  })
})

describe("suspending every run for a planned handoff", () => {
  test("saves a run waiting on a detachable call", async () => {
    const store = CodeModeSnapshots.memory()
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner, true)
    const data = startData(
      await run(phases.start({ code: "return (await tools.slow({ value: 1 })).output" }, context), store),
    )
    await first.called
    expect(await run(CodeModeTool.suspendAll, store)).toBe(true)
    expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)
  })

  test("reports a blocked run unsaved and its cancel stops the inner work", async () => {
    const store = CodeModeSnapshots.memory()
    const called = Promise.withResolvers<void>()
    const cancelled = Promise.withResolvers<void>()
    const { phases } = executeTool(
      registration("block", unreached),
      {
        executeTool: () =>
          Effect.sync(() => called.resolve()).pipe(
            Effect.andThen(Effect.never),
            Effect.onInterrupt(() => Effect.sync(() => cancelled.resolve())),
            Effect.as({ output: "done" }),
          ),
      },
      true,
    )
    const data = startData(
      await run(phases.start({ code: "return (await tools.block({ value: 1 })).output" }, context), store),
    )
    await called.promise
    const started = Date.now()
    // A call that can't be detached has no second attempt: the run is left to its call's cancel.
    expect(await run(CodeModeTool.suspendAll, store)).toBe(true)
    expect(Date.now() - started).toBeLessThan(1_000)
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
    await run(phases.cancel(data, context), store)
    await cancelled.promise
  })

  test("does nothing without full Code Mode", async () => {
    const store = CodeModeSnapshots.memory()
    const called = Promise.withResolvers<void>()
    const { phases } = executeTool(registration("block", unreached), {
      executeTool: () =>
        Effect.sync(() => called.resolve()).pipe(Effect.andThen(Effect.never), Effect.as({ output: "done" })),
    })
    const data = startData(
      await run(phases.start({ code: "return (await tools.block({ value: 1 })).output" }, context), store),
    )
    await called.promise
    expect(await run(CodeModeTool.suspendAll, store)).toBe(false)
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
    await run(phases.cancel(data, context), store)
  })

  test("reports a failed write unsaved, and its running waiter ends interrupted", async () => {
    const memory = CodeModeSnapshots.memory()
    const writing = Promise.withResolvers<void>()
    const gate = Promise.withResolvers<void>()
    const store: CodeModeSnapshots.Interface = {
      ...memory,
      write: () =>
        Effect.andThen(
          Effect.promise(() => {
            writing.resolve()
            return gate.promise
          }),
          Effect.die(new Error("disk full")),
        ),
    }
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner, true)
    const data = startData(
      await run(phases.start({ code: "const a = await tools.slow({ value: 1 }); return a.value + 1" }, context), store),
    )
    await first.called
    const suspending = run(CodeModeTool.suspend(data.runID), store)
    await writing.promise
    // The waiter joins while the failed write is still in flight, so it sees the run stop without a snapshot.
    const waiting = runExit(phases.wait(data, context), store)
    gate.resolve()
    expect(await suspending).toBe(false)
    const exit = await waiting
    expect(Exit.isFailure(exit) && Exit.hasInterrupts(exit)).toBe(true)
    expect(await run(CodeModeTool.suspendAll, store)).toBe(false)
    expect(Option.isNone(await run(memory.read(data.runID), memory))).toBe(true)
  })

  test("reports a failed write unsaved from the handoff's own save pass", async () => {
    const memory = CodeModeSnapshots.memory()
    const store: CodeModeSnapshots.Interface = {
      ...memory,
      // Throw while preparing the write, so the failure is a defect rather than a SuspendError.
      write: () => {
        throw new Error("disk full")
      },
    }
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner, true)
    const data = startData(
      await run(phases.start({ code: "const a = await tools.slow({ value: 1 }); return a.value + 1" }, context), store),
    )
    await first.called
    expect(await run(CodeModeTool.suspendAll, store)).toBe(true)
    expect(Option.isNone(await run(memory.read(data.runID), memory))).toBe(true)
    await run(phases.cancel(data, context), store)
  })

  test("cancels saved runs and removes their snapshots when a handoff is discarded", async () => {
    const store = CodeModeSnapshots.memory()
    const first = slow()
    const { phases } = executeTool(registration("slow", idempotent(unreached)), first.runner, true)
    const data = startData(
      await run(phases.start({ code: "return (await tools.slow({ value: 1 })).output" }, context), store),
    )
    await first.called
    expect(await run(CodeModeTool.suspendAll, store)).toBe(true)
    expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)
    await run(CodeModeTool.discardSaved, store)
    expect(Option.isNone(await run(store.read(data.runID), store))).toBe(true)
  })

  test("saves a fetch-only script with no daemon or terminal", async () => {
    const store = CodeModeSnapshots.memory()
    const called = Promise.withResolvers<void>()
    const held = Promise.withResolvers<Response>()
    await using server = Bun.serve({
      port: 0,
      fetch: () => {
        called.resolve()
        return held.promise
      },
    })
    // The script's only outside work is a GET in flight, which fetch lets a suspend abort and send again on resume.
    const { phases } = executeTool(registration("unused", unreached), {}, true)
    try {
      const data = startData(
        await run(
          phases.start({ code: `return (await fetch(${JSON.stringify(server.url.href)})).status` }, context),
          store,
        ),
      )
      await called.promise
      // The endpoint's hook: begin has run, and nothing but this server prepares the scripts. No daemon exists.
      expect(await run(CodeModeTool.suspendAll, store)).toBe(true)
      expect(Option.isSome(await run(store.read(data.runID), store))).toBe(true)
    } finally {
      held.resolve(new Response("ok"))
      await run(CodeModeTool.discardSaved, store)
    }
  })

  test("refuses a new full script while a handoff is in flight, and allows it again once it ends", async () => {
    const store = CodeModeSnapshots.memory()
    const signal = await Effect.runPromise(ServerHandoff.make({ ttl: Duration.seconds(10) }))
    const full = executeTool(registration("unused", unreached), {}, true, signal)
    const plain = executeTool(registration("unused", unreached), {})
    signal.begin()
    const refused = await runExit(full.phases.start({ code: "return 1" }, context), store)
    expect(Exit.isFailure(refused) && Option.getOrUndefined(Exit.findErrorOption(refused))?.message).toContain(
      "server is restarting",
    )
    // Flag off is untouched by the handoff.
    const plainData = startData(await run(plain.phases.start({ code: "return 1" }, context), store))
    await run(plain.phases.cancel(plainData, context), store)
    signal.clear()
    const data = startData(await run(full.phases.start({ code: "return 1" }, context), store))
    await run(full.phases.cancel(data, context), store)
  })
})
