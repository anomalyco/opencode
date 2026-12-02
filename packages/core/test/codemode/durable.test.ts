import { describe, expect, test } from "bun:test"
import { Tool } from "@opencode/codemode"
import { CodeModeTool } from "@opencode/core/codemode/tool"
import type { Info } from "@opencode/schema/tool"
import { Effect, Schema } from "effect"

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
