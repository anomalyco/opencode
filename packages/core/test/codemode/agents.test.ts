import { describe, expect, test } from "bun:test"
import { CodeMode } from "@opencode/codemode"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { Agent } from "@opencode/core/agent"
import { Config } from "@opencode/core/config"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { CodeModeAgentsPlugin } from "@opencode/core/tool/plugin/codemode-agents"
import { ConfigExperimental } from "@opencode/schema/config/experimental"
import { CallID } from "@opencode/schema/tool"
import { Effect, Option, Result, Schema } from "effect"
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
  test("resolves defaults and per-field overrides", () => {
    expect(CodeModeAgents.LIMITS).toEqual({
      agentConcurrency: 64,
      agentTotal: 500,
      llmConcurrency: 128,
      llmTotal: 2000,
    })
    expect(CodeModeAgents.resolveLimits(undefined)).toEqual(CodeModeAgents.LIMITS)
    expect(
      CodeModeAgents.resolveLimits({
        agent_concurrency: 200,
        llm_total: 5000,
      }),
    ).toEqual({
      agentConcurrency: 200,
      agentTotal: 500,
      llmConcurrency: 128,
      llmTotal: 5000,
    })
  })

  test("enforces configured limits per script run", async () => {
    let calls = 0
    const impl: CodeModeAgents.Implementation = {
      agent: () =>
        Effect.sync(() => {
          calls += 1
          return `ok-${calls}`
        }),
      llm: () => Effect.succeed("ok"),
      limits: Effect.succeed({
        agentConcurrency: 2,
        agentTotal: 3,
        llmConcurrency: 4,
        llmTotal: 5,
      }),
    }
    const result = await Effect.runPromise(
      runtime
        .execute(`const a = await agent("1"); const b = await agent("2"); const c = await agent("3"); await agent("4")`)
        .pipe(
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
    expect(calls).toBe(3)
    expect(result.ok).toBe(false)
    if (!result.ok) expect(result.error.message).toContain("already started 3")
  })

  test("enforces agent() concurrency cap and shares run state across concurrent first calls", async () => {
    let active = 0
    let maxActive = 0
    let calls = 0
    const impl: CodeModeAgents.Implementation = {
      agent: () =>
        Effect.gen(function* () {
          calls += 1
          active += 1
          maxActive = Math.max(maxActive, active)
          yield* Effect.sleep("25 millis")
          active -= 1
          return "ok"
        }),
      llm: () => Effect.succeed("ok"),
      // Yield before resolving limits so concurrent first calls race the RunState initializer.
      limits: Effect.yieldNow.pipe(
        Effect.as({
          agentConcurrency: 2,
          agentTotal: 4,
          llmConcurrency: 4,
          llmTotal: 10,
        }),
      ),
    }
    const result = await Effect.runPromise(
      runtime.execute(`return await Promise.all([agent("1"), agent("2"), agent("3"), agent("4")])`).pipe(
        Effect.provideService(
          CodeModeAgents.Service,
          CodeModeAgents.Service.of({ register: () => Effect.void, current: Effect.succeed(impl) }),
        ),
        Effect.provideService(CodeModeExecution.Service, {
          sessionID: SessionSchema.ID.make("ses_conc"),
          agent: Agent.ID.make("build"),
          messageID: SessionMessage.ID.make("msg_conc"),
          id: CallID.make("call_conc"),
          progress: () => Effect.void,
          tool: noToolCalls,
          signal: new AbortController().signal,
        }),
      ),
    )
    expect(result.ok).toBe(true)
    expect(calls).toBe(4)
    expect(maxActive).toBe(2)
  })

  test("enforces configured llm() concurrency and total limits", async () => {
    let active = 0
    let maxActive = 0
    let calls = 0
    const impl: CodeModeAgents.Implementation = {
      agent: () => Effect.succeed("ok"),
      llm: () =>
        Effect.gen(function* () {
          calls += 1
          active += 1
          maxActive = Math.max(maxActive, active)
          yield* Effect.sleep("20 millis")
          active -= 1
          return "ok"
        }),
      limits: Effect.succeed({
        agentConcurrency: 2,
        agentTotal: 2,
        llmConcurrency: 2,
        llmTotal: 3,
      }),
    }
    const result = await Effect.runPromise(
      runtime.execute(`await Promise.all([llm("1"), llm("2"), llm("3")]); await llm("4")`).pipe(
        Effect.provideService(
          CodeModeAgents.Service,
          CodeModeAgents.Service.of({ register: () => Effect.void, current: Effect.succeed(impl) }),
        ),
        Effect.provideService(CodeModeExecution.Service, {
          sessionID: SessionSchema.ID.make("ses_llm_limits"),
          agent: Agent.ID.make("build"),
          messageID: SessionMessage.ID.make("msg_llm_limits"),
          id: CallID.make("call_llm_limits"),
          progress: () => Effect.void,
          tool: noToolCalls,
          signal: new AbortController().signal,
        }),
      ),
    )
    expect(calls).toBe(3)
    expect(maxActive).toBe(2)
    expect(result.ok).toBe(false)
    if (!result.ok) expect(result.error.message).toContain("already started 3")
  })

  test("merges experimental.codemode_agent_limits across config layers without dropping earlier fields", () => {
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

  test("validates experimental.codemode_agent_limits schema bounds", () => {
    const decode = Schema.decodeUnknownOption(ConfigExperimental.Info)
    expect(Option.isSome(decode({ codemode_agent_limits: { agent_concurrency: 32 } }))).toBe(true)
    expect(Option.isNone(decode({ codemode_agent_limits: { agent_concurrency: 0 } }))).toBe(true)
    expect(Option.isNone(decode({ codemode_agent_limits: { agent_total: -5 } }))).toBe(true)
    expect(Option.isNone(decode({ codemode_agent_limits: { llm_concurrency: 1.5 } }))).toBe(true)
  })

  test("renders configured limits in instructions and stays cache-stable across identical turns", async () => {
    const custom = { agentConcurrency: 96, agentTotal: 750, llmConcurrency: 200, llmTotal: 3000 }
    const first = Array.from(CodeModeAgents.instructions(true, custom))[0]!
    const second = Array.from(CodeModeAgents.instructions(true, custom))[0]!
    const text1 = await Effect.runPromise(first.read)
    const text2 = await Effect.runPromise(second.read)
    expect(text1).toContain("Up to 96 agents and 200 `llm()` calls run at once (caps: 750 agents, 3000 `llm()`)")
    expect(text1).toBe(text2)
    expect(first.changed(text1 as string, text2 as string)).toBeUndefined()
  })
})
