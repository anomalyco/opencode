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

// No session: the arguments are checked before agent(), agent.start() or llm() look for one.
const execute = (code: string) => executeWith(undefined, code)

const output = (schema: unknown) => {
  const result = CodeModeAgents.output(schema)
  if (Result.isFailure(result)) throw new Error(result.failure)
  return result.success
}

const makeWorker = (
  id: string,
  overrides: Partial<CodeModeAgents.Worker> = {},
  gate?: CodeModeAgents.TurnGate,
): CodeModeAgents.Worker => {
  const wrap = gate ?? ((effect) => effect)
  return {
    id,
    ask: (input) => wrap(overrides.ask ? overrides.ask(input) : Effect.succeed("done"), input.retries ?? 0),
    jobs: overrides.jobs ?? (() => Effect.succeed([])),
    stop: overrides.stop ?? (() => Effect.void),
    close: overrides.close ?? (() => Effect.void),
  }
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
    const schema = output({
      type: "array",
      items: { type: "object", properties: { file: { type: "string" } }, required: ["file"] },
    })
    expect(schema.wrapped).toBe(true)
    expect(schema.json.required).toEqual(["value"])
    expect(CodeModeAgents.check(schema, { value: [{ file: "a.ts" }] })).toEqual(Result.succeed([{ file: "a.ts" }]))
  })

  test("moves $defs to the wrapper so refs in a wrapped schema still resolve", () => {
    const schema = output({
      type: "array",
      items: { $ref: "#/$defs/finding" },
      $defs: { finding: { type: "object", properties: { file: { type: "string" } }, required: ["file"] } },
    })
    expect(CodeModeAgents.check(schema, { value: [{ file: "a.ts" }] })).toEqual(Result.succeed([{ file: "a.ts" }]))
    expect(Result.isFailure(CodeModeAgents.check(schema, { value: [{ file: 1 }] }))).toBe(true)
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

describe("agent(), agent.start() and llm() arguments", () => {
  const failure = async (code: string) => {
    const result = await execute(code)
    if (result.ok) throw new Error("expected failure")
    return result.error.message
  }

  test("an empty prompt, unknown option or bad schema fails with what to change", async () => {
    expect(await failure(`await agent("x")`)).toContain("not available in this session")
    expect(await failure(`await agent("")`)).toContain("non-empty prompt")
    expect(await failure(`await agent("x", { shema: {} })`)).toContain(
      "valid options: agent, model, label, schema, retries",
    )
    const startInvalid = await failure(`await agent.start({ unknown: true })`)
    expect(startInvalid).toContain("agent.start() options are invalid")
    expect(startInvalid).toContain("valid options: agent, model, label")
    expect(await failure(`await llm("x", { schema: "string" })`)).toContain("schema must be a JSON Schema object")
    expect(await failure(`await llm("x", { effort: "low" })`)).toContain("valid options:")
  })

  test("exposes agent.start on agent and removes the separate agents global", async () => {
    const result = await execute(`return [typeof agent, typeof agent.start, typeof agents]`)
    expect(result).toMatchObject({ ok: true, value: ["function", "function", "undefined"] })
    expect(CodeModeAgents.display("agent.start", [{ label: "worker", agent: "explore" }])).toEqual({
      label: "worker",
      agent: "explore",
    })
  })

  test("handle.ask() validates prompt, options, retries, and schema", async () => {
    const impl: CodeModeAgents.Implementation = {
      agent: {
        start: () => Effect.succeed({ childSessionID: "ses_child" }),
        wait: () => Effect.succeed("done"),
        cancel: () => Effect.void,
      },
      start: () => Effect.succeed(makeWorker("w1")),
      llm: () => Effect.succeed("done"),
    }
    const checkFail = async (code: string) => {
      const result = await executeWith(impl, `const w = await agent.start()\n${code}`)
      if (result.ok) throw new Error("expected failure")
      return result.error.message
    }
    expect(await checkFail(`await w.ask("")`)).toContain("non-empty prompt")
    expect(await checkFail(`await w.ask("x", { bogus: 1 })`)).toContain("valid options: schema, retries")
    expect(await checkFail(`await w.ask("x", { retries: 4 })`)).toContain("valid options: schema, retries")
    expect(await checkFail(`await w.ask("x", { schema: "bad" })`)).toContain("schema must be a JSON Schema object")
  })
})

describe("agent(), agent.start() and llm() runs", () => {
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
    start: (input) => Effect.succeed(makeWorker("w1", {}, input.gate)),
    llm: () => Effect.succeed("done"),
    ...overrides,
  })

  test("passes model#variant through to agent(), agent.start() and llm()", async () => {
    const models: Array<string | undefined> = []
    const result = await executeWith(
      implementation({
        agent: agent({
          start: (input) =>
            Effect.sync(() => {
              models.push(input.model)
              return { childSessionID: "ses_child" }
            }),
        }),
        start: (input) =>
          Effect.sync(() => {
            models.push(input.model)
            return makeWorker("w1")
          }),
        llm: (input) =>
          Effect.sync(() => {
            models.push(input.model)
            return "done"
          }),
      }),
      `await agent("x", { model: "openai/gpt-5#low" })
await agent.start({ model: "openai/gpt-5#thinking" })
await llm("x", { model: "openai/gpt-5#high" })`,
    )
    expect(result.ok).toBe(true)
    expect(models).toEqual(["openai/gpt-5#low", "openai/gpt-5#thinking", "openai/gpt-5#high"])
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

  test("stops starting calls after a usage or rate limit across agent(), w.ask(), agent.start() and llm()", async () => {
    let calls = 0
    const result = await executeWith(
      implementation({
        agent: agent({
          start: () => {
            calls++
            return Effect.succeed({ childSessionID: "ses_unexpected" })
          },
        }),
        start: (input) =>
          Effect.succeed(
            makeWorker(
              "w_limit",
              {
                ask: () =>
                  Effect.suspend(() => {
                    calls++
                    return Effect.fail(new CodeModeAgents.CallError({ message: "rate limited", limit: true }))
                  }),
              },
              input.gate,
            ),
          ),
        llm: () => {
          calls++
          return Effect.succeed("unexpected")
        },
      }),
      [
        `const w = await agent.start()`,
        `try { await w.ask("first", { retries: 3 }) } catch {}`,
        `const errors = []`,
        `try { await agent("blocked") } catch (e) { errors.push(e.message) }`,
        `try { await w.ask("second") } catch (e) { errors.push(e.message) }`,
        `try { await agent.start() } catch (e) { errors.push(e.message) }`,
        `try { await llm("third") } catch (e) { errors.push(e.message) }`,
        `return errors`,
      ].join("\n"),
    )
    expect(calls).toBe(1)
    expect(result).toMatchObject({
      ok: true,
      value: [
        "agent() was not started: an earlier call hit a limit (rate limited).",
        "agent() was not started: an earlier call hit a limit (rate limited).",
        "agent() was not started: an earlier call hit a limit (rate limited).",
        "llm() was not started: an earlier call hit a limit (rate limited).",
      ],
    })
  })

  test("retries non-limit failures in llm() and w.ask()", async () => {
    let llmCalls = 0
    let askCalls = 0
    const result = await executeWith(
      implementation({
        start: (input) =>
          Effect.succeed(
            makeWorker(
              "w_retry",
              {
                ask: () =>
                  Effect.suspend(() => {
                    askCalls++
                    if (askCalls < 2)
                      return Effect.fail(new CodeModeAgents.CallError({ message: "transient", limit: false }))
                    return Effect.succeed("ask-ok")
                  }),
              },
              input.gate,
            ),
          ),
        llm: () =>
          Effect.suspend(() => {
            llmCalls++
            if (llmCalls < 3) return Effect.fail(new CodeModeAgents.CallError({ message: "temporary", limit: false }))
            return Effect.succeed("llm-ok")
          }),
      }),
      `const w = await agent.start()\nreturn [await w.ask("go", { retries: 2 }), await llm("task", { retries: 2 })]`,
    )
    expect(askCalls).toBe(2)
    expect(llmCalls).toBe(3)
    expect(result).toMatchObject({ ok: true, value: ["ask-ok", "llm-ok"] })
  })

  test("exposes id, ask, jobs, stop, close and auto-closes handles on return and error", async () => {
    const events: Array<string> = []
    let nextID = 0
    const impl = implementation({
      start: (input) =>
        Effect.sync(() => {
          const id = `w_${++nextID}`
          return makeWorker(
            id,
            {
              ask: (askInput) => Effect.succeed(`${id}:${askInput.message}`),
              jobs: () =>
                Effect.succeed([
                  { id: "sh_1", kind: "shell", title: "sleep 1", command: "sleep 1", status: "running", startedAt: 10 },
                  { id: "cm_1", kind: "codemode", title: "Code Mode script", status: "running", startedAt: 20 },
                ]),
              stop: () => Effect.sync(() => void events.push(`stop:${id}`)),
              close: () => Effect.sync(() => void events.push(`close:${id}`)),
            },
            input.gate,
          )
        }),
    })
    const ok = await executeWith(
      impl,
      [
        `const w = await agent.start({ label: "worker" })`,
        `const reply = await w.ask("hello")`,
        `const running = await w.jobs()`,
        `await w.stop()`,
        `const oneShot = await agent("quick check")`,
        `return { id: w.id, reply, running, oneShot }`,
      ].join("\n"),
    )
    expect(ok).toMatchObject({
      ok: true,
      value: {
        id: "w_1",
        reply: "w_1:hello",
        running: [
          { id: "sh_1", kind: "shell", title: "sleep 1", command: "sleep 1", status: "running", startedAt: 10 },
          { id: "cm_1", kind: "codemode", title: "Code Mode script", status: "running", startedAt: 20 },
        ],
        oneShot: "done",
      },
    })
    const failed = await executeWith(impl, `await agent.start()\nthrow new Error("boom")`)
    expect(failed.ok).toBe(false)
    expect(events).toEqual(["stop:w_1", "close:w_1", "close:w_2"])
  })
})

describe("instructions", () => {
  test("hides agent() and agent.start() when subagent spawning is denied", async () => {
    const full = await Effect.runPromise(CodeModeAgents.instructions(true, true)[0]!.read)
    const llmOnly = await Effect.runPromise(CodeModeAgents.instructions(true, false)[0]!.read)
    expect(typeof full === "string" && full).toContain("agent.start(")
    expect(typeof full === "string" && full).toContain("Handles close automatically when `execute` returns")
    expect(typeof llmOnly === "string" && llmOnly).toContain("llm(")
    expect(typeof llmOnly === "string" && llmOnly).not.toContain("agent.start(")
    expect(typeof llmOnly === "string" && llmOnly).not.toContain("await agent(")
  })
})

describe("sessionMarker and isClosedWorker", () => {
  test("keys closed state strictly on durable closed: true rather than openWorkers membership", () => {
    const id = "ses_worker_marker"
    const unclosed = { [CodeModeAgents.METADATA_KEY]: { childID: id, structured: false } }
    const closed = { [CodeModeAgents.METADATA_KEY]: { childID: id, structured: false, closed: true } }

    expect(CodeModeAgents.sessionMarker(id, unclosed)).toEqual({ childID: id, structured: false })
    expect(CodeModeAgents.sessionMarker(id, closed)).toEqual({ childID: id, structured: false, closed: true })
    expect(CodeModeAgents.isClosedWorker(id, unclosed)).toBe(false)
    expect(CodeModeAgents.isClosedWorker(id, closed)).toBe(true)
    expect(CodeModeAgents.isClosedWorker("ses_other", closed)).toBe(false)
  })

  test("tells a durable agent() child from an agent.start() worker, defaulting older markers to a worker", () => {
    const id = "ses_child_kind"
    const metadata = (marker: Record<string, unknown>) => ({
      [CodeModeAgents.METADATA_KEY]: { childID: id, ...marker },
    })

    expect(CodeModeAgents.sessionMarker(id, metadata({ structured: false, kind: "agent", runID: "cm_run" }))).toEqual({
      childID: id,
      structured: false,
      kind: "agent",
      runID: "cm_run",
    })
    expect(CodeModeAgents.sessionMarker(id, metadata({ structured: false, kind: "worker" }))).toEqual({
      childID: id,
      structured: false,
      kind: "worker",
    })
    // Markers written before durable agent() have no kind and must keep behaving as workers.
    expect(CodeModeAgents.sessionMarker(id, metadata({ structured: false }))?.kind).toBeUndefined()
    expect(CodeModeAgents.sessionMarker(id, metadata({ structured: false, kind: "other" }))?.kind).toBeUndefined()
  })

  test("reads a worker from its persisted marker and parent, not this process's open handles", () => {
    const id = "ses_worker_persisted"
    const metadata = { [CodeModeAgents.METADATA_KEY]: { childID: id, structured: false } }

    expect(CodeModeAgents.isWorkerSession({ id, parentID: "ses_parent", metadata })).toBe(true)
    // A durable agent() child is an ordinary session: its own scripts deliver their notices after a restart.
    expect(
      CodeModeAgents.isWorkerSession({
        id,
        parentID: "ses_parent",
        metadata: { [CodeModeAgents.METADATA_KEY]: { childID: id, structured: false, kind: "agent" } },
      }),
    ).toBe(false)
    // A root session is not a worker even if it inherited a marker-shaped entry.
    expect(CodeModeAgents.isWorkerSession({ id, metadata })).toBe(false)
    // Only the child's own marker counts.
    expect(CodeModeAgents.isWorkerSession({ id: "ses_other", parentID: "ses_parent", metadata })).toBe(false)
    expect(CodeModeAgents.isOpenWorker(id)).toBe(false)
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
    start: (input) => Effect.succeed(makeWorker("w1", {}, input.gate)),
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
    expect(events).toEqual(["before llm", "after llm success"])
  })

  test("suspends while agent() waits, leaves the child running, and reconnects on resume with agent.start() still working", async () => {
    const starts: Array<CodeModeAgents.AgentInput> = []
    const cancels: Array<CodeModeAgents.AgentData> = []
    const events: Array<string> = []
    const waits = manualWait()
    const hooks: CodeMode.Hooks = {
      "extension.before": (call) => Effect.sync(() => void events.push(`before:${call.name}`)),
      "extension.after": (call, result) => Effect.sync(() => void events.push(`after:${call.name}:${result.status}`)),
    }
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
      start: (input) =>
        Effect.succeed(
          makeWorker("w_after", { ask: (askInput) => Effect.succeed(`worker:${askInput.message}`) }, input.gate),
        ),
    })
    const run = background(
      implementation,
      CodeMode.make({ tools: {}, extensions: [CodeModeAgents.extension], hooks }).program(
        `const first = await agent("task")\nconst w = await agent.start({ label: "after" })\nreturn [first, await w.ask("follow-up")]`,
        undefined,
        { runId: "agent-resume" },
      ),
    )
    await waits.waiting()
    const suspended = suspendedOf(await Effect.runPromise(run.suspend))
    // Suspend detaches the wait: the child keeps running, and cancel is never called.
    expect(cancels).toEqual([])
    expect(waits.attempts[0]!.interrupted).toBe(true)

    waits.reset()
    const resumed = resumeWith(implementation, suspended.state, hooks)
    await waits.waiting()
    expect(starts).toHaveLength(1)
    expect(starts[0]!.prompt).toBe("task")
    expect(waits.attempts[1]!.data).toEqual({ childSessionID: "ses_child" })
    expect(cancels).toEqual([])
    waits.attempts[1]!.answer("hello")
    expect(await Effect.runPromise(resumed.result)).toMatchObject({
      ok: true,
      value: ["hello", "worker:follow-up"],
    })
    expect(events).toEqual(["before:agent", "after:agent:success", "before:agent.start", "after:agent.start:success"])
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

describe("llm.batch()", () => {
  const base: CodeModeAgents.Implementation = {
    agent: {
      start: () => Effect.succeed({ childSessionID: "ses_child" }),
      wait: () => Effect.succeed("done"),
      cancel: () => Effect.void,
    },
    start: () => Effect.succeed(makeWorker("w1")),
    llm: () => Effect.succeed("done"),
  }

  test("submits every item with its options and resolves to the batch's results in order", async () => {
    const started: Array<CodeModeAgents.BatchInput> = []
    const result = await executeWith(
      {
        ...base,
        batch: {
          start: (input) =>
            Effect.sync(() => {
              started.push(input)
              return { providerID: "opencode", batchID: "batch_1" }
            }),
          wait: (data, input) =>
            Effect.succeed(
              input.items.map((item) =>
                item.id === "b"
                  ? { id: item.id, error: "no answer" }
                  : { id: item.id, value: `${data.batchID}:${item.prompt}` },
              ),
            ),
          cancel: () => Effect.void,
        },
      },
      `return await llm.batch(["first", { id: "b", prompt: "second" }], { model: "opencode/claude-haiku-5-5", system: "Be brief." })`,
    )
    expect(result).toMatchObject({
      ok: true,
      value: [
        { id: "0", value: "batch_1:first" },
        { id: "b", error: "no answer" },
      ],
    })
    expect(started).toEqual([
      {
        items: [
          { id: "0", prompt: "first" },
          { id: "b", prompt: "second" },
        ],
        model: "opencode/claude-haiku-5-5",
        system: "Be brief.",
        maxTokens: CodeModeAgents.BATCH_MAX_TOKENS,
      },
    ])
  })

  test("refuses an empty list, an item without a prompt and a repeated id before submitting", () => {
    const why = (items: unknown) => {
      const parsed = CodeModeAgents.batchInput(items, undefined)
      return Result.isFailure(parsed) ? parsed.failure.message : "valid"
    }
    expect(why([])).toBe("llm.batch(items, options?) needs a non-empty array of prompts or { id, prompt }.")
    expect(why([{ id: "a" }])).toBe("llm.batch(): items[0] needs a non-empty prompt.")
    expect(
      why([
        { id: "a", prompt: "x" },
        { id: "a", prompt: "y" },
      ]),
    ).toBe("llm.batch(): items[1].id a appears more than once.")
    expect(why([{ id: "x".repeat(65), prompt: "x" }])).toBe(
      "llm.batch(): items[0].id must be a string of 1 to 64 characters.",
    )
  })

  test("is unavailable while nothing provides batches", async () => {
    const result = await executeWith(base, `return await llm.batch(["first"])`)
    expect(result).toMatchObject({ ok: false })
    expect(JSON.stringify(result)).toContain("llm.batch() is not available in this session.")
  })
})
