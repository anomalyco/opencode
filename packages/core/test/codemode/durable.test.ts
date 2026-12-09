import { describe, expect, test } from "bun:test"
import { ToolFailure } from "@opencode/ai/effect"
import { Tool } from "@opencode/codemode"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import { Permission } from "@opencode/core/permission"
import { Agent } from "@opencode/schema/agent"
import { Session } from "@opencode/schema/session"
import { SessionMessage } from "@opencode/schema/session-message"
import { CallID, durable as durableExecute, Error as ToolError, idempotent, type Info } from "@opencode/schema/tool"
import { Cause, Effect, Exit, Fiber, Option, Schema } from "effect"
import { permissionService } from "../lib/permission"
import { noToolCalls } from "../lib/tool"

const Value = Schema.Struct({ value: Schema.Number })

// The runtime runs every call through its Run service, so a registration's own executor is never reached.
const unreached: Info["execute"] = () => Effect.die("The runtime runs tool calls through Run.")

const registration = (name: string, options: Info["options"], execute: Info["execute"] = unreached): Info => ({
  name,
  description: `The ${name} tool`,
  input: Value,
  output: Value,
  options,
  execute,
})

const durable = durableExecute({
  start: ({ value }: { value: number }) => Effect.succeed({ value }),
  wait: (data) => Effect.succeed({ output: { value: data.value } }),
  cancel: () => Effect.void,
})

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
  CodeModeTool.create({
    inventory: { tools: new Map([[info.name, info]]) },
    mode: CodeModeTool.plain,
    executeTool: () => Effect.die("The runtime runs tool calls through Run."),
    permission: allowAll,
    durable,
  })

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
    const tool = codeMode(registration("probe", { codemode: true }, durable), {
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

  test("propagates a Permission.DeclinedError from a durable wait phase without letting the program catch it", async () => {
    const tool = codeMode(registration("probe", { codemode: true }, durable), {
      start: () => Effect.succeed({ value: 1 }),
      wait: () => Effect.die(new Permission.DeclinedError()),
      cancel: () => Effect.void,
    })

    const exit = await Effect.runPromise(
      tool
        .execute({ code: "try { await tools.probe({ value: 1 }) } catch (e) {} return 'survived'" }, context)
        .pipe(Effect.exit),
    )
    expect(Exit.isFailure(exit)).toBe(true)
    if (Exit.isFailure(exit)) {
      expect(Cause.squash(exit.cause)).toBeInstanceOf(Permission.DeclinedError)
    }
  })

  test("propagates a Permission.DeclinedError from Permission.Service (fetch) without letting the program catch it", async () => {
    const tool = CodeModeTool.create({
      inventory: { tools: new Map() },
      mode: CodeModeTool.plain,
      executeTool: () => Effect.die("The runtime runs tool calls through Run."),
      permission: permissionService({ assert: () => Effect.die(new Permission.DeclinedError()) }),
    })

    const exit = await Effect.runPromise(
      tool
        .execute({ code: "try { await fetch('https://example.com') } catch (e) {} return 'survived'" }, context)
        .pipe(Effect.exit),
    )
    expect(Exit.isFailure(exit)).toBe(true)
    if (Exit.isFailure(exit)) {
      expect(Cause.squash(exit.cause)).toBeInstanceOf(Permission.DeclinedError)
    }
  })
})

