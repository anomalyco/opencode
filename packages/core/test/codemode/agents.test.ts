import { describe, expect, test } from "bun:test"
import { CodeMode } from "@opencode/codemode"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { Agent } from "@opencode/core/agent"
import { Config } from "@opencode/core/config"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { CodeModeAgentsPlugin } from "@opencode/core/tool/plugin/codemode-agents"
import { CallID } from "@opencode/schema/tool"
import { Deferred, Effect, Option, Result } from "effect"
import { noToolCalls } from "../lib/tool"

const runtime = CodeMode.make({ tools: {}, extensions: [CodeModeAgents.extension] })

// No session: the arguments are checked before agent() or llm() look for one.
const execute = (code: string) =>
  Effect.runPromise(
    runtime.execute(code).pipe(
      Effect.provideService(
        CodeModeAgents.Service,
        CodeModeAgents.Service.of({ register: () => Effect.void, current: Effect.succeed(undefined) }),
      ),
      Effect.provideService(CodeModeExecution.Service, {
        sessionID: SessionSchema.ID.make("ses_test"),
        agent: Agent.ID.make("build"),
        messageID: SessionMessage.ID.make("msg_test"),
        id: CallID.make("call_test"),
        progress: () => Effect.void,
        tool: noToolCalls,
        signal: new AbortController().signal,
      }),
    ),
  )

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
    const schema = output({
      type: "array",
      items: { type: "object", properties: { file: { type: "string" } }, required: ["file"] },
    })
    expect(schema.wrapped).toBe(true)
    expect(schema.json.required).toEqual(["value"])
    expect(CodeModeAgents.check(schema, { value: [{ file: "a.ts" }] })).toEqual(Result.succeed([{ file: "a.ts" }]))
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

describe("limits", () => {
  const run = (code: string, impl: CodeModeAgents.Implementation) =>
    Effect.runPromise(
      runtime.execute(code).pipe(
        Effect.provideService(
          CodeModeAgents.Service,
          CodeModeAgents.Service.of({ register: () => Effect.void, current: Effect.succeed(impl) }),
        ),
        Effect.provideService(CodeModeExecution.Service, {
          sessionID: SessionSchema.ID.make("ses_limits"),
          agent: Agent.ID.make("build"),
          messageID: SessionMessage.ID.make("msg_limits"),
          id: CallID.make("call_limits"),
          progress: () => Effect.void,
          tool: noToolCalls,
          signal: new AbortController().signal,
        }),
      ),
    )

  test("resolves defaults, per-field overrides, and multi-layer config merges", () => {
    expect(CodeModeAgents.LIMITS).toEqual({
      agentConcurrency: 64,
      agentTotal: 500,
      llmConcurrency: 128,
      llmTotal: 2000,
    })
    expect(CodeModeAgents.resolveLimits(undefined)).toEqual(CodeModeAgents.LIMITS)
    const parse = (json: string) => Option.getOrThrow(Config.parseInline(json))
    const entries = [
      parse(JSON.stringify({ experimental: { codemode_agent_limits: { agent_concurrency: 100, agent_total: 800 } } })),
      // A later layer setting an unrelated experimental key must not wipe codemode_agent_limits.
      parse(JSON.stringify({ experimental: { subagent_depth: 3 } })),
      // A partial override replaces only the fields it sets.
      parse(JSON.stringify({ experimental: { codemode_agent_limits: { agent_concurrency: 128 } } })),
    ]
    expect(CodeModeAgentsPlugin.mergeLimits(entries)).toEqual({
      agentConcurrency: 128,
      agentTotal: 800,
      llmConcurrency: 128,
      llmTotal: 2000,
    })
  })

  test("enforces configured total caps for agent() and llm()", async () => {
    let agents = 0
    let llms = 0
    const impl: CodeModeAgents.Implementation = {
      agent: () => Effect.sync(() => `a-${++agents}`),
      llm: () => Effect.sync(() => `l-${++llms}`),
      limits: Effect.succeed({ agentConcurrency: 2, agentTotal: 2, llmConcurrency: 2, llmTotal: 3 }),
    }
    const agentResult = await run(`await agent("1"); await agent("2"); await agent("3")`, impl)
    expect(agents).toBe(2)
    expect(agentResult.ok).toBe(false)
    if (!agentResult.ok) expect(agentResult.error.message).toContain("already started 2")

    const llmResult = await run(`await llm("1"); await llm("2"); await llm("3"); await llm("4")`, impl)
    expect(llms).toBe(3)
    expect(llmResult.ok).toBe(false)
    if (!llmResult.ok) expect(llmResult.error.message).toContain("already started 3")
  })

  test("enforces configured concurrency cap deterministically across concurrent first calls", async () => {
    let active = 0
    let maxActive = 0
    const entered = Deferred.makeUnsafe<void>()
    const release = Deferred.makeUnsafe<void>()
    const impl: CodeModeAgents.Implementation = {
      agent: () =>
        Effect.gen(function* () {
          active += 1
          maxActive = Math.max(maxActive, active)
          if (active === 2) yield* Deferred.succeed(entered, undefined)
          yield* Deferred.await(release)
          active -= 1
          return "ok"
        }),
      llm: () => Effect.succeed("ok"),
      // Yield before resolving limits so concurrent first calls race the RunState initializer.
      limits: Effect.yieldNow.pipe(
        Effect.as({ agentConcurrency: 2, agentTotal: 4, llmConcurrency: 4, llmTotal: 10 }),
      ),
    }
    const pending = run(`return await Promise.all([agent("1"), agent("2"), agent("3"), agent("4")])`, impl)
    await Effect.runPromise(Deferred.await(entered))
    await Effect.runPromise(Effect.yieldNow)
    expect(active).toBe(2)
    await Effect.runPromise(Deferred.succeed(release, undefined))
    const result = await pending
    expect(result.ok).toBe(true)
    expect(maxActive).toBe(2)
  })
})
