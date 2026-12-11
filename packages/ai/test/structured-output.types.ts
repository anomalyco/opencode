import { toStandardJsonSchema } from "@valibot/to-json-schema"
import { Effect, Schema, Stream } from "effect"
import * as v from "valibot"
import { z } from "zod"
import { ai, type Finish } from "../src/effect.js"
import { PromiseAPI } from "./lib/promise-api.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { languageModel } from "./lib/model.js"

const model = languageModel({
  id: "example",
  provider: "openai",
  api: OpenAIChat.api.with({ baseURL: "https://example.com/v1" }),
})

type Success<T> = T extends Effect.Effect<infer A, infer _E, infer _R> ? A : never
type StreamEvent<T> = T extends Stream.Stream<infer A, infer _E, infer _R> ? A : never
type Equal<A, B> = [A, B] extends [B, A] ? true : false
type Assert<T extends true> = T

const Weather = z.object({ city: z.string(), unit: z.enum(["C", "F"]).default("C") })
const User = toStandardJsonSchema(v.object({ name: v.string(), age: v.number() }))

const zod = ai.generate({ model, prompt: "Hello", schema: Weather })
type ZodObject = Assert<Equal<Success<typeof zod>["object"], { city: string; unit: "C" | "F" }>>

const valibot = ai.generate({ model, prompt: "Hello", schema: User })
type ValibotObject = Assert<Equal<Success<typeof valibot>["object"], { name: string; age: number }>>

const effect = ai.generate({ model, prompt: "Hello", schema: Schema.Struct({ answer: Schema.String }) })
type EffectObject = Assert<Equal<Success<typeof effect>["object"], { readonly answer: string }>>

const streamed = ai.stream({ model, prompt: "Hello", schema: Weather })
type StreamObject = Assert<
  Equal<
    Extract<StreamEvent<typeof streamed>, { readonly type: "finish" }>,
    Finish & { readonly object: z.infer<typeof Weather> }
  >
>

const looped = ai.loop({ model, prompt: "Hello", tools: [], schema: User })
type LoopObject = Assert<
  Equal<
    Extract<StreamEvent<typeof looped>, { readonly type: "finish" }>,
    Finish & { readonly object: { name: string; age: number } }
  >
>

void PromiseAPI.ai.object({ model, prompt: "Hello", schema: Weather }).then((object) => object.unit satisfies "C" | "F")
void PromiseAPI.ai.object({ model, prompt: "Hello", schema: User }).then((object) => object.age satisfies number)
void PromiseAPI.ai
  .generate({ model, prompt: "Hello", schema: Weather })
  .then((response) => response.object.city satisfies string)

// @ts-expect-error a Zod object answer has no other keys.
void PromiseAPI.ai.object({ model, prompt: "Hello", schema: Weather }).then((object) => object.temperature)

// @ts-expect-error a schema is an Effect Schema, a Standard Schema or a JSON Schema.
ai.generate({ model, prompt: "Hello", schema: "object" })

// @ts-expect-error `object` makes one call whose answer is the hidden tool's, so it takes no other tools.
ai.object({ model, prompt: "Hello", tools: [], schema: Weather })
// @ts-expect-error `object` takes no tool choice either.
ai.object({ model, prompt: "Hello", toolChoice: "auto", schema: Weather })
// @ts-expect-error `object` takes plain input only, never a built `LLMRequest`.
ai.object({ ...ai.request({ model, prompt: "Hello" }), schema: Weather })
// @ts-expect-error the Promise `object` takes no tools either.
void PromiseAPI.ai.object({ model, prompt: "Hello", tools: [], schema: Weather })
// @ts-expect-error the Promise `object` takes no tool choice either.
void PromiseAPI.ai.object({ model, prompt: "Hello", toolChoice: "auto", schema: Weather })
// @ts-expect-error the Promise `object` takes plain input only, never a built `LLMRequest`.
void PromiseAPI.ai.object({ ...PromiseAPI.ai.request({ model, prompt: "Hello" }), schema: Weather })

const events = PromiseAPI.ai.stream({ model, prompt: "Hello" })
// @ts-expect-error `collect` makes no request, so it takes no middleware; the call that made `events` takes it.
void PromiseAPI.ai.collect(events, { middleware: undefined })

void (true satisfies ZodObject)
void (true satisfies ValibotObject)
void (true satisfies EffectObject)
void (true satisfies StreamObject)
void (true satisfies LoopObject)