describe("direct calls", () => {
  test("run start then wait in the same process", async () => {
    const steps: Array<string> = []
    const execute = durableExecute({
      start: ({ value }: { value: number }) => Effect.sync(() => (steps.push("start"), { value })),
      wait: (data) => Effect.sync(() => (steps.push("wait"), { output: { value: data.value + 1 } })),
      cancel: () => Effect.sync(() => void steps.push("cancel")),
    })
    expect(await Effect.runPromise(execute({ value: 1 }, context))).toEqual({ output: { value: 2 } })
    expect(steps).toEqual(["start", "wait"])
  })

  test("cancel work an interrupt cuts off after start returned", async () => {
    const cancelled: Array<Schema.Json> = []
    const waiting = Promise.withResolvers<void>()
    const execute = durableExecute({
      start: ({ value }: { value: number }) => Effect.succeed({ value }),
      wait: () => Effect.sync(() => waiting.resolve()).pipe(Effect.andThen(Effect.never)),
      cancel: (data) => Effect.sync(() => void cancelled.push(data)),
    })
    const fiber = Effect.runFork(execute({ value: 3 }, context))
    await waiting.promise
    const exit = await Effect.runPromise(Fiber.interrupt(fiber).pipe(Effect.andThen(Fiber.await(fiber))))
    expect(Exit.hasInterrupts(exit)).toBe(true)
    expect(cancelled).toEqual([{ value: 3 }])
  })

  test("cancel work whose wait failed and report wait's failure", async () => {
    const cancelled: Array<Schema.Json> = []
    const execute = durableExecute({
      start: ({ value }: { value: number }) => Effect.succeed({ value }),
      wait: () => Effect.fail(new ToolError({ message: "wait failed" })),
      cancel: (data) => Effect.sync(() => void cancelled.push(data)),
    })
    const exit = await Effect.runPromise(execute({ value: 4 }, context).pipe(Effect.exit))
    expect(Option.getOrUndefined(Exit.findErrorOption(exit))).toMatchObject({ message: "wait failed" })
    expect(cancelled).toEqual([{ value: 4 }])
  })

  test("report wait's failure when cancel dies", async () => {
    const execute = durableExecute({
      start: ({ value }: { value: number }) => Effect.succeed({ value }),
      wait: () => Effect.fail(new ToolError({ message: "wait failed" })),
      cancel: () => Effect.die(new globalThis.Error("cancel died")),
    })
    const exit = await Effect.runPromise(execute({ value: 5 }, context).pipe(Effect.exit))
    expect(Exit.hasDies(exit)).toBe(false)
    expect(Option.getOrUndefined(Exit.findErrorOption(exit))).toMatchObject({ message: "wait failed" })
  })

  test("reject an idempotent durable execute", () => {
    // @ts-expect-error A durable execute can't also be idempotent.
    expect(() => idempotent(durable)).toThrow("A durable execute can't also be idempotent")
  })
})

describe("check", () => {
  test("shows a durable start failure unwrapped", async () => {
    const info = registration("failing", { codemode: true }, durable)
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

  test("propagates a Permission.DeclinedError without letting the program catch it", async () => {
    const info = registration("declined", { codemode: true })
    const exit = await Effect.runPromise(
      CodeModeTool.check(
        { tools: new Map([[info.name, info]]) },
        {
          code: "try { await tools.declined({ value: 1 }) } catch (e) {} return 'survived'",
          mode: CodeModeTool.plain,
          bindings: {},
          limits: {},
          context,
          permission: allowAll,
        },
        () => Effect.die(new Permission.DeclinedError()),
      ).pipe(Effect.exit),
    )
    expect(Exit.isFailure(exit)).toBe(true)
    if (Exit.isFailure(exit)) {
      expect(Cause.squash(exit.cause)).toBeInstanceOf(Permission.DeclinedError)
    }
  })
})

describe("inventoryTools", () => {
  test("wraps only durable executes as durable, and idempotent ones as idempotent", () => {
    const tools = CodeModeTool.inventoryTools({
      tools: new Map([
        ["shell", registration("shell", { codemode: true }, durable)],
        ["read", registration("read", { codemode: { idempotent: true } })],
        ["glob", registration("glob", { codemode: true }, idempotent(unreached))],
        ["write", registration("write", { codemode: true })],
        // Durable work reconnects through its own data, so it takes precedence over the idempotent option.
        ["edit", registration("edit", { codemode: { idempotent: true } }, durable)],
      ]),
    })

    for (const name of ["shell", "edit"] as const) {
      const tool = tools[name]
      if (!Tool.isTool(tool)) throw new Error(`${name} is not a tool`)
      expect("_tag" in tool.execute && tool.execute._tag).toBe("CodeModeDurable")
      expect("start" in tool.execute && typeof tool.execute.start).toBe("function")
    }

    for (const name of ["read", "glob"] as const) {
      const tool = tools[name]
      if (!Tool.isTool(tool)) throw new Error(`${name} is not a tool`)
      expect("_tag" in tool.execute && tool.execute._tag).toBe("CodeModeIdempotent")
    }
    const write = tools.write
    if (!Tool.isTool(write)) throw new Error("write is not a tool")
    expect("_tag" in write.execute).toBe(false)
  })
})
