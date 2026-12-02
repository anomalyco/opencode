import { describe, expect, test } from "bun:test"
import { ToolFailure } from "@opencode/ai/effect"
import { Tool } from "@opencode/codemode"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { CallID, type Info } from "@opencode/schema/tool"
import { Effect, Exit, Fiber, Schema } from "effect"
import { permissionService } from "../lib/permission"
import { noToolCalls } from "../lib/tool"

const Value = Schema.Struct({ value: Schema.Number })

const registration = (name: string, options: Info["options"]): Info => ({
  name,
  description: `The ${name} tool`,
  input: Value,
  output: Value,
  options,
  // The runtime runs every call through its Run service, so the registration's own executor is never reached.
  execute: () => Effect.die("The runtime runs tool calls through Run."),
})

const durable = {
  start: ({ value }: { value: number }) => Effect.succeed({ value }),
  wait: (data: Schema.Json) => Effect.succeed({ output: { value: (data as { value: number }).value } }),
  cancel: () => Effect.void,
}

const allowAll = permissionService({ assert: () => Effect.void })

const context = {
  sessionID: Session.ID.make("ses_durable"),
  agent: Agent.ID.make("build"),
  messageID: SessionMessage.ID.make("msg_durable"),
  id: CallID.make("call_durable"),
  progress: () => Effect.void,
  tool: noToolCalls,
}

const codeMode = (info: Info, durable: CodeModeTool.Durable) =>
  CodeModeTool.create(
    { tools: new Map([[info.name, info]]) },
    CodeModeTool.plain,
    () => Effect.die("The runtime runs tool calls through Run."),
    allowAll,
    undefined,
    undefined,
    undefined,
    durable,
  )

describe("durable calls", () => {
  test("cancels a start interrupted after the tool returned its data", async () => {
    const cancelled: Array<Schema.Json> = []
    let start: Fiber.Fiber<unknown, unknown> | undefined
    // The tool's data interrupts its own fiber while its JSON is taken, after start returned it but before
    // psychoscript saved it: the call never starts, so cancel has to run from the start's own interruption.
    const data = {
      value: 1,
      toJSON: () => {
        start!.interruptUnsafe()
        return { value: 1 }
      },
    }
    const tool = codeMode(registration("probe", { codemode: { durable } }), {
      start: () =>
        Effect.withFiber((fiber) => {
          start = fiber
          return Effect.succeed(data as unknown as Schema.Json)
        }),
      wait: () => Effect.die("a cancelled start never waits"),
      cancel: (_name, _tool, value) => Effect.sync(() => void cancelled.push(value)),
    })

    const exit = await Effect.runPromise(
      tool.execute({ code: "return await tools.probe({ value: 1 })" }, context).pipe(Effect.exit),
    )
    expect(Exit.hasInterrupts(exit)).toBe(true)
    expect(cancelled).toEqual([{ value: 1 }])
  })
})

describe("check", () => {
  test("shows a durable start failure unwrapped", async () => {
    const info = registration("failing", { codemode: { durable } })
    const result = await Effect.runPromise(
      CodeModeTool.check(
        { tools: new Map([[info.name, info]]) },
        {
          code: "return await tools.failing({ value: 1 })",
          mode: CodeModeTool.plain,
          bindings: {},
          limits: {},
          context,
          permission: allowAll,
        },
        () => Effect.die("The runtime runs tool calls through Run."),
        {
          start: () =>
            Effect.fail(new ToolFailure({ message: "Unable to start the tool", error: new Error("the real reason") })),
          wait: () => Effect.die("a failed start never waits"),
          cancel: () => Effect.void,
        },
      ),
    )
    // Like create, check maps the start failure to the unwrapped error a program sees for a durable call.
    expect(result.ok).toBe(false)
    expect(result.ok ? "" : result.error.message).toContain("the real reason")
  })
})

describe("inventoryTools", () => {
  test("wraps only tools registered as durable", () => {
    const tools = CodeModeTool.inventoryTools({
      tools: new Map([
        ["shell", registration("shell", { codemode: { durable } })],
        ["read", registration("read", { codemode: { idempotent: true } })],
        ["write", registration("write", { codemode: true })],
        // Durable work reconnects through its own data, so it takes precedence over idempotency.
        ["edit", registration("edit", { codemode: { idempotent: true, durable } })],
      ]),
    })

    for (const name of ["shell", "edit"] as const) {
      const tool = tools[name]
      if (!Tool.isTool(tool)) throw new Error(`${name} is not a tool`)
      expect("_tag" in tool.execute && tool.execute._tag).toBe("CodeModeDurable")
      expect("start" in tool.execute && typeof tool.execute.start).toBe("function")
    }

    const read = tools.read
    if (!Tool.isTool(read)) throw new Error("read is not a tool")
    expect("_tag" in read.execute && read.execute._tag).toBe("CodeModeIdempotent")
    const write = tools.write
    if (!Tool.isTool(write)) throw new Error("write is not a tool")
    expect("_tag" in write.execute).toBe(false)
  })
})
