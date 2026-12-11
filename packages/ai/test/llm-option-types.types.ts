import { Effect, Schema, Stream } from "effect"
import {
  ai,
  type AssistantMessage,
  Message,
  type Finish,
  type LanguageModel,
  type NativeOptionsOf,
  type NativeOptions,
  type RequestOptions,
} from "../src/effect.js"
import type { Service } from "../src/ai.js"
import { PromiseAPI } from "./lib/promise-api.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { languageModel } from "./lib/model.js"

interface ExampleOptions {
  readonly [key: string]: unknown
  readonly mode?: "fast" | "thorough"
}

type ExampleNativeOptions = NativeOptions & ExampleOptions

const model = languageModel<ExampleNativeOptions>({
  id: "example",
  provider: "openai",
  api: OpenAIChat.api.with({ baseURL: "https://example.com/v1" }),
})

type Requirements<T> = T extends Effect.Effect<infer _A, infer _E, infer R> ? R : never
type Success<T> = T extends Effect.Effect<infer A, infer _E, infer _R> ? A : never
type StreamEvent<T> = T extends Stream.Stream<infer A, infer _E, infer _R> ? A : never
type StreamRequirements<T> = T extends Stream.Stream<infer _A, infer _E, infer R> ? R : never
type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends true> = T

ai.request({ model, prompt: "Hello", native: { mode: "fast" } })
ai.request({ model, prompt: "Hello", native: { future: { option: true } } })

const generated = ai.generate(ai.request({ model, prompt: "Hello" }))
type GenerateRequirements = Assert<Equal<Requirements<typeof generated>, Service>>
const streamed = ai.stream(ai.request({ model, prompt: "Hello" }))
type StreamClientRequirements = Assert<Equal<StreamRequirements<typeof streamed>, Service>>
const generatedFromInput = ai.generate({ model, prompt: "Hello", native: { mode: "fast" } })
type InputGenerateRequirements = Assert<Equal<Requirements<typeof generatedFromInput>, Service>>
const streamedFromInput = ai.stream({ model, prompt: "Hello", native: { mode: "thorough" } })
type InputStreamRequirements = Assert<Equal<StreamRequirements<typeof streamedFromInput>, Service>>

ai.request({
  model,
  prompt: "Hello",
  // @ts-expect-error Known provider options preserve their value types.
  native: { mode: "slow" },
})

// @ts-expect-error Direct input keeps the selected model's provider option types.
ai.generate({ model, prompt: "Hello", native: { mode: "slow" } })
// @ts-expect-error Stream input keeps the selected model's provider option types.
ai.stream({ model, prompt: "Hello", native: { mode: "slow" } })

const generatedObject = ai.generate({
  model,
  prompt: "Hello",
  schema: Schema.Struct({ answer: Schema.String }),
  native: { mode: "thorough" },
})
type StructuredOutputRequirements = Assert<Equal<Requirements<typeof generatedObject>, Service>>
type StructuredOutputValue = Assert<Equal<Success<typeof generatedObject>["object"], { readonly answer: string }>>
type StructuredOutputMessage = Assert<Equal<Success<typeof generatedObject>["message"], AssistantMessage>>

const generatedDynamicObject = ai.generate({
  model,
  prompt: "Hello",
  schema: { type: "object" },
})
type GenerateDynamicObjectRequirements = Assert<Equal<Requirements<typeof generatedDynamicObject>, Service>>
type GenerateDynamicObjectValue = Assert<Equal<Success<typeof generatedDynamicObject>["object"], unknown>>

// @ts-expect-error Structured output keeps the selected model's provider options.
ai.generate({ model, prompt: "Hello", schema: { type: "object" }, native: { mode: false } })

// @ts-expect-error A plain request has no decoded object.
void ai.generate({ model, prompt: "Hello" }).pipe(Effect.map((response) => response.object))

