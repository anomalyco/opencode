import { describe, expect, test } from "bun:test"
import { CodeMode, Tool } from "@opencode/codemode"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import type { Info } from "@opencode/schema/tool"
import { Effect, Fiber, Schema } from "effect"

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

const inventory = (options: Info["options"]): CodeModeTool.Inventory => ({
  tools: new Map([["read", registration("read", options)]]),
})

const latch = () => {
  let resolve!: () => void
  const promise = new Promise<void>((done) => (resolve = done))
  return { promise, resolve }
}

type Attempt = { interrupted: boolean; answer: () => void }

/** A Run service whose tool calls wait for the test to answer them. */
const manual = () => {
  const attempts: Array<Attempt> = []
  let started = latch()
  const run = CodeModeTool.Run.of({
    hooks: {},
    executeTool: () =>
      Effect.callback<unknown>((resume) => {
        const attempt = {
          interrupted: false,
          answer: () => resume(Effect.succeed({ value: 1 })),
        }
        attempts.push(attempt)
        started.resolve()
        return Effect.sync(() => {
          attempt.interrupted = true
        })
      }),
  })
  return {
    run,
    attempts,
    started: () => started.promise,
    reset: () => {
      started = latch()
    },
  }
}

describe("idempotent core tools", () => {
  test("an idempotent tool in flight can be suspended, is interrupted without firing after, and replays on resume with the same key", async () => {
    const tools = CodeModeTool.inventoryTools(inventory({ codemode: { idempotent: true } }))
    const events: Array<string> = []
    const hooks: CodeMode.Hooks = {
      "tool.before": (call) => Effect.sync(() => void events.push(`before ${call.key}`)),
      "tool.after": (call, result) => Effect.sync(() => void events.push(`after ${call.key} ${result.status}`)),
    }
    const runtime = CodeMode.make({ tools, hooks })
    const work = manual()
    const program = runtime.program("return (await tools.read({ value: 1 })).value", undefined, { runId: "rr" })
    const fiber = Effect.runFork(program.run().pipe(Effect.provideService(CodeModeTool.Run, work.run)))
    await work.started()
    expect(events).toEqual(["before rr:0"])

    const suspended = await Effect.runPromise(program.suspend())
    if (suspended.ok !== "suspended") throw new Error("expected a suspended run")
    expect(work.attempts).toHaveLength(1)
    expect(work.attempts[0]!.interrupted).toBe(true)
    // Detaching to suspend does not fire tool.after with interrupted.
    expect(events).toEqual(["before rr:0"])
    expect(await Effect.runPromise(Fiber.join(fiber))).toBe(suspended)

    work.reset()
    const resumed = runtime.resume(CodeMode.toBytes(suspended.state))
    const resumedFiber = Effect.runFork(resumed.run().pipe(Effect.provideService(CodeModeTool.Run, work.run)))
    await work.started()
    expect(work.attempts).toHaveLength(2)
    // The replay runs under the same key its first attempt had.
    expect(events).toEqual(["before rr:0", "before rr:0"])

    work.attempts[1]!.answer()
    expect(await Effect.runPromise(Fiber.join(resumedFiber))).toEqual({
      ok: true,
      value: 1,
      toolCalls: [{ name: "read" }],
    })
    expect(events).toEqual(["before rr:0", "before rr:0", "after rr:0 success"])
  })

  test("a non-idempotent tool in flight blocks a suspend", async () => {
    const tools = CodeModeTool.inventoryTools(inventory({ codemode: true }))
    const runtime = CodeMode.make({ tools })
    const work = manual()
    const program = runtime.program("return (await tools.read({ value: 1 })).value", undefined, { runId: "w" })
    const fiber = Effect.runFork(program.run().pipe(Effect.provideService(CodeModeTool.Run, work.run)))
    await work.started()

    const error = await Effect.runPromise(Effect.flip(program.suspend()))
    expect(error).toBeInstanceOf(CodeMode.SuspendError)
    expect(error.running).toEqual([{ key: "w:0", path: "tools.read" }])

    work.attempts[0]!.answer()
    expect(await Effect.runPromise(Fiber.join(fiber))).toMatchObject({ ok: true, value: 1 })
  })
})

describe("inventoryTools", () => {
  test("wraps only tools registered as idempotent", () => {
    const tools = CodeModeTool.inventoryTools({
      tools: new Map([
        ["read", registration("read", { codemode: { idempotent: true } })],
        ["write", registration("write", { codemode: true })],
        ["edit", registration("edit", { codemode: { idempotent: false } })],
      ]),
    })

    const read = tools.read
    if (!Tool.isTool(read)) throw new Error("read is not a tool")
    expect("_tag" in read.execute && read.execute._tag).toBe("CodeModeIdempotent")

    for (const name of ["write", "edit"] as const) {
      const tool = tools[name]
      if (!Tool.isTool(tool)) throw new Error(`${name} is not a tool`)
      expect("_tag" in tool.execute).toBe(false)
    }
  })
})
