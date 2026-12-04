import { Effect, Formatter, Schema, Stream } from "effect"
import { HttpClientResponse } from "effect/http"
import { NodeFileSystem } from "@effect/platform-node"
import { AI, ai, LanguageModel, Media, Message, ProviderID, ToolRuntime } from "@opencode/ai/effect"
import { tool } from "@opencode/ai/effect"
import { Api } from "../src/api.js"
import { Auth } from "../src/route/auth.js"
import { RequestExecutor } from "../src/route/executor.js"
import { Framing } from "../src/route/framing.js"
import { Protocol } from "../src/route/protocol.js"
import { OpenAI } from "@opencode/ai/providers"

/**
 * A runnable walkthrough of the LLM package use-site API.
 *
 * Run from `packages/ai` with an OpenAI key in the environment:
 *
 *   OPENAI_API_KEY=... bun example/tutorial.ts [example]
 *
 * where `example` is one of the keys of `examples` at the bottom (default
 * `tools`). The `fake` example runs offline and needs no key.
 *
 * The file is intentionally written as a normal TypeScript program. You can
 * hover imports and local values to see how the public API is typed.
 */

// 1. Create a provider from flat settings. Connection settings (`apiKey`,
// `baseURL`, `headers`, ...) sit next to provider options such as `store`. The
// API key defaults to `OPENAI_API_KEY`. `.model(id, { api })` picks the API:
// the default language API (responses), `"chat-completions"`, or
// `"openai-images"` for image generation.
const openai = OpenAI.openai({ store: false })
const model = LanguageModel.update(openai.model("gpt-4o-mini"), { options: { maxTokens: 160 } })

// 2. Build a provider-neutral request. This is useful when reusing one request
// across generate and stream examples.
//
// Options can live on both the model and the request:
//
//   - `maxTokens`, `temperature`, `topP`, `topK`, penalties, `seed` and `stop`:
//     common controls set at the top level.
//   - `affinity`: stable cache affinity for protocols that support it.
//   - `providerOptions`: model-typed provider-native behavior. For example,
//     OpenAI store behavior, Anthropic thinking, Gemini thinking config, or
//     OpenRouter routing/reasoning.
//   - `http`: last-resort serializable overlays for final request body, headers,
//     and query params. Prefer typed `providerOptions` when a field is stable.
//
// Model options are defaults. Request options override them for this call.
const request = ai.request({
  model,
  system: "You are concise and practical.",
  prompt: "Tell me a joke",
  maxTokens: 80,
  temperature: 0.7,
  affinity: "tutorial-joke",
})

// 3. `generate` sends the request and folds the event stream into one result:
// the assistant `message`, `usage` and `finish`. `ai.text` returns just the text.
const generateOnce = Effect.gen(function* () {
  const response = yield* ai.generate(request)

  console.log("\n== generate ==")
  console.log("generated text:", Message.text(response.message))
  console.log("usage", Formatter.formatJson(response.usage, { space: 2 }))
})

// 4. `stream` exposes provider output as common `StreamEvent`s for UIs that want
// incremental text, reasoning, tool input, usage, or finish events.
const streamText = ai.stream(request).pipe(
  Stream.tap((event) =>
    Effect.sync(() => {
      if (event.type === "text-delta") process.stdout.write(`\ntext: ${event.text}`)
      if (event.type === "finish")
        process.stdout.write(`\nfinish: ${event.reason}${event.raw ? ` (${event.raw})` : ""}\n`)
    }),
  ),
  Stream.runDrain,
)

// 5. Tools are typed with Effect Schema. Provider turns remain explicit:
// advertise definitions on the request, stream one turn, dispatch local calls,
// then persist/build follow-up history in the enclosing product flow.
const tools = [
  tool({
    name: "get_weather",
    description: "Get current weather for a city.",
    input: Schema.Struct({ city: Schema.String }),
    output: Schema.Struct({ forecast: Schema.String }),
    execute: (input) => Effect.succeed({ forecast: `${input.city}: sunny, 72F` }),
  }),
]

const streamWithTools = Effect.gen(function* () {
  const request = ai.request({
    model,
    prompt: "Use get_weather for San Francisco, then answer in one sentence.",
    maxTokens: 80,
    temperature: 0,
    tools,
  })
  const events = Array.from(yield* ai.stream(request).pipe(Stream.runCollect))
  for (const event of events) {
    if (event.type === "tool-call") console.log("tool call", event.name, event.input)
    if (event.type === "text-delta") process.stdout.write(event.text)
    if (event.type !== "tool-call" || event.providerExecuted) continue
    const dispatched = yield* ToolRuntime.dispatch(tools, event)
    console.log("tool result", event.name, dispatched.result)

    // A durable agent would persist these messages before starting another
    // raw model turn. This tutorial keeps the boundary visible instead.
    const followUp = {
      ...request,
      messages: [
        ...request.messages,
        Message.assistant([event]),
        Message.tool({ ...event, result: dispatched.result }),
      ],
    }
    console.log("follow-up history messages:", followUp.messages.length)
  }
})

// 6. `schema` asks for structured output. It forces a hidden tool call, so the
// same call site works across providers, and decodes its input into `object`.
const WeatherReport = Schema.Struct({
  city: Schema.String,
  forecast: Schema.String,
  highFahrenheit: Schema.Number,
})

