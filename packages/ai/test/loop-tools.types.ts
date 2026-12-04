import { Effect, Schema } from "effect"
import { ai, LanguageModel, tool } from "../src/effect.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { imageGeneration } from "../src/providers/openai.js"
import { Auth } from "../src/route/auth.js"
import { PromiseAPI } from "./lib/promise-api.js"

const model = LanguageModel.make({
  id: "gpt-4o-mini",
  provider: "openai",
  api: OpenAIChat.api.with({ auth: Auth.bearer("fixture") }),
})

const add = PromiseAPI.tool({
  name: "add",
  description: "Add two numbers.",
  input: Schema.Struct({ a: Schema.Number, b: Schema.Number }),
  execute: (input) => input.a + input.b,
})

const echo = PromiseAPI.tool({
  name: "echo",
  description: "Echo text.",
  input: Schema.String,
  execute: (input) => input.toUpperCase(),
})

const weather = tool({
  name: "weather",
  description: "Get weather.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ forecast: Schema.String }),
  execute: (input) => Effect.succeed({ forecast: input.city }),
})

const shout = tool({
  name: "shout",
  description: "Shout text.",
  input: Schema.String,
  output: Schema.String,
  execute: (input) => Effect.succeed(input.toUpperCase()),
})

const schemaOnly = tool({
  name: "schemaOnly",
  description: "Get weather.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ forecast: Schema.String }),
})

PromiseAPI.ai.loop({ model, prompt: "Add 2 and 3.", tools: [add] })
PromiseAPI.ai.loop({ model, prompt: "Get weather.", tools: [weather] })
PromiseAPI.ai.loop({ model, prompt: "Use any tool.", tools: [add, echo, weather, shout] })
ai.loop({ model, prompt: "Add 2 and 3.", tools: [add] })
ai.loop({ model, prompt: "Get weather.", tools: [weather] })
ai.loop({ model, prompt: "Use any tool.", tools: [add, echo, weather, shout] })

// @ts-expect-error The loop runs tools, so each one needs an execute handler.
ai.loop({ model, prompt: "Get weather.", tools: [schemaOnly] })
// @ts-expect-error The loop runs tools, so each one needs an execute handler.
PromiseAPI.ai.loop({ model, prompt: "Get weather.", tools: [schemaOnly] })

// The provider runs hosted tools, so they go next to executable ones the same way they do in a single call.
const hosted = { name: "web_search", description: "Search the web.", inputSchema: {}, native: { openai: {} } }
ai.loop({ model, prompt: "Draw the weather.", tools: [weather, imageGeneration(), hosted] })
PromiseAPI.ai.loop({ model, prompt: "Draw the weather.", tools: [add, imageGeneration(), hosted] })
ai.loop({ model, prompt: "Draw.", tools: [imageGeneration()], schema: Schema.Struct({ caption: Schema.String }) })

const unavailable = () => {
  throw new Error("Unavailable.")
}
const fail = PromiseAPI.tool({ name: "fail", description: "Fail.", input: Schema.String, execute: unavailable })
const parse = PromiseAPI.tool({
  name: "parse",
  description: "Parse.",
  input: Schema.String,
  execute: (text) => JSON.parse(text),
})
const inspect = tool({
  name: "inspect",
  description: "Inspect.",
  input: Schema.String,
  execute: () => Effect.succeed<unknown>(1),
})
PromiseAPI.ai.loop({ model, prompt: "Fail.", tools: [fail, parse, inspect] })

// A built text request is a plain object: spread it into `loop`, or add `schema` to `generate`.
const built = ai.request({ model, prompt: "Add 1 and 2." })
ai.loop({ ...built, tools: [add] })
ai.generate({ ...built, schema: Schema.Struct({ sum: Schema.Number }) }).pipe(
  Effect.map((response) => response.object.sum satisfies number),
)
