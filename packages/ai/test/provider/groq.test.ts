import { internal } from "../../src/api-internal.js"
import { expect } from "bun:test"
import { Effect } from "effect"
import { ai, Message } from "../../src/effect.js"
import { OpenAIChat } from "../../src/protocols/openai-chat.js"
import { Groq } from "../../src/providers/groq.js"
import { compileRequest } from "../../src/route/client.js"
import { it } from "../lib/effect.js"
import { weatherTool } from "../recorded-scenarios.js"
import { languageModel } from "../lib/model.js"

it.effect("Groq reuses Chat streaming and defaults to parsed reasoning", () =>
  Effect.gen(function* () {
    const model = Groq.groq({ apiKey: "fixture" }).model("llama-3.3-70b-versatile")
    expect(internal(model.api).protocol.stream).toBe(OpenAIChat.protocol.stream)
    expect(model.api.baseURL).toBe("https://api.groq.com/openai/v1")
    const compiled = yield* compileRequest(ai.request({ model, prompt: "Hello", tools: [weatherTool], maxTokens: 64 }))
    expect(compiled.body).toMatchObject({
      max_completion_tokens: 64,
      stream_options: { include_usage: true },
      reasoning_format: "parsed",
    })
    for (const key of ["store", "max_tokens", "include_reasoning", "parallel_tool_calls", "service_tier", "user"])
      expect(compiled.body[key]).toBeUndefined()
    expect(compiled.body.tools?.[0]?.function).not.toHaveProperty("strict")
  }),
)

it.effect("Groq lowers its own options for custom catalog identities and endpoints", () =>
  Effect.gen(function* () {
    const model = languageModel({
      ...Groq.model("qwen/qwen3.6-27b", {
        apiKey: "fixture",
        baseURL: "https://gateway.example/v1",
        headers: { "x-client": "test" },
        body: { custom: "value" },
        reasoningEffort: "default",
        parallelToolCalls: true,
        serviceTier: "flex",
        user: "test-user",
      }),
      provider: "custom-groq",
    })
    const compiled = yield* compileRequest(
      ai.request({
        model,
        prompt: "Hello",
        tools: [weatherTool],
        native: { parallelToolCalls: false, includeReasoning: false },
      }),
    )
    expect(model.api.baseURL).toBe("https://gateway.example/v1")
    expect(model.options?.http?.headers).toEqual({ "x-client": "test" })
    expect(model.options?.http?.body).toEqual({ custom: "value" })
    expect(compiled.body).toMatchObject({
      reasoning_effort: "default",
      reasoning_format: "parsed",
      parallel_tool_calls: false,
      service_tier: "flex",
      user: "test-user",
    })
    expect(compiled.body.include_reasoning).toBeUndefined()
    for (const key of ["reasoningFormat", "reasoningEffort", "parallelToolCalls", "serviceTier"])
      expect(compiled.body).not.toHaveProperty(key)
  }),
)

it.effect("Groq honors disableParallelToolUse and sends parallel_tool_calls only with tools", () =>
  Effect.gen(function* () {
    const model = Groq.groq({ apiKey: "fixture" }).model("openai/gpt-oss-20b")
    const withTools = yield* compileRequest(
      ai.request({
        model,
        prompt: "Hello",
        tools: [weatherTool],
        toolChoice: { type: "auto", disableParallelToolUse: true },
      }),
    )
    expect(withTools.body.parallel_tool_calls).toBe(false)
    const withoutTools = yield* compileRequest(
      ai.request({ model, prompt: "Hello", native: { parallelToolCalls: true } }),
    )
    expect(withoutTools.body).not.toHaveProperty("parallel_tool_calls")
  }),
)

it.effect("Groq replays reasoning only when present and preserves explicit reasoning exclusion", () =>
  Effect.gen(function* () {
    const compiled = yield* compileRequest(
      ai.request({
        model: Groq.groq({ apiKey: "fixture" }).model("openai/gpt-oss-20b"),
        messages: [
          Message.user("Think"),
          Message.assistant([
            { type: "reasoning", text: "Thinking" },
            { type: "text", text: "Answer" },
          ]),
          Message.user("Again"),
          Message.assistant("Answer only"),
          Message.user("Continue"),
        ],
        native: { reasoningEffort: "low", includeReasoning: false },
      }),
    )
    expect(compiled.body).toMatchObject({ reasoning_effort: "low", include_reasoning: false })
    expect(compiled.body.reasoning_format).toBeUndefined()
    expect(compiled.body.messages[1]).toMatchObject({ reasoning: "Thinking", content: "Answer" })
    expect(compiled.body.messages[1]).not.toHaveProperty("reasoning_content")
    expect(compiled.body.messages[3]).not.toHaveProperty("reasoning")
  }),
)

it.effect("Groq omits reasoning_format for the GPT-OSS family by default", () =>
  Effect.gen(function* () {
    for (const id of ["openai/gpt-oss-20b", "openai/gpt-oss-120b", "openai/gpt-oss-safeguard-20b"]) {
      const compiled = yield* compileRequest(
        ai.request({ model: Groq.groq({ apiKey: "fixture" }).model(id), prompt: "Hello" }),
      )
      expect(compiled.body.reasoning_format).toBeUndefined()
      expect(compiled.body.include_reasoning).toBeUndefined()
    }
  }),
)

it.effect("Groq omits reasoning_format for non-reasoning models", () =>
  Effect.gen(function* () {
    const provider = Groq.groq({ apiKey: "fixture" })
    for (const id of ["allam-2-7b", "meta-llama/llama-prompt-guard-2-22m", "meta-llama/llama-prompt-guard-2-86m"]) {
      const compiled = yield* compileRequest(ai.request({ model: provider.model(id), prompt: "Hello" }))
      expect(compiled.body.reasoning_format).toBeUndefined()
    }

    const unsupported = languageModel({
      ...provider.model("llama-3.3-70b-versatile"),
      capabilities: { reasoning: { supported: false } },
    })
    expect(
      (yield* compileRequest(ai.request({ model: unsupported, prompt: "Hello" }))).body.reasoning_format,
    ).toBeUndefined()

    const supported = languageModel({
      ...provider.model("allam-2-7b"),
      capabilities: { reasoning: { supported: true } },
    })
    expect((yield* compileRequest(ai.request({ model: supported, prompt: "Hello" }))).body.reasoning_format).toBe(
      "parsed",
    )

    const standalone = yield* compileRequest(ai.request({ model: provider.model("qwen/qwen3-32b"), prompt: "Hello" }))
    expect(standalone.body.reasoning_format).toBe("parsed")
  }),
)

it.effect("Groq validates option types", () =>
  Effect.gen(function* () {
    const error = yield* compileRequest(
      ai.request({
        model: Groq.groq({ apiKey: "fixture" }).model("qwen"),
        prompt: "Hello",
        native: { includeReasoning: "false" },
      }),
    ).pipe(Effect.flip)
    expect(error.reason._tag).toBe("InvalidRequest")
  }),
)
