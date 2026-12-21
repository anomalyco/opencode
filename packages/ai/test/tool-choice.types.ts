import { Effect, Schema } from "effect"
import { ai, tool, ToolDefinition, type Tool } from "../src/effect.js"
import { PromiseAPI } from "./lib/promise-api.js"
import * as OpenAIChat from "../src/protocols/openai-chat.js"
import { Auth } from "../src/route/auth.js"
import { languageModel } from "./lib/model.js"

const model = languageModel({
  id: "gpt-4o-mini",
  provider: "openai",
  api: OpenAIChat.api.with({ auth: Auth.bearer("fixture") }),
})

const weather = tool({
  name: "weather",
  description: "Get weather.",
  input: Schema.Struct({ city: Schema.String }),
  execute: (input) => Effect.succeed(input.city),
})
const echo = PromiseAPI.tool({
  name: "echo",
  description: "Echo text.",
  input: Schema.String,
  execute: (input) => input,
})

weather.name satisfies "weather"
echo.name satisfies "echo"

// A forced name must be one of the request's literal tool names.
ai.request({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name: "weather" } })
ai.generate({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name: "weather" } })
ai.stream({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name: "weather" } })
ai.loop({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name: "weather" } })
PromiseAPI.ai.generate({ model, prompt: "Hi.", tools: [echo], toolChoice: { type: "tool", name: "echo" } })
ai.request({ model, prompt: "Hi.", tools: [weather], toolChoice: "required" })
ai.request({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "auto", disableParallelToolUse: true } })

// @ts-expect-error "wether" is not one of the request's tools.
ai.request({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name: "wether" } })
// @ts-expect-error "wether" is not one of the request's tools.
ai.generate({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name: "wether" } })
// @ts-expect-error "wether" is not one of the request's tools.
ai.loop({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name: "wether" } })
// @ts-expect-error "weather" is not one of the request's tools.
PromiseAPI.ai.generate({ model, prompt: "Hi.", tools: [echo], toolChoice: { type: "tool", name: "weather" } })

// Names not known statically fall back to `string` and are checked when the request is sent.
const dynamic: ReadonlyArray<Tool> = [weather]
ai.request({ model, prompt: "Hi.", tools: dynamic, toolChoice: { type: "tool", name: "anything" } })
const definition = ToolDefinition.make({ name: "lookup", description: "Look up.", inputSchema: { type: "object" } })
ai.request({ model, prompt: "Hi.", tools: [definition], toolChoice: { type: "tool", name: "anything" } })
ai.request({
  model,
  prompt: "Hi.",
  tools: [{ name: "lookup", description: "Look up.", inputSchema: { type: "object" } }],
  toolChoice: { type: "tool", name: "anything" },
})
const name: string = "weather"
ai.request({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name } })

// A built request spreads back in with its tool choice.
const built = ai.request({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool", name: "weather" } })
ai.loop({ ...built, tools: [weather] })

// @ts-expect-error A forced tool choice needs a name.
ai.request({ model, prompt: "Hi.", tools: [weather], toolChoice: { type: "tool" } })
// @ts-expect-error A string is always a mode; force a tool with { type: "tool", name }.
ai.request({ model, prompt: "Hi.", tools: [weather], toolChoice: "weather" })
