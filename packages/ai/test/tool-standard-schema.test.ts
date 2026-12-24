import { describe, expect, test } from "bun:test"
import { toStandardJsonSchema } from "@valibot/to-json-schema"
import { Effect, Schema } from "effect"
import * as v from "valibot"
import { z } from "zod"
import { PromiseAPI } from "./lib/promise-api.js"
import { compiled, toDefinitions, tool } from "../src/tool.js"
import { ToolRuntime } from "../src/tool-runtime.js"

const call = (name: string, input: unknown) => ({ type: "tool-call" as const, id: "call_1", name, input })

describe("Standard Schema tools", () => {
  test("decodes Zod input, validates Zod output and sends their JSON Schema", async () => {
    const weather = tool({
      name: "weather",
      description: "Get weather.",
      input: z.object({ city: z.string(), unit: z.enum(["C", "F"]).default("C") }),
      output: z.object({ forecast: z.string() }),
      execute: (input) => Effect.succeed({ forecast: `${input.city} ${input.unit}` }),
    })

    expect(compiled(weather).definition.inputSchema).toEqual({
      type: "object",
      properties: { city: { type: "string" }, unit: { type: "string", enum: ["C", "F"], default: "C" } },
      required: ["city"],
    })
    expect(compiled(weather).definition.outputSchema).toEqual({
      type: "object",
      properties: { forecast: { type: "string" } },
      required: ["forecast"],
      additionalProperties: false,
    })
    expect(
      (await Effect.runPromise(ToolRuntime.dispatch([weather], call("weather", { city: "Paris" })))).result,
    ).toEqual({
      type: "json",
      value: { forecast: "Paris C" },
    })
  })

  test("reports Standard Schema issues like Effect Schema decode errors", async () => {
    const input = { city: 42 }
    const zod = tool({
      name: "zod",
      description: "Zod.",
      input: z.object({ city: z.string() }),
      execute: () => Effect.succeed("ok"),
    })
    const effect = tool({
      name: "effect",
      description: "Effect.",
      input: Schema.Struct({ city: Schema.String }),
      execute: () => Effect.succeed("ok"),
    })

    const [fromZod, fromEffect] = await Effect.runPromise(
      Effect.all([
        ToolRuntime.dispatch([zod], call("zod", input)),
        ToolRuntime.dispatch([effect], call("effect", input)),
      ]),
    )
    expect(fromZod.result).toEqual({
      type: "error",
      value: 'Invalid tool input: Invalid input: expected string, received number\n  at ["city"]',
    })
    expect(fromEffect.result).toEqual({ type: "error", value: 'Invalid tool input: Expected string\n  at ["city"]' })
  })

  test("awaits async Standard Schema validation", async () => {
    const lookup = tool({
      name: "lookup",
      description: "Look up a user.",
      input: z.object({ id: z.string().refine(async (id) => id.startsWith("usr_"), "Unknown user") }),
      execute: (input) => Effect.succeed(input.id),
    })

    const [valid, invalid] = await Effect.runPromise(
      Effect.all([
        ToolRuntime.dispatch([lookup], call("lookup", { id: "usr_1" })),
        ToolRuntime.dispatch([lookup], call("lookup", { id: "1" })),
      ]),
    )
    expect(valid.result).toEqual({ type: "text", value: "usr_1" })
    expect(invalid.result).toEqual({ type: "error", value: 'Invalid tool input: Unknown user\n  at ["id"]' })
  })

  test("returns a tool error when a schema's own validation throws", async () => {
    const lookup = tool({
      name: "lookup",
      description: "Look up a user.",
      input: z.object({
        id: z.string().refine(() => {
          throw new Error("lookup unavailable")
        }),
      }),
      execute: (input) => Effect.succeed(input.id),
    })

    expect((await Effect.runPromise(ToolRuntime.dispatch([lookup], call("lookup", { id: "usr_1" })))).result).toEqual({
      type: "error",
      value: "Invalid tool input: lookup unavailable",
    })
  })

  test("returns a tool error when async validation rejects", async () => {
    const lookup = tool({
      name: "lookup",
      description: "Look up a user.",
      input: {
        "~standard": {
          version: 1,
          vendor: "test",
          validate: () => Promise.reject(new Error("lookup unavailable")),
          jsonSchema: { input: () => ({ type: "object" }), output: () => ({ type: "object" }) },
        },
      },
      execute: () => Effect.succeed("ok"),
    })

    expect((await Effect.runPromise(ToolRuntime.dispatch([lookup], call("lookup", {})))).result).toEqual({
      type: "error",
      value: "Invalid tool input: lookup unavailable",
    })
  })

  test("runs Valibot schemas that implement Standard JSON Schema", async () => {
    const weather = PromiseAPI.tool({
      name: "weather",
      description: "Get weather.",
      input: toStandardJsonSchema(v.object({ city: v.string() })),
      output: toStandardJsonSchema(v.object({ temperature: v.number() })),
      execute: async (input) => ({ temperature: input.city.length }),
    })
    const broken = PromiseAPI.tool({
      name: "broken",
      description: "Return the wrong shape.",
      input: toStandardJsonSchema(v.object({})),
      output: toStandardJsonSchema(v.object({ temperature: v.number() })),
      execute: async () => ({ temperature: "hot" }),
    })

    expect(compiled(weather).definition.inputSchema).toEqual({
      type: "object",
      properties: { city: { type: "string" } },
      required: ["city"],
    })
    const ok = await Effect.runPromise(ToolRuntime.dispatch([weather], call("weather", { city: "Paris" })))
    const failed = await Effect.runPromise(Effect.flip(ToolRuntime.dispatch([broken], call("broken", {}))))
    expect(ok.result).toEqual({ type: "json", value: { temperature: 5 } })
    expect(failed.message).toBe(
      'Tool broken returned a value that doesn\'t match its output schema: Invalid type: Expected number but received "hot"\n  at ["temperature"]',
    )
  })

  test("rejects a Standard Schema without JSON Schema when the tool is created", () => {
    expect(() =>
      tool({
        name: "weather",
        description: "Get weather.",
        input: v.object({ city: v.string() }),
      }),
    ).toThrow(
      "Tool `weather`'s valibot input schema can't produce JSON Schema. Use a schema that implements Standard JSON Schema (https://standardschema.dev/json-schema), such as a Valibot schema wrapped with `toStandardJsonSchema` from @valibot/to-json-schema.",
    )
  })

  test("names the tool when a schema can't be converted to JSON Schema", () => {
    expect(() =>
      tool({
        name: "clock",
        description: "Tell the time.",
        input: z.object({}),
        output: z.string().transform((value) => new Date(value)),
      }),
    ).toThrow("Tool `clock`'s zod output schema can't be converted to JSON Schema: ")
  })
})

describe("tool (dynamic JSON Schema)", () => {
  test("forwards JSON Schema and description through toDefinitions", () => {
    const jsonSchema = {
      type: "object" as const,
      properties: { city: { type: "string" } },
      required: ["city"],
    }
    const lookup = tool({
      name: "lookup",
      description: "Look up something",
      input: jsonSchema,
      execute: () => Effect.succeed({ ok: true }),
    })
    const [definition] = toDefinitions([lookup])
    expect(definition?.name).toBe("lookup")
    expect(definition?.description).toBe("Look up something")
    expect(definition?.inputSchema).toEqual(jsonSchema)
  })

  test("execute receives the raw input untouched", async () => {
    const seen: unknown[] = []
    const echo = tool({
      name: "echo",
      description: "echo",
      input: { type: "object" },
      execute: (params) =>
        Effect.sync(() => {
          seen.push(params)
          return { ok: true }
        }),
    })
    const result = await Effect.runPromise(echo.execute({ hello: "world" }))
    expect(seen).toEqual([{ hello: "world" }])
    expect(result).toEqual({ ok: true })
  })
})
