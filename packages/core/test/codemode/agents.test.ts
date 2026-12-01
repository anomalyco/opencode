import { describe, expect, test } from "bun:test"
import { CodeMode } from "@opencode/codemode"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { Agent } from "@opencode/core/agent"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { CallID } from "@opencode/schema/tool"
import { Effect, Fiber, Result } from "effect"
import { noToolCalls } from "../lib/tool"

const runtime = CodeMode.make({ tools: {}, extensions: [CodeModeAgents.extension] })

// A new object per run: the extension keys its limit state by it, as each execute call does.
const makeExecution = (): CodeModeExecution.Service["Service"] => ({
  sessionID: SessionSchema.ID.make("ses_test"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_test"),
  id: CallID.make("call_test"),
  progress: () => Effect.void,
  tool: noToolCalls,
  signal: new AbortController().signal,
})

const provide = <A, E>(
  implementation: CodeModeAgents.Implementation | undefined,
  effect: Effect.Effect<A, E, CodeModeAgents.Service | CodeModeExecution.Service>,
  context = makeExecution(),
) =>
  effect.pipe(
    Effect.provideService(
      CodeModeAgents.Service,
      CodeModeAgents.Service.of({ register: () => Effect.void, current: Effect.succeed(implementation) }),
    ),
    Effect.provideService(CodeModeExecution.Service, context),
  )

const executeWith = (implementation: CodeModeAgents.Implementation | undefined, code: string) =>
  Effect.runPromise(provide(implementation, runtime.execute(code)))

// No session: the arguments are checked before agent() or llm() look for one.
const execute = (code: string) => executeWith(undefined, code)

const output = (schema: unknown) => {
  const result = CodeModeAgents.output(schema)
  if (Result.isFailure(result)) throw new Error(result.failure)
  return result.success
}

describe("output and check", () => {
  const findings = output({
    type: "object",
    properties: {
      findings: {
        type: "array",
        items: {
          type: "object",
          properties: { file: { type: "string" }, severity: { enum: ["low", "high"] } },
          required: ["file", "severity"],
        },
      },
    },
    required: ["findings"],
  })

  test("accepts a matching value", () => {
    const value = { findings: [{ file: "a.ts", severity: "high" }] }
    expect(CodeModeAgents.check(findings, value)).toEqual(Result.succeed(value))
  })

  test("names every path to fix, for the model to correct", () => {
    const result = CodeModeAgents.check(findings, { findings: [{ file: 1, severity: "urgent" }, {}] })
    expect(Result.isFailure(result)).toBe(true)
    if (Result.isSuccess(result)) return
    expect(result.failure).toContain("findings[0].file")
    expect(result.failure).toContain("findings[0].severity")
    expect(result.failure).toContain("findings[1]")
  })

  test("wraps a non-object root for the model and unwraps it for the script", () => {
    const raw = {
      type: "array",
      items: { type: "object", properties: { file: { type: "string" } }, required: ["file"] },
    }
    const schema = output(raw)
    expect(schema.wrapped).toBe(true)
    expect(schema.json.required).toEqual(["value"])
    expect(CodeModeAgents.rawSchema(schema)).toEqual(raw)
    expect(CodeModeAgents.check(schema, { value: [{ file: "a.ts" }] })).toEqual(Result.succeed([{ file: "a.ts" }]))
    expect(CodeModeAgents.checkValue(schema, [{ file: "a.ts" }], true)).toEqual(Result.succeed([{ file: "a.ts" }]))
    expect(CodeModeAgents.checkValue(schema, [{ file: "a.ts" }], false)).toEqual(Result.succeed([{ file: "a.ts" }]))
    expect(CodeModeAgents.checkValue(schema, { value: [{ file: "a.ts" }] }, false)).toEqual(
      Result.succeed([{ file: "a.ts" }]),
    )
  })

  test("keeps pattern in JSON Schema for the model without failing compilation", () => {
    const schema = output({
      type: "object",
      properties: {
        code: { type: "string", pattern: "^[A-Z]{3}$" },
        count: { type: "integer", minimum: 0 },
      },
      required: ["code", "count"],
    })
    expect(CodeModeAgents.check(schema, { code: "ABC", count: 1 })).toEqual(Result.succeed({ code: "ABC", count: 1 }))
    expect(Result.isFailure(CodeModeAgents.check(schema, { code: "ABC", count: -1 }))).toBe(true)
  })

  test("rejects what is not a usable schema before any model call", () => {
    expect(Result.isFailure(CodeModeAgents.output("findings"))).toBe(true)
    expect(Result.isFailure(CodeModeAgents.output([{ type: "string" }]))).toBe(true)
  })
})

describe("agent() and llm() arguments", () => {
  const failure = async (code: string) => {
    const result = await execute(code)
    if (result.ok) throw new Error("expected failure")
    return result.error.message
  }

  test("an empty prompt, unknown option or bad schema fails with what to change", async () => {
    expect(await failure(`await agent("x")`)).toContain("not available in this session")
    expect(await failure(`await agent("")`)).toContain("non-empty prompt")
    expect(await failure(`await agent("x", { shema: {} })`)).toContain(
      "valid options: agent, model, effort, label, schema, retries",
    )
    expect(await failure(`await llm("x", { schema: "string" })`)).toContain("schema must be a JSON Schema object")
    expect(await failure(`await llm("x", { effort: "turbo" })`)).toContain("valid options:")
  })
})

describe("agent() and llm() runs", () => {
  const barrier = (size: number) => {
    let entered = 0
    const release = Promise.withResolvers<void>()
    return () => {
      entered++
      if (entered === size) release.resolve()
      return release.promise
    }
  }

  const agent = (
    overrides: Partial<CodeModeAgents.Implementation["agent"]> = {},
  ): CodeModeAgents.Implementation["agent"] => ({
    start: () => Effect.succeed({ childSessionID: "ses_child" }),
    wait: () => Effect.succeed("done"),
    cancel: () => Effect.void,
    ...overrides,
  })

  const implementation = (overrides: Partial<CodeModeAgents.Implementation>): CodeModeAgents.Implementation => ({
    agent: agent(),
    llm: () => Effect.succeed("done"),
    ...overrides,
  })

  test("runs more than 16 agents at once", async () => {
    const enter = barrier(20)
    const calls = Array.from({ length: 20 }, (_, index) => `agent("task ${index}")`)
    const result = await executeWith(
      implementation({ agent: agent({ wait: () => Effect.promise(enter) }) }),
      `return (await Promise.all([${calls.join(", ")}])).length`,
    )
    expect(result).toMatchObject({ ok: true, value: 20 })
  })

  test("runs more than 32 llm() calls at once", async () => {
    const enter = barrier(40)
    const calls = Array.from({ length: 40 }, (_, index) => `llm("task ${index}")`)
    const result = await executeWith(
      implementation({ llm: () => Effect.promise(enter) }),
      `return (await Promise.all([${calls.join(", ")}])).length`,
    )
    expect(result).toMatchObject({ ok: true, value: 40 })
  })

  test("has no total call cap", async () => {
    const result = await executeWith(
      implementation({}),
      ["let count = 0", ...Array.from({ length: 101 }, () => `await agent("task")\ncount++`), "return count"].join(
        "\n",
      ),
    )
    expect(result).toMatchObject({ ok: true, value: 101 })
  })

  test("stops starting calls after a usage or rate limit", async () => {
    let calls = 0
    const result = await executeWith(
      implementation({
        agent: agent({
          start: () =>
            Effect.suspend(() => {
              calls++
              return Effect.fail(new CodeModeAgents.CallError({ message: "rate limited", limit: true }))
            }),
        }),
      }),
      `try { await agent("first", { retries: 3 }) } catch (error) {}\ntry { await agent("second") } catch (error) { return error.message }`,
    )
    expect(calls).toBe(1)
    expect(result).toMatchObject({
      ok: true,
      value: "agent() was not started: an earlier call hit a limit (rate limited).",
    })
  })

  test("retries failures that are not limits", async () => {
    let calls = 0
    const result = await executeWith(
      implementation({
        llm: () =>
          Effect.suspend(() => {
            calls++
            if (calls < 3) return Effect.fail(new CodeModeAgents.CallError({ message: "temporary", limit: false }))
            return Effect.succeed("recovered")
          }),
      }),
      `return await llm("task", { retries: 2 })`,
    )
    expect(calls).toBe(3)
    expect(result).toMatchObject({ ok: true, value: "recovered" })
  })
})

describe("durable agent() and idempotent llm()", () => {
  const latch = <A = void>() => {
    let resolve!: (value: A) => void
    const promise = new Promise<A>((done) => (resolve = done))
    return { promise, resolve }
  }

  const suspendedOf = (outcome: CodeMode.Outcome): CodeMode.Suspended => {
    if (outcome.ok !== "suspended") throw new Error(`expected a suspend, got ${JSON.stringify(outcome)}`)
    return outcome
  }

  const background = (
    implementation: CodeModeAgents.Implementation,
    program: CodeMode.Program<CodeModeAgents.Service | CodeModeExecution.Service, unknown>,
    context = makeExecution(),
  ) => {
    const fiber = Effect.runFork(provide(implementation, program.run(), context))
    return { result: Fiber.join(fiber), suspend: program.suspend() }
  }

  const resumeWith = (
    implementation: CodeModeAgents.Implementation,
    state: CodeMode.Snapshot,
    hooks?: CodeMode.Hooks,
  ) =>
    background(
      implementation,
      CodeMode.make({
        tools: {},
        extensions: [CodeModeAgents.extension],
        ...(hooks === undefined ? {} : { hooks }),
      }).resume(CodeMode.toBytes(state)),
    )

  const agent = (
    overrides: Partial<CodeModeAgents.Implementation["agent"]> = {},
  ): CodeModeAgents.Implementation["agent"] => ({
    start: () => Effect.succeed({ childSessionID: "ses_child" }),
    wait: () => Effect.succeed("done"),
    cancel: () => Effect.void,
    ...overrides,
  })

  const implementationWith = (overrides: Partial<CodeModeAgents.Implementation>): CodeModeAgents.Implementation => ({
    agent: agent(),
    llm: () => Effect.succeed("done"),
    ...overrides,
  })

  /** A wait whose attempts the test answers by hand, checking structured answers against the input's schema. */
  const manualWait = () => {
    const attempts: Array<{
      data: CodeModeAgents.AgentData
      input: CodeModeAgents.AgentInput
      interrupted: boolean
      answer: (value: unknown) => void
    }> = []
    let waiting = latch()
    return {
      attempts,
      waiting: () => waiting.promise,
      reset: () => {
        waiting = latch()
      },
      wait: (data: CodeModeAgents.AgentData, input: CodeModeAgents.AgentInput) =>
        Effect.callback<unknown, CodeModeAgents.CallError>((resume) => {
          const attempt = {
            data,
            input,
            interrupted: false,
            answer: (value: unknown) => {
              const checked =
                input.output === undefined ? Result.succeed(value) : CodeModeAgents.check(input.output, value)
              resume(
                Result.isSuccess(checked)
                  ? Effect.succeed(checked.success)
                  : Effect.fail(new CodeModeAgents.CallError({ message: checked.failure, limit: false })),
              )
            },
          }
          attempts.push(attempt)
          waiting.resolve()
          return Effect.sync(() => void (attempt.interrupted = true))
        }),
    }
  }

  test("suspends an in-flight llm() without firing after, then reruns it in a fresh runtime", async () => {
    const attempts: Array<{ interrupted: boolean; answer: (value: string) => void }> = []
    let called = latch()
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "extension.before": (call) => Effect.sync(() => void events.push(`before ${call.name}`)),
      "extension.after": (call, result) => Effect.sync(() => void events.push(`after ${call.name} ${result.status}`)),
    }
    const program = CodeMode.make({ tools: {}, extensions: [CodeModeAgents.extension], hooks }).program(
      `return await llm("task")`,
      undefined,
      { runId: "llm-resume" },
    )
    const implementation = implementationWith({
      llm: () =>
        Effect.callback<string>((resume) => {
          const attempt = {
            interrupted: false,
            answer: (value: string) => resume(Effect.succeed(value)),
          }
          attempts.push(attempt)
          called.resolve()
          return Effect.sync(() => void (attempt.interrupted = true))
        }),
    })
    const run = background(implementation, program)
    await called.promise
    expect(attempts).toHaveLength(1)
    expect(events).toEqual(["before llm"])

    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(suspendedOf(await Effect.runPromise(run.result))).toBe(suspended)
    // The call is kept queued under the key its resumed run calls again.
    expect(JSON.stringify(suspended.state)).toContain("llm-resume:0")
    expect(attempts[0]!.interrupted).toBe(true)
    // Detaching to suspend does not fire extension.after.
    expect(events).toEqual(["before llm"])

    called = latch()
    const resumed = resumeWith(implementation, suspended.state, hooks)
    await called.promise
    expect(attempts).toHaveLength(2)
    attempts[1]!.answer("done")
    expect(await Effect.runPromise(resumed.result)).toMatchObject({ ok: true, value: "done" })
    expect(events).toEqual(["before llm", "before llm", "after llm success"])
  })

  test("suspends while agent() waits, leaves the child running, and reconnects on resume", async () => {
    const starts: Array<CodeModeAgents.AgentInput> = []
    const cancels: Array<CodeModeAgents.AgentData> = []
    const waits = manualWait()
    const implementation = implementationWith({
      agent: agent({
        start: (input) =>
          Effect.sync(() => {
            starts.push(input)
            return { childSessionID: "ses_child" }
          }),
        wait: waits.wait,
        cancel: (data) => Effect.sync(() => void cancels.push(data)),
      }),
    })
    const run = background(
      implementation,
      runtime.program(`return await agent("task")`, undefined, { runId: "agent-resume" }),
    )
    await waits.waiting()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    // Suspend detaches the wait: the child keeps running, and cancel is never called.
    expect(cancels).toEqual([])
    expect(waits.attempts[0]!.interrupted).toBe(true)

    waits.reset()
    const resumed = resumeWith(implementation, suspended.state)
    await waits.waiting()
    expect(starts).toHaveLength(1)
    expect(starts[0]!.prompt).toBe("task")
    expect(waits.attempts[1]!.data).toEqual({ childSessionID: "ses_child" })
    expect(cancels).toEqual([])
    waits.attempts[1]!.answer("hello")
    expect(await Effect.runPromise(resumed.result)).toMatchObject({ ok: true, value: "hello" })
  })

  test("re-reads the schema from the call's arguments on resume and returns the checked value", async () => {
    const starts: Array<CodeModeAgents.AgentInput> = []
    const waits = manualWait()
    const implementation = implementationWith({
      agent: agent({
        start: (input) =>
          Effect.sync(() => {
            starts.push(input)
            return { childSessionID: "ses_child" }
          }),
        wait: waits.wait,
      }),
    })
    const run = background(
      implementation,
      runtime.program(
        `return await agent("find bugs", { schema: { type: "object", properties: { bugs: { type: "array", items: { type: "string" } } }, required: ["bugs"], additionalProperties: false } })`,
        undefined,
        { runId: "agent-schema" },
      ),
    )
    await waits.waiting()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    expect(waits.attempts[0]!.input.output?.wrapped).toBe(false)

    waits.reset()
    const resumed = resumeWith(implementation, suspended.state)
    await waits.waiting()
    expect(starts).toHaveLength(1)
    expect(waits.attempts[1]!.input.output?.json).toEqual({
      type: "object",
      properties: { bugs: { type: "array", items: { type: "string" } } },
      required: ["bugs"],
      additionalProperties: false,
    })
    waits.attempts[1]!.answer({ bugs: ["off by one"] })
    expect(await Effect.runPromise(resumed.result)).toMatchObject({
      ok: true,
      value: { bugs: ["off by one"] },
    })
  })

  test("an aborted run calls cancel() once with the child session", async () => {
    const cancels: Array<CodeModeAgents.AgentData> = []
    const waits = manualWait()
    const program = runtime.program(`return await agent("task")`, undefined, { runId: "agent-cancel" })
    const fiber = Effect.runFork(
      provide(
        implementationWith({
          agent: agent({
            wait: waits.wait,
            cancel: (data) => Effect.sync(() => void cancels.push(data)),
          }),
        }),
        program.run(),
      ),
    )
    await waits.waiting()
    await Effect.runPromise(Fiber.interrupt(fiber))
    expect(cancels).toEqual([{ childSessionID: "ses_child" }])
  })

  test("blocks suspend while start() is still creating the child, and leaves the run going", async () => {
    const started = latch()
    const release = latch()
    const waits = manualWait()
    const implementation = implementationWith({
      agent: agent({
        start: () =>
          Effect.gen(function* () {
            started.resolve()
            yield* Effect.promise(() => release.promise)
            return { childSessionID: "ses_child" }
          }),
        wait: waits.wait,
      }),
    })
    const program = runtime.program(`return await agent("task")`, undefined, { runId: "agent-start" })
    const fiber = Effect.runFork(provide(implementation, program.run()))
    await started.promise
    const error = await Effect.runPromise(Effect.flip(program.suspend()))
    expect(error.running).toEqual([{ key: "agent-start:0", path: "agent" }])

    release.resolve()
    await waits.waiting()
    waits.attempts[0]!.answer("done")
    expect(await Effect.runPromise(Fiber.join(fiber))).toMatchObject({ ok: true, value: "done" })
  })
})