const generateStructuredObject = Effect.gen(function* () {
  const response = yield* ai.generate({
    model,
    system: "Return only structured weather data.",
    prompt: "Give me today's weather for San Francisco.",
    schema: WeatherReport,
    maxTokens: 120,
    temperature: 0,
  })

  console.log("\n== structured output ==")
  console.log(Formatter.formatJson(response.object, { space: 2 }))
})

// If the shape is only known at runtime, pass raw JSON Schema instead. The
// `.object` type is `unknown`; callers that need static types should validate it.
const generateDynamicObject = ai.generate({
  model,
  prompt: "Extract the city and forecast from: San Francisco is sunny.",
  schema: {
    type: "object",
    properties: {
      city: { type: "string" },
      forecast: { type: "string" },
    },
    required: ["city", "forecast"],
  },
})

// -----------------------------------------------------------------------------
// Part 2: provider composition with a fake provider
// -----------------------------------------------------------------------------

// A protocol is the provider-native API shape: common request -> body, response
// frames -> common events. This fake one turns text prompts into a JSON body
// and treats every SSE frame as output text.
const FakeBody = Schema.Struct({
  model: Schema.String,
  input: Schema.String,
})
type FakeBody = Schema.Schema.Type<typeof FakeBody>

const FakeProtocol = Protocol.make<FakeBody, string, string, void>({
  // Protocol ids are open strings, so external packages can define their own
  // protocols without changing this package.
  id: "fake-echo",
  body: {
    schema: FakeBody,
    from: (request) =>
      Effect.succeed({
        model: request.model.id,
        input: request.messages
          .flatMap((message) => [...message.content])
          .filter((part) => part.type === "text")
          .map((part) => part.text)
          .join("\n"),
      }),
  },
  stream: {
    event: Schema.String,
    initial: () => undefined,
    step: (_, frame) => Effect.succeed([undefined, [{ type: "text-delta", id: "text-0", text: frame }]] as const),
    onHalt: () => Effect.succeed([{ type: "finish", reason: "stop" }]),
  },
})

// An API is the runnable binding for that protocol. It adds the deployment
// axes that the protocol deliberately does not know: URL, auth, and framing.
const FakeApi = Api.http({
  name: "echo",
  kind: "language",
  protocol: FakeProtocol,
  path: "/v1/echo",
  framing: Framing.sse,
}).with({ baseURL: "https://fake.local", auth: Auth.passthrough })

// A provider is created from settings before model selection; model selectors
// accept ids only.
const FakeEcho = {
  id: ProviderID.make("fake-echo"),
  provider: () => ({
    id: ProviderID.make("fake-echo"),
    model: (id: string) => LanguageModel.make({ id, provider: "fake-echo", api: FakeApi }),
  }),
}

// 7. Run the fake provider offline. `RequestExecutor.middleware` sees every HTTP
// request before it is sent; here it answers with two SSE frames instead of
// calling the network.
const fakeExecutor = RequestExecutor.middleware((request) =>
  Effect.succeed(
    HttpClientResponse.fromWeb(
      request,
      new Response("data: hello\n\ndata: from fake-echo\n\n", { headers: { "content-type": "text/event-stream" } }),
    ),
  ),
)

const generateFake = Effect.gen(function* () {
  const response = yield* ai.generate({ model: FakeEcho.provider().model("echo-1"), prompt: "Say hello." })
  console.log("\n== fake provider ==")
  console.log("generated text:", Message.text(response.message))
})

// 8. Image generation uses the same provider and the same request/generate shape.
// `response.images[0]` is a `Media.Asset`: bytes decode lazily and are cached, and
// `Media.write` persists them through the Effect `FileSystem`.
const generateImage = Effect.gen(function* () {
  const response = yield* ai.image.generate({
    model: openai.model("gpt-image-1-mini", { api: "openai-images" }),
    prompt: "A flat black circle centered on a plain white background.",
    aspect: "1:1",
    // Exact pixel sizes and output formats are provider options.
    providerOptions: { quality: "low", outputFormat: "jpeg" },
  })

  console.log("\n== image ==")
  console.log("media type:", response.images[0].mediaType)
  console.log("bytes:", (yield* response.images[0].bytes()).byteLength)
  console.log("usage", Formatter.formatJson(response.usage, { space: 2 }))
  yield* Media.write(response.images[0], "tutorial-image.jpg").pipe(Effect.provide(NodeFileSystem.layer))
})

// Provide every modality client and the HTTP request executor once with
// `AI.fetchLayer`; `AI.layerWith(executor)` swaps the executor, as the
// fake example does. One example runs at a time so the tutorial does not spend
// tokens on every path.
const examples: Record<string, Effect.Effect<void, unknown, AI.Services>> = {
  generate: generateOnce,
  stream: streamText,
  tools: streamWithTools,
  object: generateStructuredObject,
  "dynamic-object": generateDynamicObject.pipe(
    Effect.andThen((response) => Effect.sync(() => console.log(response.object))),
  ),
  image: generateImage,
  fake: generateFake,
}

const name = process.argv[2] ?? "tools"
if (!Object.hasOwn(examples, name))
  throw new Error(`Unknown example ${name}; pick one of ${Object.keys(examples).join(", ")}`)

Effect.runPromise(examples[name].pipe(Effect.provide(name === "fake" ? AI.layerWith(fakeExecutor) : AI.fetchLayer)))
