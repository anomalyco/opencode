import { Effect, Schema } from "effect"
import { toStandardJsonSchema } from "@valibot/to-json-schema"
import * as v from "valibot"
import { z } from "zod"
import { ai, type ExecutableTool, tool, ToolRuntime } from "../src/effect.js"
import { toDefinitions, type PromiseExecutableTool, type PromiseTool } from "../src/tool.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { Auth } from "../src/route/auth.js"
import { PromiseAPI } from "./lib/promise-api.js"
import { languageModel } from "./lib/model.js"

const request = ai.request({
  model: languageModel({
    id: "gpt-4o-mini",
    provider: "openai",
    api: OpenAIChat.api.with({ baseURL: "https://api.openai.com/v1", auth: Auth.bearer("fixture") }),
  }),
  prompt: "Use the tool.",
})

const executable = tool({
  name: "executable",
  description: "Get weather.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ forecast: Schema.String }),
  execute: (input) => Effect.succeed({ forecast: input.city }),
})

const schemaOnly = tool({
  name: "schemaOnly",
  description: "Get weather.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ forecast: Schema.String }),
})

tool({
  name: "forecast",
  description: "Encode success before projection.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ forecast: Schema.NumberFromString }),
  execute: () => Effect.succeed({ forecast: 1 }),
  toModelOutput: ({ id, input, output }) => [{ type: "text", text: `${id}:${input.city}:${output.forecast}` }],
})

ai.stream(request)
ai.generate({ ...request, tools: toDefinitions([schemaOnly]) })
ToolRuntime.dispatch([executable], { type: "tool-call", id: "call_1", name: "executable", input: { city: "Paris" } })

ai.stream({ model: request.model, prompt: "Use the tool.", tools: [schemaOnly, executable] })
ai.generate({
  model: request.model,
  prompt: "Use the tool.",
  tools: [schemaOnly, { name: "raw", description: "Raw.", inputSchema: {} }],
})
// @ts-expect-error A tool needs a name.
tool({ description: "Unnamed.", input: Schema.String })
// @ts-expect-error Tools are an array, not a record.
ai.loop({ model: request.model, prompt: "Use the tool.", tools: { executable } })

const code = Schema.Struct({ code: Schema.String })

tool({
  name: "run_code",
  description: "Run JavaScript.",
  input: code,
  output: Schema.String,
  freeform: { type: "lark", grammar: 'start: "ZZ" /[0-9]{3}/' },
  execute: (input) => Effect.succeed(input.code),
})

PromiseAPI.tool({
  name: "run_code",
  description: "Run JavaScript.",
  input: code,
  freeform: { type: "regex", pattern: "ZZ[0-9]{3}" },
  execute: (input) => input.code,
})

tool({
  name: "run_code",
  description: "Run JavaScript.",
  input: Schema.Struct({ code: Schema.Number }),
  output: Schema.String,
  // @ts-expect-error A freeform tool's only parameter must be a string.
  freeform: { type: "text" },
})

PromiseAPI.tool({
  name: "run_code",
  description: "Run JavaScript.",
  input: Schema.Struct({ code: Schema.String, language: Schema.String }),
  // @ts-expect-error A freeform tool takes exactly one parameter.
  freeform: { type: "text" },
  execute: () => undefined,
})

PromiseAPI.tool({
  name: "run_code",
  description: "Run JavaScript.",
  input: Schema.Struct({ code: Schema.optional(Schema.String) }),
  // @ts-expect-error A freeform tool's parameter must be required.
  freeform: { type: "text" },
  execute: () => undefined,
})

const sum = {
  name: "sum",
  description: "Add two numbers.",
  input: Schema.Struct({ a: Schema.Number, b: Schema.Number }),
  output: Schema.Number,
  toModelOutput: ({ output }: { readonly output: number }) => [{ type: "text" as const, text: String(output) }],
}
const declared: PromiseTool<typeof sum.input, typeof Schema.Number> = PromiseAPI.tool(sum)
const effectSum: ExecutableTool = tool({ ...sum, execute: ({ a, b }) => Effect.succeed(a + b) })
const promiseSum: PromiseExecutableTool = PromiseAPI.tool({ ...sum, execute: async ({ a, b }) => a + b })
toDefinitions([
  declared,
  effectSum,
  promiseSum,
  PromiseAPI.tool({ name: "dynamic", description: "Look up.", input: {} }),
])

// @ts-expect-error The Effect tool's execute returns an Effect.
tool({ ...sum, execute: ({ a, b }) => a + b })
// @ts-expect-error The execute result must match `output`.
PromiseAPI.tool({ ...sum, execute: async () => "3" })

type Equal<A, B> = [A, B] extends [B, A] ? true : false
const raw = { type: "object", properties: { city: { type: "string" } } }
tool({
  name: "raw",
  description: "Raw JSON Schema input.",
  input: raw,
  output: { type: "object" },
  execute: (input) => Effect.succeed(true satisfies Equal<typeof input, unknown>),
})
PromiseAPI.tool({ name: "raw", description: "Raw JSON Schema input.", input: raw, execute: (input) => input })
// @ts-expect-error `parameters` is now `input`.
tool({ name: "old", description: "Old option.", parameters: Schema.String })
// @ts-expect-error `jsonSchema` is now `input`.
PromiseAPI.tool({ name: "old", description: "Old option.", jsonSchema: raw })
// @ts-expect-error `success` is now `output`.
tool({ name: "old", description: "Old option.", input: Schema.String, success: Schema.String })
// @ts-expect-error `outputSchema` is now `output`.
PromiseAPI.tool({ name: "old", description: "Old option.", input: raw, outputSchema: { type: "object" } })
// @ts-expect-error A JSON Schema `output` goes with a JSON Schema `input`; an Effect Schema `input` takes an Effect Schema `output`.
tool({ name: "mixed", description: "Mixed.", input: Schema.String, output: { type: "object" } })
// @ts-expect-error An Effect Schema `output` goes with an Effect Schema `input`; a JSON Schema `input` takes a JSON Schema `output`.
PromiseAPI.tool({ name: "mixed", description: "Mixed.", input: raw, output: Schema.String })

const zodCity = z.object({ city: z.string(), unit: z.string().default("C") })

tool({
  name: "zod",
  description: "Type Zod input and output.",
  input: zodCity,
  output: z.object({ forecast: z.string() }),
  execute: (input) => Effect.succeed({ forecast: input.city + input.unit.toUpperCase() }),
  toModelOutput: ({ input, output }) => [{ type: "text", text: `${input.city}:${output.forecast}` }],
})

tool({
  name: "zod",
  description: "Check Zod output.",
  input: zodCity,
  output: z.object({ forecast: z.string() }),
  // @ts-expect-error The output schema needs a string forecast.
  execute: () => Effect.succeed({ forecast: 1 }),
})

PromiseAPI.tool({
  name: "zod_code",
  description: "Run JavaScript.",
  input: z.object({ code: z.string() }),
  freeform: { type: "text" },
  // @ts-expect-error Zod input is typed.
  execute: (input) => input.missing,
})

PromiseAPI.tool({
  name: "valibot",
  description: "Type Valibot input and output.",
  input: toStandardJsonSchema(v.object({ city: v.string() })),
  output: toStandardJsonSchema(v.object({ temperature: v.number() })),
  // @ts-expect-error The output schema needs a number.
  execute: async (input) => ({ temperature: input.city }),
})