type FinishObject<T> = Extract<T, { readonly type: "finish" }> extends { readonly object?: infer O } ? O : never
const streamedObject = ai.stream({ model, prompt: "Hello", schema: Schema.Struct({ answer: Schema.String }) })
type StreamObjectValue = Assert<Equal<FinishObject<StreamEvent<typeof streamedObject>>, { readonly answer: string }>>
const loopedObject = ai.loop({ model, prompt: "Hello", tools: [], schema: Schema.Struct({ answer: Schema.String }) })
type LoopObjectValue = Assert<
  Equal<
    Extract<StreamEvent<typeof loopedObject>, { readonly type: "finish" }>,
    Finish & { readonly object: { readonly answer: string } }
  >
>
const untilObject = ai.loop({
  model,
  prompt: "Hello",
  tools: [],
  schema: Schema.Struct({ answer: Schema.String }),
  until: () => true,
})
type UntilObjectValue = Assert<
  Equal<
    Extract<StreamEvent<typeof untilObject>, { readonly type: "finish" }>,
    Finish & { readonly object?: { readonly answer: string } }
  >
>

// @ts-expect-error A tool call is never a text answer, so `text` takes no tools.
void ai.text({ model, prompt: "Hello", tools: [] })
// @ts-expect-error nor a tool choice.
void ai.text({ model, prompt: "Hello", toolChoice: "auto" })
const builtRequest = ai.request({ model, prompt: "Hello" })
// @ts-expect-error `text` takes plain input only, never a built `LLMRequest`.
void ai.text(builtRequest)
// @ts-expect-error spreading a built `LLMRequest` keeps `tools`, so `text` rejects it too.
void ai.text({ ...builtRequest, messages: builtRequest.messages })
// @ts-expect-error Promise `text` takes no tools.
void PromiseAPI.ai.text({ model, prompt: "Hello", tools: [] })
// @ts-expect-error Promise `text` takes no tool choice.
void PromiseAPI.ai.text({ model, prompt: "Hello", toolChoice: "auto" })
const promiseBuiltRequest = PromiseAPI.ai.request({ model, prompt: "Hello" })
// @ts-expect-error Promise `text` takes plain input only, never a built `LLMRequest`.
void PromiseAPI.ai.text(promiseBuiltRequest)
// @ts-expect-error spreading a Promise built `LLMRequest` keeps `tools`, so `text` rejects it too.
void PromiseAPI.ai.text({ ...promiseBuiltRequest, messages: promiseBuiltRequest.messages })

declare const generic: LanguageModel
ai.request({ model: generic, prompt: "Hello", native: { arbitrary: { option: true } } })

const options: NativeOptionsOf<typeof model> = { mode: "fast" }
void (options satisfies NativeOptionsOf<typeof model>)
void (true satisfies GenerateRequirements)
void (true satisfies StreamClientRequirements)
void (true satisfies InputGenerateRequirements)
void (true satisfies InputStreamRequirements)
void (true satisfies StructuredOutputRequirements)
void (true satisfies GenerateDynamicObjectRequirements)
void (true satisfies StructuredOutputValue)
void (true satisfies StructuredOutputMessage)
void (true satisfies GenerateDynamicObjectValue)
void (true satisfies StreamObjectValue)
void (true satisfies LoopObjectValue)
void (true satisfies UntilObjectValue)
declare const loopOptions: { readonly until?: (state: { readonly steps: ReadonlyArray<unknown> }) => boolean }
const optionalUntil = ai.loop({
  model,
  prompt: "Hello",
  tools: [],
  schema: Schema.Struct({ answer: Schema.String }),
  ...loopOptions,
})
type OptionalUntilValue = Assert<
  Equal<
    Extract<StreamEvent<typeof optionalUntil>, { readonly type: "finish" }>,
    Finish & { readonly object?: { readonly answer: string } }
  >
>
void (true satisfies OptionalUntilValue)

