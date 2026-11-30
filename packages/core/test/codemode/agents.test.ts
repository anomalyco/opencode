import { describe, expect, test } from "bun:test"
import { CodeMode } from "@opencode/codemode"
import { CodeModeAgents } from "@opencode/core/codemode/agents"
import { CodeModeExecution } from "@opencode/core/codemode/execution"
import { Agent } from "@opencode/core/agent"
import { SessionMessage } from "@opencode/core/session/message"
import { SessionSchema } from "@opencode/core/session/schema"
import { CallID } from "@opencode/schema/tool"
import { Effect, Result } from "effect"
import { noToolCalls } from "../lib/tool"

const runtime = CodeMode.make({ tools: {}, extensions: [CodeModeAgents.extension] })

const executeWith = (implementation: CodeModeAgents.Implementation | undefined, code: string) =>
  Effect.runPromise(
    runtime.execute(code).pipe(
      Effect.provideService(
        CodeModeAgents.Service,
        CodeModeAgents.Service.of({ register: () => Effect.void, current: Effect.succeed(implementation) }),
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

  const implementation = (overrides: Partial<CodeModeAgents.Implementation>): CodeModeAgents.Implementation => ({
    agent: () => Effect.succeed("done"),
    llm: () => Effect.succeed("done"),
    ...overrides,
  })

  test("runs more than 16 agents at once", async () => {
    const enter = barrier(20)
    const calls = Array.from({ length: 20 }, (_, index) => `agent("task ${index}")`)
    const result = await executeWith(
      implementation({ agent: () => Effect.promise(enter) }),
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
        agent: () =>
          Effect.suspend(() => {
            calls++
            return Effect.fail(new CodeModeAgents.CallError({ message: "rate limited", limit: true }))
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