void PromiseAPI.ai
  .generate({ model, prompt: "Hello", schema: Schema.Struct({ answer: Schema.String }) })
  .then((response) => response.object.answer satisfies string)
void PromiseAPI.ai.generate({ model, prompt: "Hello", native: { mode: "fast" } })
void PromiseAPI.ai.stream({ model, prompt: "Hello", native: { mode: "thorough" } })
void PromiseAPI.ai.generate(PromiseAPI.ai.request({ model, prompt: "Hello" }))
void PromiseAPI.ai.stream(PromiseAPI.ai.request({ model, prompt: "Hello" }))
// @ts-expect-error Promise direct input keeps the selected model's provider option types.
void PromiseAPI.ai.generate({ model, prompt: "Hello", native: { mode: "slow" } })
// @ts-expect-error Promise stream input keeps the selected model's provider option types.
void PromiseAPI.ai.stream({ model, prompt: "Hello", native: { mode: "slow" } })

ai.request({ model, system: "Be brief.", prompt: "Hello" })
ai.request({ model, system: "Be brief.", messages: [] })
// @ts-expect-error A request needs `prompt` or `messages`.
ai.request({ model })
// @ts-expect-error A request takes `prompt` or `messages`, not both.
ai.request({ model, prompt: "Hello", messages: [] })
// @ts-expect-error Effect generate needs `prompt` or `messages`.
ai.generate({ model, system: "Be brief." })
// @ts-expect-error Effect stream takes `prompt` or `messages`, not both.
ai.stream({ model, prompt: "Hello", messages: [] })
// @ts-expect-error Effect loop needs `prompt` or `messages`.
ai.loop({ model, tools: [] })
// @ts-expect-error Effect structured output takes `prompt` or `messages`, not both.
ai.generate({ model, prompt: "Hello", messages: [], schema: Schema.String })
// @ts-expect-error Promise generate needs `prompt` or `messages`.
void PromiseAPI.ai.generate({ model })
// @ts-expect-error Promise stream takes `prompt` or `messages`, not both.
PromiseAPI.ai.stream({ model, prompt: "Hello", messages: [] })
// @ts-expect-error Promise loop takes `prompt` or `messages`, not both.
PromiseAPI.ai.loop({ model, prompt: "Hello", messages: [], tools: [] })
PromiseAPI.ai.loop({ model, messages: [], tools: [] })
// Per-request HTTP settings sit under `http`.
ai.request({ model, prompt: "Hello", http: { headers: { "x-trace": "1" }, timeout: 30_000, fetch: globalThis.fetch } })
ai.request({ model, prompt: "Hello", http: { timeout: { total: false, headers: 1_000, chunk: 2_000 } } })
ai.request({ model, prompt: "Hello", http: { query: { trace: "1" }, body: { extra: true }, encoding: "gzip" } })
// @ts-expect-error Headers moved into `http`.
ai.request({ model, prompt: "Hello", headers: { "x-trace": "1" } })
// @ts-expect-error Timeouts moved into `http`.
ai.request({ model, prompt: "Hello", timeout: 1_000 })
// @ts-expect-error `fetch` is per request, not a model option.
const modelOptions: RequestOptions = { http: { fetch: globalThis.fetch } }

// Portable knobs sit at the top level; editing one is a flat spread.
const knobs = ai.request({ model, prompt: "Hello", maxTokens: 256, temperature: 0, stop: ["END"] })
ai.generate({ ...knobs, maxTokens: 512 })
// @ts-expect-error The nested `generation` object was removed.
ai.request({ model, prompt: "Hello", generation: { maxTokens: 256 } })

// Text exists on any message; reasoning and tool calls only on an assistant message.
Message.text(Message.user("Hi"))
// @ts-expect-error Only assistant messages have tool calls.
Message.toolCalls(Message.user("Hi"))
// @ts-expect-error Only assistant messages have reasoning.
Message.reasoning(Message.system("Be brief"))
