# @opencode/ai

Schema-first APIs for text, images, video, speech, transcription, decisions, and embeddings, built with Effect.
Extraction and realtime voice are [experimental](#experimental).

`@opencode/ai` is the Promise API: plain Promises and `AsyncIterable`s, no Effect types. One managed runtime runs the
text and media methods, plus asset helpers. `ai.media.file` and `ai.media.write` load `node:fs/promises` on first use, so no
Effect `FileSystem` is needed:

```ts
import { ai, Message } from "@opencode/ai"
import { openai } from "@opencode/ai/providers"

const provider = openai({ apiKey: process.env.OPENAI_API_KEY })

const input = { model: provider.model("gpt-4o-mini"), prompt: "Say hello." }
console.log(await ai.text(input)) // just the answer's text
// ai.text throws an AIError (an Incomplete reason with finish, and partial) unless the answer is complete
const response = await ai.generate(input) // { message, usage?, finish }
console.log(Message.text(response.message), response.usage?.totalTokens, response.finish.reason)
// also Message.reasoning(response.message), Message.toolCalls(response.message)
const generated = await ai.image.generate({
  model: provider.image("gpt-image-2"),
  prompt: "A lighthouse",
})
await ai.media.write(generated.images[0], "./lighthouse.png") // also ai.media.file(path), ai.media.bytes(asset), ai.media.base64(asset), ai.media.dataUrl(asset), ai.media.chunks(asset), ai.media.materialize(asset)
for await (const event of ai.stream(ai.request(input))) {
  // StreamEvent
}
```

`ai` sends requests with `globalThis.fetch`. `AI.make` builds a client with its own `fetch` and client-wide
`middleware`; timeouts and polling intervals are milliseconds. `dispose()` (or `await using`) is only needed when the
client owns a WebSocket pool (`webSocket: true`), and is harmless otherwise; once a client is disposed, subsequent
calls fail with an `AIError` (`InvalidRequest`: `"client is disposed"`):

```ts
import { AI } from "@opencode/ai"

const client = AI.make({
  fetch: myFetch,
  middleware: async (request, next) => {
    request.headers.set("x-team", "search")
    return next(request)
  },
})
await client.text({ model: provider.model("gpt-4o-mini"), prompt: "Hello", http: { timeout: 30_000 } })
```

The Effect API lives at `@opencode/ai/effect`. Its `ai` has the same namespaces and methods, returning `Effect` or
`Stream`:

```ts
import { Effect } from "effect"
import { ai, AI, Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

const provider = openai({ apiKey: process.env.OPENAI_API_KEY })

const program = Effect.gen(function* () {
  const response = yield* ai.generate({
    model: provider.model("gpt-4o-mini"), // `{ api: "chat-completions" }` selects the Chat Completions API instead
    system: "You are concise.",
    prompt: "Say hello in one short sentence.",
    maxTokens: 40,
  })
  console.log(Message.text(response.message))
})

// Every client over `fetch`; `AI.layerWith(http)` runs them on another `HttpClient`.
await Effect.runPromise(program.pipe(Effect.provide(AI.layerFetch)))
```

Credentials belong to the provider: `openai({ apiKey })` makes one credential that every model from that provider
shares as `model.auth`, and the model's API decides how it is sent (header and prefix). Without `apiKey`, the
provider's environment variables (`OPENAI_API_KEY`) are read when each request is sent; `apiKey: false` sends none. A
request's own `apiKey` wins over the provider's. Every `apiKey` takes a string or a `Secret`, which prints as
`"<redacted>"` from `String`, `JSON.stringify` and `console.log`; `Secret.value(secret)` reads one.

Run `ai.stream(...)` instead of `generate` when you want incremental `StreamEvent`s. Both accept input or a prebuilt
`ai.request(...)`. `ai.text(...)` takes plain input only (no `tools`, never a built `TextRequest`; pass built requests
to `ai.generate`, `ai.stream`, or `ai.loop`). Input takes either `prompt`, a single user message, or `messages`, the
whole conversation, never both; `system` goes with either. The event stream is provider-neutral — same shape across OpenAI Chat, OpenAI Responses,
Anthropic Messages, Gemini, Bedrock Converse, and any OpenAI-compatible deployment.

### Tool loop

`stream` runs one model call; `loop` runs the model's tool calls and calls the model again until it stops calling
tools. Events from every step arrive on one stream, with a `tool-result` after each tool runs (an error result when
it fails). Only `loop` emits step events: each step starts with `step-start` and ends with `step-finish`, which
carries that step's reason and usage; one `finish` ends the loop, carrying the final step's reason
and the usage summed across steps. `until` is checked
after each step that has tool calls, with every step's response (`{ message, usage?, finish }`); returning `true` ends the loop without running
them. Tools are an array, sent in the order given so the provider can reuse its cached prompt prefix. Each tool has a
`name`, and two tools with the same name at the same level (including within a namespace) fail `ai.request` immediately
with `InvalidRequest`. When returning results manually via `Message.tool(...)` (which accepts one result or an
array of results), string results default to text and other values to JSON unless `resultType` is set. Tool arguments
that are not valid JSON go back to the model as an error result so it can retry. A step that hits the output token
limit ends the loop without running its tool calls, which may be cut off. `toolChoice` takes a mode (`"auto"`,
`"none"` or `"required"`) or `{ type: "tool", name: "weather" }` to force one of the request's tools; a string is
always a mode. With `tool(...)` values the name is checked at compile time, and a name that none of the request's
tools has fails before sending. A forced `toolChoice` applies to the first step only; later steps use `auto`. `tool`
takes a plain `async` `execute(input, context)`; a throw or rejection goes back to the model as an error result, and
`context.signal` aborts when the loop or `ToolRuntime.dispatch` is interrupted, which ends the loop with the abort
rather than an error result.
`input` is an Effect Schema or a [Standard Schema](https://standardschema.dev) (Zod, Valibot, ArkType, ...) that
validates and types the arguments, or a raw JSON Schema object, such as an MCP tool's, whose arguments arrive as
`unknown`. An optional `output` describes the result: an Effect Schema or Standard Schema next to a typed `input`,
which also validates it, or a JSON Schema next to a raw one. A result that doesn't match `output` is a bug in the tool,
not something the model can fix, so it fails the loop with an `AIError` instead of going back to the model. `tool` from `@opencode/ai/effect` takes the same options
with an Effect execute:

<!-- example: tools/loop#loop -->

```ts
const weather = tool({
  name: "weather",
  description: "Get the current temperature for a city.",
  input: Schema.Struct({ city: Schema.String }),
  output: Schema.Struct({ celsius: Schema.Number }),
  // A plain async function; a throw goes back to the model as an error result.
  execute: async ({ city }) => ({ celsius: city === "Paris" ? 18 : 25 }),
})

const events = ai.loop({
  model: openai().model("gpt-4.1-mini"),
  prompt: "Is it warmer in Paris or in Lisbon right now?",
  tools: [weather],
  until: ({ steps }) => steps.length >= 4,
})
for await (const event of events) {
  if (event.type === "tool-result") console.log(event.name, event.result)
  if (event.type === "step-finish") console.log("step", event.reason)
}
```

A Standard Schema must also implement [Standard JSON Schema](https://standardschema.dev/json-schema), which the tool
sends to the model; `tool` throws when it doesn't. Zod 4.2+ and ArkType 2.1.28+ schemas implement it as is; wrap a
Valibot schema with `toStandardJsonSchema` from `@valibot/to-json-schema`:

<!-- example: tools/schemas#schemas -->

```ts
// Zod 4.2+ implements Standard JSON Schema as is.
const convert = tool({
  name: "convert",
  description: "Convert an amount between currencies.",
  input: z.object({ amount: z.number(), from: z.string(), to: z.string() }),
  execute: async ({ amount }) => amount * 0.9,
})
// Valibot needs `toStandardJsonSchema`.
const rate = tool({
  name: "rate",
  description: "Get an exchange rate.",
  input: toStandardJsonSchema(v.object({ from: v.string(), to: v.string() })),
  execute: async () => 0.9,
})
// A raw JSON Schema, such as an MCP tool's: arguments arrive as `unknown`.
const holidays = tool({
  name: "holidays",
  description: "List public holidays for a country.",
  input: { type: "object", properties: { country: { type: "string" } }, required: ["country"] },
  execute: async () => ["2026-12-25"],
})

const answer = await ai
  .loop({
    model: openai().model("gpt-4.1-mini"),
    prompt: "Convert 100 USD to EUR.",
    tools: [convert, rate, holidays],
  })
  .collect()
```

The terminal `finish` carries the final assistant `message`, `usage`, and why the model stopped: `reason` (`stop`,
`length`, `tool-calls`, `content-filter`, `error` or `unknown`), an optional human-readable `detail` such as why a
content filter blocked the response, and the provider's `raw` finish reason. A provider's structured refusal (OpenAI's
`refusal` field, Anthropic's `refusal` stop reason) finishes as `content-filter` with `raw: "refusal"`, its text kept
as ordinary text; a model that just writes "I can't help with that" as its answer finishes with `stop`. To skip the events, `ai.loop(...).collect()` (or `StreamEvent.collect` in `@opencode/ai/effect`) folds a
loop into one `LoopResponse`: the final step's `message`, `steps` (one `{ message, usage?, finish }` per call),
`messages` (each step's assistant message and its tool results, ready to append to the next request), the total
`usage`, and `finish` (`{ reason, detail?, raw? }`).

<!-- example: tools/loop#loop-collect -->

```ts
const result = await ai
  .loop({ model: openai().model("gpt-4.1-mini"), prompt: "How warm is Paris?", tools: [weather] })
  .collect()
result.messages // each step's assistant message and tool results, ready to append to the next request
```

### Freeform tools

A tool with exactly one required string parameter can set `freeform`, so the model writes that parameter as raw text
instead of JSON arguments: unconstrained `text`, or text matching a `regex` or `lark` grammar.

<!-- example: tools/freeform#freeform -->

```ts
// The model writes `expression` as raw text matching the grammar instead of JSON arguments.
const calculate = tool({
  name: "calculate",
  description: "Evaluate an arithmetic expression such as 12*7.",
  input: Schema.Struct({ expression: Schema.String }),
  freeform: { type: "regex", pattern: "^[0-9+*/() -]+$" },
})
const response = await ai.generate({
  model: openai().model("gpt-5.4-mini"),
  prompt: "What is 12 times 7? Use the calculator.",
  tools: [calculate],
  toolChoice: "required",
  native: { reasoningEffort: "low" },
})
const calls = Message.toolCalls(response.message) // input is always the { expression } object
```

OpenAI Responses and Chat Completions, and every provider that reuses them, send it as a
[custom tool](https://platform.openai.com/docs/guides/function-calling#custom-tools). Other protocols send the normal
JSON tool. Only set `freeform` for models that accept custom tools in that format; nothing checks this or falls back
to JSON, so an unsupported model returns the provider's error. Calls, tool input events, results and history always
use the `{ expression }` object, and past calls replay the way the tool is declared in the current request, so the same
history works with or without `freeform`.

### Async tools

A tool with `async: true` may answer after the model moves on. On OpenAI Responses models whose
`capabilities.tools.async` is set (GPT-6 and later), it goes out with `async: true`, and a call answered with
`running: true` gets no output until its final result arrives in a later request under the same `id`:

<!-- example: tools/async-tools#async-tools -->

```ts
// GPT-6 takes async tools: a call can answer later while the model keeps working.

const model = openai().model("gpt-6-luna")

const weather = tool({
  name: "get_weather",
  description: "Look up the weather for a city. Slow: the result arrives later.",
  input: Schema.Struct({ city: Schema.String }),
  async: true,
})
const system = "Start the weather lookup, then answer the rest without waiting. Never invent the weather."
const request = (messages: ReadonlyArray<UserMessage | AssistantMessage | ToolMessage>) =>
  ai.request({ model, system, tools: [weather], messages, native: { reasoningEffort: "low" } })

const messages: Array<UserMessage | AssistantMessage | ToolMessage> = [
  Message.user("Check the weather for Paris. Meanwhile, name one museum there."),
]
const first = await ai.generate(request(messages))
const call = Message.toolCalls(first.message)[0]
// Answer that the call is still running; the model keeps working.
messages.push(
  first.message,
  Message.tool({ id: call.id, name: call.name, result: "Started.", resultType: "text", running: true }),
)
const second = await ai.generate(request(messages))

// The final result goes out later under the same call ID.
messages.push(
  second.message,
  Message.tool({ id: call.id, name: call.name, result: "22°C and clear", resultType: "text" }),
)
const answer = Message.text((await ai.generate(request(messages))).message)
```

Replayed calls keep `async: true`. `loop` runs an async tool like any other and sends its final result. Other
protocols and models send async tools as ordinary ones, and history folds each call's final result into its running
result's place, so a model switch mid-session keeps the history valid. Anthropic's async tools aren't supported yet:
Anthropic Messages folds them like any model without async tools, even when `capabilities.tools.async` is set.

### Outcomes

- `generate`, `stream` and `loop` return how the model stopped as data, in `finish`. They fail with an `AIError`
  only when the call itself failed.
- `text` and media calls return a value only for a complete answer. `text` returns the answer for `stop`,
  even when it's `""`; any other finish fails with an `Incomplete` reason, whose `finish` is the same `FinishDetails`,
  and `error.partial` is what arrived (`{ text }`, the `PartialResponse` schema, which `AIError` encodes).
- Cancelling is separate: a Promise call rejects with `signal.reason`, and an Effect call is interrupted.

<!-- example: errors/incomplete#incomplete -->

```ts
// `text` and media calls return only complete answers. Any other finish fails with an Incomplete reason
// whose `finish` says why, and `error.partial` holds what arrived.
const partial = await ai
  .text({ model: openai().model("gpt-4.1-mini"), prompt: "Write a long poem about the sea.", maxTokens: 16 })
  .catch((error) => {
    if (error instanceof AIError && error.reason._tag === "Incomplete" && error.reason.finish.reason === "length")
      return error.partial?.text
    throw error
  })
```

### Errors

Every failure is an `AIError`. `error.reason` says what went wrong as plain data: narrow on `reason._tag` to read the
fields that failure carries. Each reason's `isRetryable` says whether the same request may succeed when sent again, and
`error.isRetryable` reads it. `isRetryable(error)` and `isContextOverflow(error)` answer the same for any caught value,
`false` when it isn't an `AIError`.

<!-- example: errors/reasons#reasons -->

```ts
// Every failure is an AIError; `reason` is a tagged union with the fields that failure carries.
const describe = (error: unknown) => {
  if (!(error instanceof AIError)) throw error
  const reason = error.reason
  switch (reason._tag) {
    case "RateLimit":
      return `retry in ${reason.retryAfterMs ?? 1000}ms`
    case "InvalidRequest":
      return `rejected: ${reason.http?.status} ${reason.code}` // e.g. 404 model_not_found
    case "Authentication":
      return `bad credentials: ${error.status}` // error.status, .code and .retryAfterMs read the reason
    default:
      return reason._tag
  }
}

const unknownModel = await ai.text({ model: openai().model("gpt-does-not-exist"), prompt: "Hi" }).catch(describe)
const badKey = await ai.text({ model: openai({ apiKey: "sk-invalid" }).model("gpt-4.1-mini"), prompt: "Hi" }).catch(
  (error) => [describe(error), isRetryable(error), isContextOverflow(error)], // false for anything but an AIError too
)
```

With `@opencode/ai/effect`, `Effect.catchReason` and `Effect.catchReasons` handle reasons by tag:

<!-- example: errors/reasons.effect#reasons -->

```ts
// `Effect.catchReason` and `Effect.catchReasons` handle reasons by tag.
const unknownModel = ai.text({ model: openai().model("gpt-does-not-exist"), prompt: "Hi" }).pipe(
  Effect.catchReasons("AI.Error", {
    RateLimit: (reason) => Effect.succeed(`retry in ${reason.retryAfterMs ?? 1000}ms`),
    InvalidRequest: (reason) => Effect.succeed(`rejected: ${reason.http?.status} ${reason.code}`),
  }),
)

const badKey = ai
  .text({ model: openai({ apiKey: "sk-invalid" }).model("gpt-4.1-mini"), prompt: "Hi" })
  .pipe(
    Effect.catchTag("AI.Error", (error) =>
      Effect.succeed([`bad credentials: ${error.status}`, isRetryable(error), isContextOverflow(error)]),
    ),
  )
```

| `_tag`                  | Meaning                                                                                                                                              | Fields                                      |
| ----------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------- |
| `RateLimit`             | Throttled; send again later                                                                                                                          | `code`, `retryAfterMs`, `rateLimit`         |
| `QuotaExceeded`         | Out of credits or plan limits; waiting rarely helps                                                                                                  | `code`, `retryAfterMs`                      |
| `ContextOverflow`       | The request is longer than the model's context window                                                                                                | `code`                                      |
| `PayloadTooLarge`       | The request body is over the provider's size limit                                                                                                   | `code`                                      |
| `MediaLimit`            | The request carries more images, PDFs, audio or video than the provider allows                                                                       | `code`                                      |
| `InvalidReasoning`      | The provider rejected reasoning state sent back to it, such as a thinking signature                                                                  | `code`                                      |
| `InvalidRequest`        | The request was rejected as sent (unknown model, bad parameter, duplicate tool name, out-of-bounds media option, or calling a disposed client)       | `code`, `parameter`                         |
| `Authentication`        | Missing, invalid or unauthorized credentials                                                                                                         | `code`                                      |
| `ContentFilter`         | Blocked by the provider's content policy                                                                                                             | `code`                                      |
| `Provider`              | The provider failed: a server error or overload (`problem: "internal"`), a stream that ended early (`"incomplete-stream"`) or an `"unknown"` failure | `code`, `problem`, `retryAfterMs`           |
| `InvalidOutput`         | The provider's output doesn't decode; sending again won't help                                                                                       | `code`, `route`                             |
| `Timeout`               | A deadline elapsed: the `headers`, `chunk` or `total` HTTP limit, or a job's `poll` deadline                                                         | `scope`, `timeoutMs`, `operation`           |
| `Network`               | The connection failed                                                                                                                                | `code`, such as `"ECONNRESET"`, `operation` |
| `Unsupported`           | The model's route does not implement the operation; detected before any request                                                                      | `operation`                                 |
| `ProviderConfiguration` | Provider settings are missing or conflict; thrown when the model is made                                                                             | `provider`                                  |
| `Incomplete`            | `text` or a media call got no complete answer                                                                                                        | `finish`                                    |
| `JobIncomplete`         | `result` read a queued job that is still running, or was cancelled or expired                                                                        | `state`, `jobId`                            |

`RateLimit`, `Provider`, `Timeout` (except a job's `poll` deadline) and `Network` failures that didn't deliver a write
are retryable; a failed response's `x-should-retry` header overrides that. Every reason keeps the raw response `body`
and `http` (URL, status and headers) when there was one. `error.status`, `error.code` and `error.retryAfterMs` read
`reason.http?.status`, `reason.code` and `reason.retryAfterMs` without narrowing, and `error.message` is the provider's
or transport's message. The reason classes are on `AIError` (`new AIError.ContentFilter({ message })`) for
constructing failures of your own.
Today `InvalidReasoning` covers one message, Anthropic's ``Invalid `signature` in `thinking` block``.

### Raw provider events

Set `includeRaw: true` on a request to also receive every provider frame as `{ type: "raw", data }`, in order and
before the events parsed from that frame. `data` is the parsed JSON frame, so frames this package doesn't handle yet
are visible too. Raw events are off by default, and `generate` ignores them. `RawEvent` is the event's type. Act on a
frame with a stream map:

<!-- example: basics/raw-events.effect#raw-events -->

```ts
export const program = ai.stream({ model: openai().model("gpt-4.1-mini"), prompt: "Say hi.", includeRaw: true }).pipe(
  Stream.filter((event) => event.type === "raw"),
  Stream.runCount,
)
```

### Google Interactions

`google({ apiKey }).model(modelID, { api: "interactions" })` selects the Interactions API; `.model(modelID)` still selects
GenerateContent. The package entrypoint is `@opencode/ai/providers/google/interactions`.

For Vertex AI, use `googleVertex({ project, location: "global" }).model(modelID, { api: "interactions" })` or
`@opencode/ai/providers/google-vertex/interactions`. It uses Application Default Credentials by default, accepts
an explicit `accessToken`, and supports Express mode with `apiKey`. Vertex metadata and raw usage
live under `native.vertex`. The default is still full-history replay with `store: false`.

```ts
import { ai } from "@opencode/ai"
import { google } from "@opencode/ai/providers"

const model = google({ apiKey }).model("gemini-3.8-flash", { api: "interactions" })
const response = await ai.generate({
  model,
  prompt: "Say hello.",
  native: { thinkingLevel: "low", thinkingSummaries: "auto", store: true },
})
```

Interactions supports text output, streamed function calls, native tool results, thought signatures, and multimodal
input. Full-history replay is the default (`store: false`); implicit caching works without retained interactions.
For server-side continuation, set `store: true` on the predecessor, read `interactionId` from the final event's
`native.google`, and pass `previousInteractionId` on the next request with **only new messages**. Repeat
the system instructions and tool declarations on each request. Set `store: true` on each response you intend to
continue from. The package does not automatically select or persist continuation IDs.

Raw usage is preserved in `usage.native.google`. `inputTokens` follows Google's top-level accounting;
`contextTokens` uses its full `raw_prompt_token` count when supplied. These can differ substantially with server-side
continuation. Explicit caches and hosted tools are not supported by the language Interactions protocol. For Interactions-based image and video generation, use `interactions-images` and `google-interactions-video`.

A provider also builds a model for each other kind it serves: `provider.image(id)`, `video`, `speech`,
`transcription`, `decision` and `embedding`, each on that kind's first API, with `{ api }` naming another when it has
several. A provider without a kind has no accessor for it (`anthropic().video` is a type error), and `provider.model`
is the language accessor, so a provider with no language API has none. `ai.image.generate` resolves the provider's image route from the
model and returns `Media.Asset`s with lazily decoded bytes:

```ts
import { NodeFileSystem } from "@effect/platform-node"
import { ai } from "@opencode/ai/effect"

const image = Effect.gen(function* () {
  const response = yield* ai.image.generate({
    model: provider.image("gpt-image-2"),
    prompt: "A robot tending a rooftop garden",
    aspect: "1:1",
    resolution: "1K",
    native: { quality: "high" }, // typed per image model
  })
  yield* ai.media.write(response.images[0], "./garden.png")
})

// `ai.media.file` / `ai.media.write` use the Effect `FileSystem` service; provide your platform's layer.
await Effect.runPromise(image.pipe(Effect.provide(AI.layerFetch), Effect.provide(NodeFileSystem.layer)))
```

Advanced: `AI.layer` requires Effect's standard `HttpClient.HttpClient`; `AI.layerWith(http)` provides `AI` over
`http` and keeps the client in its output. Compose your own with `Layer.provideMerge`, not `Layer.provide`:
`ai.media.bytes`, `ai.media.write`, Realtime, and Gemini's `media` output parts need the client too, and hiding it fails
type-checking with `HttpClient` left in the requirements. A client that presents client certificates reads the
request's `http.tls` from `AI.CurrentTls`.

To share a policy such as logging across every client, wrap the clients once with `AI.layerMiddleware`:

<!-- example: http/middleware.effect#client -->

```ts
// Client-wide middleware is a layer over the one that sends: `AI.layerFetch` by default.
export const layer = <E, R>(base: Layer.Layer<AI.Services, E, R>) =>
  AI.layerMiddleware((request, next) => next(HttpClientRequest.setHeader(request, "x-team", "search")), base)
```

To hook only some calls, such as adding a per-user header, scope middleware to them. It runs on every provider request
they make, whatever the modality: submits, polls, results and cancels. `AI.layerMiddleware` wraps it.

<!-- example: http/middleware.effect#per-call -->

```ts
// `AI.withMiddleware` hooks every request one Effect or Stream makes.
export const program = Effect.gen(function* () {
  const statuses: Array<number> = []
  const answer = yield* ai
    .text({ model, prompt: "Say ok." })
    .pipe(
      AI.withMiddleware((request, next) =>
        next(request).pipe(Effect.tap((response) => Effect.sync(() => statuses.push(response.status)))),
      ),
    )
  return { answer, statuses }
})
```

The Promise API takes the same hook with standard fetch types as client-wide `middleware` on `AI.make` or per-call
`middleware` on any call's options; a handle the call returns keeps it. Response bodies stream through unread, and
`request.signal` aborts when the call does.

<!-- example: http/middleware#client -->
```ts
// `fetch` sends every request and download; client-wide `middleware` runs on each one with web Request/Response.
const ai = AI.make({
  fetch,
  middleware: async (request, next) => {
    request.headers.set("x-team", "search")
    return next(request)
  },
})
```

<!-- example: http/middleware#per-call -->

```ts
// Per-call middleware runs inside the client's, on every request the call makes.
const statuses: Array<number> = []
const answer = await ai.text(
  { model, prompt: "Say ok." },
  {
    middleware: async (request, next) => {
      const response = await next(request)
      statuses.push(response.status)
      return response
    },
  },
)
```

Downloading a `url` asset never uses the caller's scoped middleware, so hooks that add credentials can't reach another
host such as a CDN or a presigned storage URL. A result URL on the provider's own origin carries the middleware of the
call that returned it (`asset.middleware`), so it downloads the same way later. Set `middleware` yourself with
`Media.url(url, { middleware })`: an `HttpMiddleware` from `@opencode/ai` (fetch-typed) or `@opencode/ai/effect` (Effect-typed).

```ts
import { ai, Media } from "@opencode/ai"

const asset = Media.url("https://files.example.com/report.pdf", {
  middleware: (request, next) => {
    request.headers.set("authorization", `Bearer ${token}`)
    return next(request)
  },
})
await ai.media.write(asset, "./report.pdf") // also ai.media.bytes(asset), ai.media.base64(asset), ai.media.dataUrl(asset), ai.media.chunks(asset), ai.media.materialize(asset)
```

## OpenCode

`opencode()` is OpenCode's pay-as-you-go API, authenticated with `OPENCODE_API_KEY`. A [bundled](#bundled-models) model
uses the API models.dev recommends for it; any other model defaults to Chat Completions. Name another API with `{ api }`.
Each API reaches its own OpenCode endpoint with the auth header it expects.

```ts
import { opencode } from "@opencode/ai/providers"

const provider = opencode({ apiKey: process.env.OPENCODE_API_KEY })

provider.model("kimi-k3") // chat-completions
provider.model("claude-opus-5-5") // messages, from its bundled entry
provider.model("claude-opus-4-7", { api: "messages" })
provider.model("gpt-5.5", { api: "responses" })
provider.model("gemini-3.5-flash", { api: "generate-content" }) // or "interactions"
provider.image("gpt-image-2", { api: "openai-images" }) // or "google-images", "interactions-images", "xai-images", "openrouter-images", "minimax-openai-images"
provider.video("grok-imagine-video-1.5", { api: "xai-video" }) // or "google-interactions-video", "minimax-video", "seedance-video", "meta-video", "openrouter-video"
provider.embedding("bge-m3")
provider.transcription("gpt-transcribe")
provider.decision("jev-1.14") // or { api: "openai-decisions" }
```

| API                                                                                                            | Endpoint                                          |
| -------------------------------------------------------------------------------------------------------------- | ------------------------------------------------- |
| `chat-completions`, `responses`, `mistral-chat`                                                                | `https://opencode.ai/inference/openai/v1`         |
| `openai-images`, `openai-embeddings`, `openai-transcription`, `openai-decisions`                               | `https://opencode.ai/inference/openai/v1`         |
| `messages`                                                                                                     | `https://opencode.ai/inference/anthropic/v1`      |
| `generate-content`, `interactions`, `google-images`, `interactions-images`, `google-interactions-video`        | `https://opencode.ai/inference/google/v1beta`     |
| `xai-images`, `xai-video`                                                                                      | `https://opencode.ai/inference/xai/v1`            |
| `openrouter-images`, `openrouter-video`                                                                        | `https://opencode.ai/inference/openrouter/api/v1` |
| `minimax-openai-images`                                                                                        | `https://opencode.ai/inference/minimax/v1`        |
| `minimax-video`                                                                                                | `https://opencode.ai/inference/minimax`           |
| `seedance-video`                                                                                               | `https://opencode.ai/inference/byteplus/api/v3`   |
| `meta-video`                                                                                                   | `https://opencode.ai/inference/meta/v1`           |
| `system-one`                                                                                                   | `https://opencode.ai/inference/systemone/v1`      |

Each model's [models.dev](https://models.dev) entry lists the APIs it serves.

## Venice AI

`venice()` provides native Chat Completions with streaming tools and reasoning. `venice().model(id)` selects
Chat Completions, and `venice().model(id, { api: "responses" })` selects its Responses API; credentials default to `VENICE_API_KEY`.

```ts
import { ai, Message } from "@opencode/ai/effect"
import { venice } from "@opencode/ai/providers"
import { Effect } from "effect"

const program = Effect.gen(function* () {
  const response = yield* ai.generate({
    model: venice({ apiKey: process.env.VENICE_API_KEY }).model("qwen3-6-27b", { api: "chat-completions" }),
    prompt: "Explain this design.",
    native: {
      reasoningEffort: "high",
      veniceParameters: { includeVeniceSystemPrompt: false },
    },
  })
  console.log(Message.text(response.message))
})
```

Effort lowers to `reasoning.effort`; `reasoning.enabled` and `reasoning.summary` are also available.
Supported effort levels and toggles depend on the selected model. Omitted controls preserve its defaults.
Venice's added system prompt is disabled by default, matching the previous OpenCode Venice SDK behavior.

Replay complete assistant messages to retain signed/encrypted reasoning and Gemini thought
signatures, including per-tool signatures. Venice's encrypted scalar trailers are excluded from visible
reasoning but retained in provider metadata for replay. Cache affinity uses `affinity`, and cache-write
usage reads Venice's `cache_creation_input_tokens` field.

The native package entrypoints are `@opencode/ai/providers/venice` and `@opencode/ai/providers/venice/responses`.
Image generation, embeddings, and client-side E2EE are not implemented by this provider.

## Decisions

Decision models answer typed questions about an input: a yes/no `predicate` (a probability), a `choice` from listed
values, or a `score` on ordered levels, each with the probability of every option.

<!-- example: media/decisions.effect#decisions -->

```ts
import { NodeFileSystem } from "@effect/platform-node"
import { Effect } from "effect"
import { fileURLToPath } from "node:url"
import { ai } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

const program = Effect.gen(function* () {
  const photo = yield* ai.media.file(fileURLToPath(new URL("../assets/photo.jpg", import.meta.url)))
  return yield* ai.decide({
    model: openai().decision("gpt-6-luna"),
    input: [
      { type: "text", text: "I was charged twice for this order. Please refund the duplicate payment." },
      { type: "media", media: photo },
    ],
    questions: [
      { name: "refund", type: "predicate", instructions: "Is the customer asking for a refund?" },
      {
        name: "department",
        type: "choice",
        instructions: "Which team should handle this?",
        choices: [{ value: "billing", description: "Payments and refunds" }, { value: "technical" }],
      },
      {
        name: "urgency",
        type: "score",
        instructions: "How urgent is this?",
        levels: [{ label: "Can wait" }, { label: "Needs prompt attention" }, { label: "Blocking revenue" }],
      },
    ],
  })
}).pipe(Effect.provide(NodeFileSystem.layer))
```

`input` is a JSON object or an ordered list of `text`, `json` and `media` parts. Answers come back in question order.
A `predicate` can say what counts as true and as false with `criteria: { true, false }`; hosts without a criteria field
read them appended to the instructions.
A question the host declines is `{ name, type: "error", reason, raw?, message? }`, with `reason` `"refusal"`, or
`"unknown"` with the host's own reason in `raw`; the other answers still come back.
`response.usage` has `inputTokens`, `outputTokens`, `totalTokens` and the host's reported `cost` when it sends one;
the host's raw usage stays in `native`.
Media goes wherever the host reads it, and a kind the host has no place for fails the call. Host-specific fields go in
`native`, typed by the selected model (OpenAI `promptCacheKey` and `safetyIdentifier`, OpenRouter
`provider` routing, Baseten `max_len`).

```ts
import {
  baseten,
  cloudflareAIGateway,
  cloudflareWorkersAI,
  digitalocean,
  opencode,
  openrouter,
  typesafeAI,
  vercelAIGateway,
} from "@opencode/ai/providers"

typesafeAI().decision("jev-latest")
opencode().decision("jev-1.13")
openrouter().decision("typesafe/jev-1.13")
vercelAIGateway().decision("typesafe-ai/jev")
baseten().decision("decision-models/baseten-elephant-9b-latest")
digitalocean().decision("typesafe-jev-1.13.0")
cloudflareWorkersAI({ accountId }).decision("@cf/cloudflare/clef")
cloudflareAIGateway({ accountId }).decision("typesafe/jev")
```

OpenAI, Azure OpenAI and Vercel AI Gateway use OpenAI's `/v1/decisions` API. On Azure, pass the deployment name to
`azure({ resourceName }).decision(deploymentName)`. Google and Vertex AI use `google-decisions`, for example
`googleVertex({ project, location: "global" }).decision("gemini-decision-2")`.
TypeSafe, OpenCode, OpenRouter, Baseten, DigitalOcean and `openaiCompatible({ baseURL })` use System One (`/systemone`),
and Cloudflare sends the System One body through `/ai/run`.

## Embeddings

Embedding models turn each value into a vector, returned in value order.

<!-- example: media/embeddings#embeddings -->

```ts
import { openai } from "@opencode/ai/providers"

// `ai` is the default client from "@opencode/ai", or one from `AI.make()`.
const response = await ai.embed({
  model: openai().embedding("text-embedding-3-small"),
  values: ["I was charged twice.", "How do I reset my password?"],
  dimensions: 256,
  inputType: "document", // ignored by hosts without such a field, like OpenAI
})
const [charge, password] = response.embeddings // one vector per value, in order
```

A string value is text; media values are an `Asset` (or bytes or a URL) for hosts that embed images or documents.
`values` must be non-empty, and `dimensions` (a positive integer) asks models that can shorten their vectors for that length; out-of-bounds values fail with `InvalidRequest` before sending. `inputType` says whether the values are
search queries or stored documents; hosts with no such field (OpenAI's `/embeddings` API) ignore it, and host-specific
task types go in `native` (NVIDIA's `input_type: "passage"`). `response.usage.inputTokens` is the host's
token count, and its raw usage stays in `native`. Media values fail the call on hosts that only embed text.

```ts
import {
  alibaba,
  azure,
  cohere,
  deepinfra,
  digitalocean,
  fireworks,
  openaiCompatible,
  openrouter,
  vercelAIGateway,
} from "@opencode/ai/providers"

openrouter().embedding("openai/text-embedding-3-small")
vercelAIGateway().embedding("openai/text-embedding-3-small")
cohere().embedding("embed-v4.0")
deepinfra().embedding("BAAI/bge-m3")
fireworks().embedding("nomic-ai/nomic-embed-text-v1.5")
digitalocean().embedding("bge-m3")
alibaba({ region: "ap-southeast-1" }).embedding("text-embedding-v4")
azure({ resourceName }).embedding("text-embedding-3-small")
openaiCompatible({ provider: "nvidia", baseURL: "https://integrate.api.nvidia.com/v1" }).embedding(
  "nvidia/nemotron-3.5-embed-1b",
)
```

Every host here uses OpenAI's `/embeddings` API; Cohere through its compatibility API
(`https://api.cohere.ai/compatibility/v1`). Package entry points are `@opencode/ai/providers/<provider>/embeddings`.

Google embeds through `embedContent`, which also takes images, audio, video and PDFs on `gemini-embedding-2`. Each
value is its own content and gets its own vector (several parts in one content would be averaged into one). `dimensions`
is `outputDimensionality`, `inputType` becomes `taskType` `RETRIEVAL_QUERY` or `RETRIEVAL_DOCUMENT`, and `taskType` or
`title` in `native` replace or add to it. `gemini-embedding-2` ignores task types; Google recommends writing the
task into the text instead (`task: search result | query: …`, `title: none | text: …`).

```ts
import { google, googleVertex } from "@opencode/ai/providers"

const response = await ai.embed({
  model: google().embedding("gemini-embedding-2"),
  values: [await ai.media.file("./receipt.png"), "A receipt for two coffees."],
  dimensions: 768,
})

googleVertex({ project, location: "global" }).embedding("gemini-embedding-2", { api: "google-vertex-embed-content" })
```

`googleVertex().embedding(id)` uses the text-only `:predict` API (`gemini-embedding-001`, `text-embedding-005`,
`text-multilingual-embedding-002`), which also works with Express Mode keys; `gemini-embedding-2*` needs
`embedContent`, selected with `{ api: "google-vertex-embed-content" }`. On `:predict`, `inputType` and the `taskType` and
`title` options go on each instance (`task_type`, `title`), and `dimensions`, `autoTruncate` and other options go under
`parameters`.

```ts
import { googleVertex } from "@opencode/ai/providers"

googleVertex({ apiKey }).embedding("text-embedding-005")
googleVertex({ apiKey }).embedding("gemini-embedding-001")
```

The Gemini API sends up to 100 values per `batchEmbedContents` request, and Vertex `:predict` up to 250 per request
(one for `gemini-embedding-001`, as Google documents). Vertex `embedContent` takes one value per request, so a call
sends one request per value, four at a time, and needs project credentials: Vertex Express Mode API keys can't call
`embedContent`. `gemini-embedding-2` runs in the `global`, `us` and `eu` Vertex locations. When a call
is split into several requests, the vectors stay in value order, `usage` is their sum, and each request's
metadata is listed in order under `native.<provider>.responses`. The package entry points are
`@opencode/ai/providers/google/embeddings` and `@opencode/ai/providers/google-vertex/embeddings`.

## Alibaba Cloud Model Studio

`alibaba()` provides standard Model Studio inference. Configure a region explicitly, then select
Chat Completions (`provider.model(id)`), Anthropic-compatible Messages (`provider.model(id, { api: "messages" })`),
or OpenAI-compatible Responses (`provider.model(id, { api: "responses" })`). These routes use HTTP/SSE.

```ts
import { ai } from "@opencode/ai/effect"
import { alibaba } from "@opencode/ai/providers"

const provider = alibaba({
  region: "ap-southeast-1", // Singapore
  apiKey: process.env.DASHSCOPE_API_KEY,
  // workspaceID: "llm-your-workspace", // use a workspace-dedicated endpoint
})

const request = ai.request({
  model: provider.model("qwen3.8-max"),
  prompt: "Explain this design.",
  native: { reasoningEffort: "medium" },
})
```

### Regions and credentials

| Region              | `region`         | Shared host when `workspaceID` is omitted |
| ------------------- | ---------------- | ----------------------------------------- |
| Singapore           | `ap-southeast-1` | `dashscope-intl.aliyuncs.com`             |
| China (Beijing)     | `cn-beijing`     | `dashscope.aliyuncs.com`                  |
| China (Hong Kong)   | `cn-hongkong`    | `cn-hongkong.dashscope.aliyuncs.com`      |
| US (Virginia)       | `us-east-1`      | `dashscope-us.aliyuncs.com`               |
| Germany (Frankfurt) | `eu-central-1`   | Supply `workspaceID` or `baseURL`         |
| Japan (Tokyo)       | `ap-northeast-1` | Supply `workspaceID` or `baseURL`         |

With `workspaceID`, the host is `{workspaceID}.{region}.maas.aliyuncs.com`. A complete `baseURL`
overrides regional setup, including the API prefix: `/compatible-mode/v1` for Chat/Responses,
or `/apps/anthropic/v1` for Messages. The selector appends its operation path.

Keys and model availability are region-specific. Auth resolves from explicit `auth` or `apiKey`,
then `DASHSCOPE_API_KEY`, then `ALIBABA_API_KEY`.

The access region and inference scope differ: Virginia's `-us` model IDs request US-only inference;
some regions select scope through their workspace. Model IDs pass through unchanged.
Alibaba's [regional guide](https://www.alibabacloud.com/help/en/model-studio/regions) and
[base URL table](https://www.alibabacloud.com/help/en/model-studio/base-url) disagree about Virginia's
shared host; the entry above follows the base URL table. Dedicated hosts can be copied from the console.

### Native options

- **Chat:** `reasoningEffort` → `reasoning_effort`, `enableThinking` → `enable_thinking`,
  `thinkingBudget` → `thinking_budget`, and `preserveThinking` → `preserve_thinking`.
  Replay complete assistant messages to retain `reasoning_content` separately from answer text.
  Qwen 3.8 defaults to preserving thinking; older models have different defaults.
  Additional options include `toolStream`, `parallelToolCalls`, `repetitionPenalty`, `responseFormat`,
  `enableSearch`, and native `searchOptions`. `topK` lowers to `top_k`.
  `clearThinking` is a hosted GLM control, and `thinking.type` is available for hosted MiniMax models.
- **Messages:** `effort` → `output_config.effort`. `thinking.type` accepts enabled/disabled with an
  optional `budgetTokens` (or native `budget_tokens`). `outputConfig.format` accepts a JSON schema.
  Model Studio's empty thinking signatures are accepted; supplied signatures are replayed unchanged.
- **Responses:** `reasoningEffort` → `reasoning.effort`, plus `enableThinking`, `store`,
  `previousResponseId`, and `conversation`. Omitted `store` retains the API's default (`true`);
  set it to `false` for client-managed history. `previousResponseId` requires a stored response.
  Hosted tools are `webSearch()`, `webExtractor()`, and `codeInterpreter()` from `@opencode/ai/providers/alibaba`.
  Web extraction is used together with web search. Hosted calls/results carry `providerExecuted: true`.

Omitted options preserve provider defaults. Effort values pass through unchanged and accept future
strings. Qwen 3.8 Chat rejects requests combining a thinking budget with effort.

Package entrypoints are `@opencode/ai/providers/alibaba`, `alibaba/chat`, `alibaba/messages`,
`alibaba/responses`, `alibaba/images`, and `alibaba/embeddings`. Live recordings cover all three APIs in Singapore; regional URL construction
is unit-tested for all six regions.

### Images

`alibaba().image(id)` uses the native multimodal generation API (`/api/v1/services/aigc/multimodal-generation/generation`)
for Qwen-Image (`qwen-image-2.0`, `qwen-image-2.0-pro`) and Wan (`wan2.7-image`, `wan2.7-image-pro`). `aspect` and
`resolution` lower to a `W*H` size, `native.size` sets it exactly, and `images` are sent as URLs or data URLs
for editing. Native `parameters` include `size`, `seed`, `negativePrompt`, `promptExtend`, `watermark`, `thinkingMode`,
and `enableSequential`; raw keys such as `bbox_list` pass through. Results are URLs that Model Studio keeps for 24
hours. A complete `baseURL` for images includes `/api/v1`.

## Z.AI

`ZAI` uses the standard API. Chat Completions is the default language-model API;
`zai().image(id)` provides image generation.

```ts
import { ai } from "@opencode/ai/effect"
import { zai, zaiCodingPlan } from "@opencode/ai/providers"

const provider = zai({ apiKey: process.env.ZAI_API_KEY })
const request = ai.request({
  model: provider.model("glm-5.3"), // also provider.model("glm-5.3", { api: "chat-completions" })
  prompt: "Explain this design.",
  native: {
    reasoningEffort: "high",
    thinking: { type: "enabled", clear_thinking: false },
  },
})

const coding = zaiCodingPlan({ apiKey: process.env.ZAI_API_KEY })
const messages = ai.request({
  model: coding.model("glm-5.3", { api: "messages" }),
  prompt: "Explain this design.",
  native: { effort: "high" },
})
```

The products have distinct provider identities and endpoints:

| Provider                              | Selector                           | Default base URL                      |
| ------------------------------------- | ---------------------------------- | ------------------------------------- |
| `zai()` (`zai`)                       | `.model(id)`, `.image(id)`         | `https://api.z.ai/api/paas/v4`        |
| `zaiCodingPlan()` (`zai-coding-plan`) | `.model(id)` (`chat-completions`)  | `https://api.z.ai/api/coding/paas/v4` |
| `zaiCodingPlan()`                     | `.model(id, { api: "messages" })`  | `https://api.z.ai/api/anthropic/v1`   |
| `zaiCodingPlan()`                     | `.model(id, { api: "responses" })` | `https://api.z.ai/api/v1`             |

Both read `ZAI_API_KEY` when `apiKey` is omitted and support an explicit `auth` override.
Coding Plan requires an active subscription. `baseURL` overrides the selected API's
complete base, including its version prefix. Language-model routes use HTTP/SSE.

Options retain the selected API's native semantics:

- Chat `reasoningEffort` lowers to `reasoning_effort`; Responses lowers it to `reasoning.effort`.
  Messages `effort` lowers to `output_config.effort`. Omission preserves provider defaults.
- Chat `thinking` passes `type` and `clear_thinking` through unchanged. Set
  `clear_thinking: false` and replay complete assistant messages to preserve reasoning
  across user messages and tool loops. The standard API defaults to clearing historical thinking;
  Coding Plan documents preservation by default.
- Messages accepts `thinking: { type: "enabled" | "adaptive" | "disabled" }` without requiring
  an Anthropic token budget. Coding Plan documents a disabled toggle as low-effort thinking
  for GLM-5.3, with explicit effort taking precedence.
- Chat also offers `toolStream`, `doSample`, `responseFormat`, `requestID`, and `userID`.
  Tool-argument streaming is enabled when tools are present on GLM-4.6/4.7/5.x;
  `toolStream: false` explicitly disables it. Older model families omit the opt-in.
- Effort and thinking values remain forward-compatible strings. Their meaning is model-specific:
  GLM-5.3 accepts `low`, `high`, and `max` effort and rejects disabled thinking with HTTP 400;
  the direct GLM-5.2 recordings returned reasoning even with `none` and `minimal` effort,
  whereas explicit `thinking.type: "disabled"` disabled it on GLM-5.2 and GLM-4.7.

Standard API recordings cover GLM-5.3 efforts and a full preserved-reasoning tool loop with
a subsequent user follow-up, GLM-5.2 efforts, older-model thinking toggles, GLM-4.5 tool calls,
GLM-5.3-Flash image input, and JSON output. Coding Plan has unit coverage for routing,
request options, and reasoning replay; successful live recordings are pending.

Package entrypoints are `@opencode/ai/providers/zai`, `zai/chat`, `zai/images`, `zai-coding-plan`,
`zai-coding-plan/chat`, `zai-coding-plan/messages`, and `zai-coding-plan/responses`.

## Moonshot

Moonshot defaults to Chat Completions, with Messages and Responses selectors for Kimi K3:

```ts
import { ai } from "@opencode/ai/effect"
import { moonshot } from "@opencode/ai/providers"

const provider = moonshot({ apiKey: process.env.MOONSHOT_API_KEY })

const request = ai.request({
  model: provider.model("kimi-k3"), // also provider.model("kimi-k3", { api: "chat-completions" })
  prompt: "Explain the tradeoffs in this design.",
  native: { reasoningEffort: "high" },
})

const messages = ai.request({
  model: provider.model("kimi-k3", { api: "messages" }),
  prompt: "Explain the tradeoffs in this design.",
  native: { effort: "high" },
})

const responses = ai.request({
  model: provider.model("kimi-k3", { api: "responses" }),
  prompt: "Explain the tradeoffs in this design.",
  native: { reasoningEffort: "high" },
})
```

When `apiKey` is omitted, authentication reads `MOONSHOT_API_KEY`, then `MOONSHOTAI_API_KEY`.
Chat and Responses use `https://api.moonshot.ai/v1`; Messages uses
`https://api.moonshot.ai/anthropic/v1`. `baseURL` overrides the selected API's complete base,
including the version prefix, for regional endpoints or gateways. Each endpoint requires its own valid credentials.
All three routes use HTTP/SSE.

Reasoning options stay native to the selected API and model:

| Model/API                   | Provider options                                                                        |
| --------------------------- | --------------------------------------------------------------------------------------- |
| K3 Chat / Responses         | `reasoningEffort: "low" \| "high" \| "max"`; default is `max`                           |
| K3 Messages                 | `effort: "low" \| "high" \| "max"`; default is `max`                                    |
| K2.6 Chat                   | `thinking: { type: "enabled" \| "disabled", keep?: "all" \| null }`; default is enabled |
| K2.7 Code / high-speed Chat | Omit `thinking` to use always-on, preserved reasoning                                   |

Omitting options preserves the model's defaults. K3 uses effort rather than the K2.x `thinking`
parameter. Known effort values have autocomplete while future strings remain accepted.
For K2.6, `thinking.keep: "all"` enables preservation of reasoning across user messages.
K3 and both K2.7 Code variants always preserve reasoning. Continue with the returned
assistant message and matching tool results so reasoning content and any Messages signatures are retained.
Leave sampling options such as `temperature` unset to use these models' fixed defaults.

The recorded suite covers all three K3 APIs, default and explicit efforts, K2.6 thinking modes,
both K2.7 Code variants, generated tool loops with a subsequent user follow-up, required/disabled
tool choice, image-byte input, and native structured output through `http.body` overlays.
K3 Chat and Messages accept required and disabled tool choice. Responses supports automatic tool
choice only; explicit `required` and `none` produce a provider `InvalidRequest` error, also covered by recordings.
The provider targets the Moonshot Open Platform; Kimi Code is a separate product and endpoint.

Package entrypoints are `@opencode/ai/providers/moonshot`, `moonshot/chat`, `moonshot/messages`,
and `moonshot/responses`; each exports `model(modelID, settings)`.

## MiniMax

MiniMax defaults to its Messages API and reads `MINIMAX_API_KEY` when `apiKey` is omitted:

```ts
import { Effect } from "effect"
import { ai, AI, Message } from "@opencode/ai/effect"
import { minimax } from "@opencode/ai/providers"

const provider = minimax({ apiKey: process.env.MINIMAX_API_KEY })
const request = ai.request({
  model: provider.model("MiniMax-M3"), // also provider.model("MiniMax-M3", { api: "messages" })
  prompt: "What is 173 multiplied by 219?",
  native: { thinking: { type: "adaptive" } },
  maxTokens: 1536,
})

const response = await Effect.runPromise(ai.generate(request).pipe(Effect.provide(AI.layerFetch)))
console.log(Message.text(response.message))
```

Select `minimax().model("MiniMax-M3", { api: "chat-completions" })` or `minimax().model("MiniMax-M3", { api: "responses" })` for MiniMax's native Chat Completions
and Responses APIs. The matching package entrypoints are `@opencode/ai/providers/minimax/messages`,
`@opencode/ai/providers/minimax/chat`, and `@opencode/ai/providers/minimax/responses`.

- **Messages:** M3 thinking defaults off. Set `thinking: { type: "adaptive" }` to enable it or
  `thinking: { type: "disabled" }` to disable it.
- **Chat:** M3 thinking defaults on and uses the same `thinking` control. The provider enables `reasoning_split`
  by default so reasoning is separate from answer text; `reasoningSplit: false` selects native `<think>`-tagged text.
- **Responses:** M3 reasoning defaults off. `reasoningEffort: "none"` disables it; `"minimal"`, `"low"`,
  `"medium"`, and `"high"` enable reasoning without changing its depth.

M2.x models always think, even when a disabling option is supplied. For tool continuations, retain the complete
assistant message in history before adding `Message.tool(...)` results; this preserves reasoning and any signatures.

The default API bases are `https://api.minimax.io/anthropic/v1` for Messages and `https://api.minimax.io/v1` for
Chat, Responses and Images. `minimax({ baseURL })` replaces every API's base, including its version prefix;
use `https://api.minimax.cn/v1` for the mainland China platform. `minimax().image("image-01")` (also
`@opencode/ai/providers/minimax/images`) generates images; see [MiniMax images](#minimax-images).

## Meta

Use Meta's direct [Model API](https://dev.meta.ai/docs/overview) with `META_API_KEY`:

```ts
import { meta } from "@opencode/ai/providers"

const provider = meta() // or meta({ apiKey })
const request = ai.request({
  model: provider.model("muse-spark-1.3", { api: "responses" }), // provider.model(...) also selects Responses
  prompt: "What is 173 multiplied by 219? Reply with the integer.",
  native: { reasoningEffort: "low" },
  maxTokens: 1024,
})
```

`meta().model("muse-spark-1.3", { api: "chat-completions" })` selects Chat Completions; `meta().model("muse-spark-1.3", { api: "messages" })` selects
the Anthropic-compatible Messages API. All use `https://api.meta.ai/v1`. The package entrypoints
`@opencode/ai/providers/meta/responses`, `meta/chat`, and `meta/messages` expose `model(modelID, settings)`.

[Muse Spark](https://dev.meta.ai/docs/models) supports `minimal`, `low`, `medium`, `high`, and
`xhigh` reasoning effort; standard-tier 1.3 also supports `max`. Omitting effort uses the model's
default. Muse Spark always reasons and rejects `none`. The output-token budget includes private reasoning.

Responses defaults to `store: false` and `include: ["reasoning.encrypted_content"]`. Preserve
the assistant message along with matching `Message.tool(...)` results in subsequent requests to replay
reasoning through tool loops. Optional `reasoningSummary: "auto"` requests a readable summary.
For server-managed history, override `store: true, include: []` and send the response ID through
`http: { body: { previous_response_id: responseID } }` with only the new input.
Chat Completions redacts private reasoning and cannot carry it between calls.
Responses and Chat support only `toolChoice: "auto"` (the default). Messages also accepts `"none"`;
its documented forced `"any"` choice currently returns HTTP 400. Messages defaults to adaptive thinking
with `display: "omitted"`, preserving encrypted `redacted_thinking` in the assistant message. Use
`native: { effort: "low" }` for depth or `thinking: { type: "enabled", budgetTokens: 1024 }`
for budget compatibility (with `maxTokens > 1024`).

Add `tools: [webSearch()]` (from `@opencode/ai/providers/meta`) to a Spark Responses or Messages request for hosted web search.
Responses exposes hosted results and URL citations in text-part `native.meta.annotations`.
To include search result lists, set `include: ["reasoning.encrypted_content", "web_search_call.results"]`.
Messages exposes hosted search calls; the recorded Messages API stream does not supply structured
citations or separate result blocks. Retain the assistant message for either API's continuation.

Use `ai.image.generate` for one-off generation or editing:

```ts
import { ai, Media } from "@opencode/ai/effect"

const generation = ai.image.generate({
  model: provider.image("muse-image-1.0"),
  prompt: "A flat black square on a white background.",
  n: 1,
  native: { reasoningStrength: "low" },
})

const edit = ai.image.generate({
  model: provider.image("muse-image-1.0"),
  prompt: "Make the square purple.",
  images: [Media.bytes(imageBytes, "image/webp")],
  native: { reasoningStrength: "low", outputFormat: "png" },
})
```

The default image format is WEBP; `outputFormat` also accepts PNG/JPEG and `responseFormat: "url"`
returns a signed URL. `aspect` lowers to Meta's `size`, which is only an aspect-ratio hint: Meta renders about 2.5
megapixels whatever you ask, so `resolution` is ignored. For conversational images, select
`meta().model("muse-image-1.0", { api: "responses" })` with `tools: [imageGeneration({ reasoningStrength: "low" })]` from `@opencode/ai/providers/meta`.
Generated images are provider-executed tool results with file content. Retain the assistant message to
replay the signed image handle on the next request. Muse Image accepts only the `image_generation` tool.

Meta Responses is explicitly HTTP/SSE-only and does not use WebSockets, even when a caller supplies
`StreamOptions.webSocket`. The public `/v1/responses` endpoint rejects WebSocket upgrades with HTTP 405 (`Allow: POST`).

## Image generation

Use `ai.image.generate` with an image model for direct asset generation. `ai.image.request` mirrors `ai.request`: the
model comes from the provider's image API (`provider.image(id)`), common fields
(`images`, `n`, `aspect`, `resolution`) lower natively or fail typed, and `native` is inferred from the
selected model. `n` must be a positive integer (`> 0`), else the request fails with `InvalidRequest` before sending.
`aspect` is a ratio such as `"16:9"`; `resolution` is a size tier (`"1K"` is about 1024×1024 pixels
at that ratio, `"2K"` about 2048×2048). Exact sizes, seeds, masks, and output formats are provider options:

<!-- example: media/image.effect#image -->

```ts
export const program = Effect.gen(function* () {
  const response = yield* ai.image.generate({
    model: openai().image("gpt-image-2"),
    prompt: "A small red lighthouse on a rock, flat illustration",
    aspect: "1:1",
    resolution: "1K",
    native: { quality: "low", outputFormat: "jpeg", outputCompression: 30 },
  })
  const image = response.images[0]
  const bytes = yield* ai.media.bytes(image)
  return { mediaType: image.mediaType, size: bytes.byteLength }
})
```

Common fields are portable in shape, not in support. Some routes approximate `aspect` or `resolution` with the nearest
size they offer; others fail with a typed `AIError` before any network call rather than dropping them, so check this
table before swapping only the `model`:

| Provider              | `n` | `aspect`           | `resolution`        | `images`             | Moved to `native`                                                      |
| --------------------- | --- | ------------------ | ------------------- | -------------------- | ---------------------------------------------------------------------- |
| OpenAI                | ✓¹  | nearest size       | nearest size        | ✓                    | `size`, `outputFormat`, `mask`                                         |
| Google (Gemini)       | 1   | ✓                  | ✓ (`0.5K` as `512`) | ✓ (no public URLs)   | `seed`                                                                 |
| Google (Interactions) | 1   | ✓                  | ✓ (`0.5K` as `512`) | ✓ (no public URLs)   | `response_format`, `mask`, `thinking_level`, `previous_interaction_id` |
| xAI                   | ✓   | ✓                  | `1k`/`2k`           | ✓                    | none                                                                   |
| Meta                  | ✓   | ✓ (hint)           | ignored             | ✓                    | `size`, `outputFormat`                                                 |
| Z.ai                  | 1   | width × height     | width × height      | ✗                    | `size`                                                                 |
| Alibaba               | ✓   | width × height     | width × height      | ✓                    | `size`, `seed`                                                         |
| MiniMax               | ✓   | preset or w × h⁴   | preset or w × h⁴    | 1 (portrait subject) | `aspect_ratio`, `width`, `height`, `seed`                              |
| Vercel AI Gateway     | ✓   | as OpenAI³         | as OpenAI³          | per model            | as OpenAI                                                              |
| OpenRouter            | ✓   | ✓ (`aspect_ratio`) | tier⁵               | per model⁵           | `size`, `outputFormat` (no `mask`)                                     |
| DeepInfra             | ✓   | nearest size       | nearest size        | ✓                    | `size`, `outputFormat`, `mask`                                         |
| Cloudflare Workers AI | 1   | width × height²    | width × height²     | ✗                    | `width`, `height`, `seed`                                              |

✓ lowers natively; ✗ fails whenever the field is set (including `n: 1`); `1` means `n > 1` fails. "width × height"
computes a size the provider accepts and fails when the request falls outside its limits. ¹ `ai.image.stream` on OpenAI
generates one image. On OpenAI, `gpt-image-2` and later get a computed size; older models get the nearest of their
fixed sizes. `native.size` replaces `aspect` and `resolution`, so setting both fails. Vercel AI Gateway
forwards `outputFormat` but does not apply it, so the returned bytes keep the upstream model's own format. ² Workers AI
`@cf/black-forest-labs/flux-1-schnell` takes no size, and the provider rejects it. ³ Non-OpenAI gateway models
(`bfl/flux-2-pro`) get a computed width × height, which the gateway passes through; models with a fixed list, such as
Recraft, reject sizes outside it. Grok (`spacexai/*`, `xai/*`) ignores `size`, so its body gets `providerOptions.xai`
`aspect_ratio` and `1k`/`2k` instead. ⁴ MiniMax sends its `aspect_ratio` preset for a preset aspect at about `1K` and an
exact width × height (512–2048 px, steps of 8) otherwise; `image-01-live` takes only the presets, minus `21:9`.
⁵ OpenRouter takes `512`, `768`, `1K`, `1.5K`, `2K` or `4K` rather than pixels; other values are left out. It has no
edits endpoint, so input images go to `/images/generations` as `input_references` (data URLs or http(s) URLs).

`Media.Asset` is the one asset type shared by image requests, image responses, LLM messages, and tool results.
An asset is plain data: `asset.source` is the serializable `Media.Source` (`bytes`, `base64`, `url`, or `ref`). Both
APIs read it the same way: `ai.media.bytes(asset)`, `ai.media.base64(asset)` and `ai.media.dataUrl(asset)` decode or download lazily and
cache, `ai.media.chunks(asset)` yields its bytes as they download, `ai.media.materialize(asset)` pulls a `url` asset into owned
bytes before the provider URL expires, and `ai.media.write(asset, path)` saves it. Construct assets with `Media.bytes`,
`Media.base64`, `Media.url`, `Media.ref(provider, id)`, `Media.fromDataUrl`, or `ai.media.file(path)`.

<!-- example: media/inputs#assets -->
```ts
// One asset type for messages, tool results and media requests. Sniffed from magic bytes, else from the extension.
const photo = await ai.media.file(fileURLToPath(new URL("../assets/photo.jpg", import.meta.url)))
const bytes = await ai.media.bytes(photo)

const same = [
  Media.bytes(bytes, "image/jpeg"),
  Media.base64(await ai.media.base64(photo), "image/jpeg"),
  Media.fromDataUrl(await ai.media.dataUrl(photo)),
]
const remote = Media.url("https://example.com/receipt.png", { mediaType: "image/png" }) // downloads lazily
const stored = Media.ref("openai", "file_123") // a provider's file handle, sent only to that provider

let streamed = 0
for await (const chunk of ai.media.chunks(photo)) streamed += chunk.byteLength
const owned = await ai.media.materialize(photo) // pulls a url asset into bytes before it expires; inline assets stay as is
await ai.media.write(owned, path.join(tmpdir(), "photo-copy.jpg"))
```

File inputs (message `media` parts, image `images`, decision `media` parts, transcription `audio`) also take plain data: a `Uint8Array`,
`ArrayBuffer`, `URL`, or a string holding a data URL, an http(s) URL or base64. Bytes and base64 are sniffed from
magic bytes; pass `mediaType` when that fails:

<!-- example: media/inputs#media-prompt -->

```ts
// Message media parts also take plain data: bytes, a URL, a data URL or base64.
const description = await ai.text({
  model: openai().model("gpt-4.1-mini"),
  prompt: [
    { type: "text", text: "Describe this image in five words." },
    { type: "media", media: photo },
  ],
})
```

Pass ordered image inputs to the same method for editing, composition, or image-conditioned generation:

```ts
const composed = Effect.gen(function* () {
  const response = yield* ai.image.generate({
    model,
    prompt: "Combine these product photos into one studio scene",
    images: [
      Media.bytes(firstBytes, "image/png"),
      Media.url("https://example.com/second.webp"),
      Media.ref("openai", "file_123"),
    ],
    native,
    http,
  })
  return response.images
})
```

`Media.ref(provider, id)` represents provider file handles such as OpenAI file IDs or Gemini Files URIs; routes
only forward refs that belong to their own provider (OpenAI, xAI, and Gemini images accept them). No shipped route
returns a ref yet, and `ai.media.bytes` / `ai.media.materialize` on a ref fail by design. Empty or omitted `images` uses
text-to-image generation; a
non-empty array selects the provider's edit behavior (see the table above for routes that limit the count). OpenAI
uses multipart for byte/data-URL edits and its JSON reference body for URL or file-ID edits. Inpainting is a
provider option on the routes that support it (OpenAI):

```ts
const inpainted = ai.image.generate({
  model: provider.image("gpt-image-2"),
  prompt,
  images: [Media.bytes(sourceBytes, "image/png")],
  native: { mask: Media.bytes(maskBytes, "image/png") },
})
```

On multipart requests, `http.body` can override option fields but not structural `model`, `prompt`, `image[]`,
or `mask` fields, and the transport owns the multipart `Content-Type` boundary. For JSON requests, `http.body`
remains the final raw-native overlay. Gemini does not fetch public HTTP URLs, and hosted Z.ai image generation does
not accept image inputs. These cases fail with a typed `AIError` before network I/O.

Provider-native image options belong to each request. Raw `http.body` fields have final precedence over them:

```ts
const medium = ai.image.generate({
  model: provider.image("gpt-image-2"),
  prompt,
  native: { quality: "medium" },
  http,
})
```

xAI image models use the same request API with xAI-native controls:

```ts
import { xai } from "@opencode/ai/providers"

const grok = ai.image.generate({
  model: xai({ apiKey }).image("any-model-id"),
  prompt,
  n: 2,
  aspect: "16:9",
  resolution: "1K",
  native: {
    responseFormat: "url", // defaults to "b64_json" (inline bytes)
    future_option: true,
  },
  http,
})
```

Google's current Gemini image models use the same direct API:

```ts
import { google } from "@opencode/ai/providers"

const googleProgram = Effect.gen(function* () {
  const response = yield* ai.image.generate({
    model: google({ apiKey }).image("any-model-id"),
    prompt: "A robot tending a rooftop garden",
    aspect: "16:9",
    resolution: "2K",
    native: {
      seed: 42,
      thinkingLevel: "HIGH",
      includeThoughts: true,
      futureOption: true,
    },
    http,
  })

  return response.images
})
```

Google image options are request-scoped and inferred from the selected model. Known fields autocomplete while
future string values and arbitrary native Gemini `generationConfig` fields remain available. Native fields override
their mapped aliases, and `http.body` is the final deep overlay. The selected model ID is sent to Gemini
`generateContent` without a local allowlist.

### Google Interactions images

Select `{ api: "interactions-images" }` on `google()` (or `googleVertex()` for Vertex AI's
`/v1beta1/.../interactions` endpoint, or `@opencode/ai/providers/google/interactions-images`) to run Google image
models on the Interactions API (`/v1beta/interactions`), including Interactions-only models such as
`paper-volcano-eap` and GA models such as `gemini-nano-banana-3`. Providers with bundled catalogs (see
[Bundled models](#bundled-models)) select a model's catalog-recommended image API automatically when `{ api }` is
omitted. Requests send `background: true` and `store: true` by default so long 4K/8K or multi-layer generations
return headers immediately without hitting HTTP header timeouts: `ai.image.generate` and `ai.image.stream` poll
automatically (configurable with `{ poll: { interval, timeout } }`), and `start` / `status` / `result` / `cancel`
manage the background interaction directly. Chain stateful multi-turn edits with `native.previous_interaction_id`
(from `first.native?.google?.interactionId`), or pass `native.mask` / `native.imageAnnotations` for inpainting:

<!-- example: media/google-interactions-image#google-interactions-image -->

```ts
const model = google().image("gemini-nano-banana-3", { api: "interactions-images" })

// Runs in background mode and polls automatically, so long 4K/8K or multi-layer generations never hit HTTP header timeouts.
const first = await ai.image.generate(
  {
    model,
    prompt: "A simple flat blue lighthouse centered on a plain white background.",
    aspect: "1:1",
    resolution: "1K",
    native: {
      response_format: { mime_type: "image/jpeg" },
      generation_config: { thinking_level: "minimal" },
    },
  },
  { poll: { interval: 5_000, timeout: 10 * 60_000 } },
)

// Chain a stateful follow-up edit without re-uploading the generated image.
const edited = await ai.image.generate(
  {
    model,
    prompt: "Add a bright yellow sun in the top right corner.",
    aspect: "1:1",
    resolution: "1K",
    native: {
      previous_interaction_id: String(first.native?.google?.interactionId),
      response_format: { mime_type: "image/jpeg" },
      generation_config: { thinking_level: "minimal" },
    },
  },
  { poll: { interval: 5_000, timeout: 10 * 60_000 } },
)
const bytes = await ai.media.bytes(edited.images[0])
```

### Z.ai images

Z.ai image models infer open Z.ai-native options from the selected model:

```ts
import { zai } from "@opencode/ai/providers"

const glm = ai.image.generate({
  model: zai({ apiKey }).image("any-model-id"),
  prompt,
  native: {
    quality: "hd",
    userID: "user-123",
    future_option: true,
  },
  http,
})
```

Z.ai does not include trustworthy MIME metadata for output URLs, so generated images use
`application/octet-stream` until materialized. Output URLs expire after 30 days; call `ai.media.materialize(asset)` and
persist the bytes promptly if they must remain available.

### MiniMax images

```ts
import { minimax } from "@opencode/ai/providers"

const images = ai.image.generate({
  model: minimax({ apiKey }).image("image-01"),
  prompt,
  n: 2,
  aspect: "16:9",
  images: [Media.url("https://example.com/portrait.jpg")], // optional subject reference
  native: { promptOptimizer: true, seed: 42 },
})
```

The reference image is sent as a `character` subject, so it should be a single front-facing portrait. Images come
back inline (`responseFormat: "base64"` by default); `responseFormat: "url"` returns links that expire after 24 hours
and carry no MIME type until materialized. MiniMax status codes map to typed errors; code 1026 is a `ContentFilter`
error.

### Partial images

OpenAI's GPT image models stream previews. `ai.image.stream` sends `stream: true` with `partialImages` (0–3, default 2)
and emits `image-partial` events before each final `image`; `ai.image.generate` keeps the plain JSON request:

<!-- example: media/image-stream.effect#image-stream -->

```ts
export const program = ai.image
  .stream({
    model: openai().image("gpt-image-2"),
    prompt: "A paper boat on a pond, flat illustration",
    native: { quality: "low", partialImages: 1, outputFormat: "jpeg", outputCompression: 30 },
  })
  .pipe(
    Stream.map((event) => event.type),
    Stream.runCollect,
  )
```

The provider may send fewer previews than requested when the final image is ready first.

Imagen is not available: Google shut it down on the Gemini API, and Vertex discontinued the Imagen 4 models on
2026-06-30. `google().image(id)` uses Gemini-native image models.

Conversational image generation remains part of the LLM interaction. OpenAI Responses exposes it through its hosted image tool:

```ts
import { openai } from "@opencode/ai/providers"
import { imageGeneration } from "@opencode/ai/providers/openai"

const program = Effect.gen(function* () {
  const response = yield* ai.generate(
    ai.request({
      model: openai({ apiKey }).model("gpt-5"),
      prompt: "Design a solarpunk rooftop garden, then show me.",
      tools: [imageGeneration({ quality: "high" })],
    }),
  )

  return response.message
})
```

The hosted result is represented as a provider-executed tool call and a tool result whose content carries the generated image as a file. Gemini image-capable models instead emit a first-class `media` `StreamEvent` for inline image output (the assistant message then carries a `media` part). Retaining the assistant message preserves the generated image for continuation on both routes.

### Image jobs

`ai.image.generate` and `ai.image.stream` poll a queued image route for you. To manage the job yourself, use the same
calls as video: `start` submits it and returns `{ id }` at once, the provider's job ID as a string you can store and
read back from another process, and `status`, `result` and `cancel` take the model and that `id`. `status` is one read;
`result` fails with a `JobIncomplete` reason while the job is still running; `cancel` fails with an
`Unsupported` reason when the provider has no cancel endpoint. Google Interactions images (`google().image(id, { api: "interactions-images" })`) is queued and supports all
four job operations including `cancel`; inline and streamed image routes fail with an `Unsupported` reason before
sending anything.

<!-- example: media/image-jobs.effect#image-jobs -->

```ts
const model = openai().image("gpt-image-2")

export const program = Effect.gen(function* () {
  const job = yield* ai.image.start({ model, prompt: "A lighthouse" })
  const status = yield* ai.image.status(model, job.id)
  if (status.status === "completed") return yield* ai.image.result(model, job.id)
  return yield* ai.image.cancel(model, job.id)
}).pipe(Effect.catchReason("AI.Error", "Unsupported", (reason) => Effect.succeed(reason.operation)))
```

## Video generation

Video generation is a job. `generate` submits it, polls it until it finishes and returns the videos; `stream` does the
same and emits `generation-progress` events, then one `video` event per video and `finish`. Both poll like images: every
5 seconds by default, for up to 10 minutes (`{ poll: { interval, timeout } }`), failing with a `Timeout` reason past it.

To manage the job yourself, `start` submits it and returns `{ id }` at once, and the caller decides when to read its
`status`, fetch its `result`, or `cancel` it. Every call after `start` takes the model and the job's `id`, the
provider's job ID as a string you can store and read back from another process, so recovering after a restart is the
same call as a normal status read. Models come from the video APIs of the `xai`, `openrouter`, `volcengine`, `byteplus`, `minimax`, `google`, `meta`, and
`opencode` providers (`provider.video(id)` and so on). `duration` must be a positive finite number (`> 0`), else the
request fails with `InvalidRequest` before sending.

<!-- example: media/video.effect#video -->

```ts
const model = xai().video("grok-imagine-video-1.5")

export const program = Effect.gen(function* () {
  // Times are a Duration input in the Effect API.
  const { videos } = yield* ai.video.generate(
    {
      model,
      prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
      aspect: "16:9",
      resolution: "480p",
      duration: 2,
    },
    { poll: { interval: "5 seconds", timeout: "10 minutes" } },
  )
  const video = yield* ai.media.materialize(videos[0])
  return { mediaType: video.mediaType, source: video.source.type }
})
```

<!-- example: media/video-jobs.effect#video-jobs -->

```ts
const model = xai().video("grok-imagine-video-1.5")

export const program = Effect.gen(function* () {
  const job = yield* ai.video.start({
    model,
    prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
    aspect: "16:9",
    resolution: "480p",
    duration: 2,
  })
  const status = yield* ai.video.status(model, job.id)
  if (status.status !== "completed")
    return yield* ai.video.cancel(model, job.id).pipe(
      Effect.as(status.status),
      Effect.catchReason("AI.Error", "Unsupported", () => Effect.succeed(status.status)),
    )
  const { videos } = yield* ai.video.result(model, job.id)
  return (yield* ai.media.bytes(videos[0])).byteLength
})
```

The shared fields are `prompt`, `start`, `end`, `references`, `duration`, `aspect`, `resolution` and `sound`;
everything else is provider-specific and goes under `native`, typed from the selected model. A request only
fails before sending when its protocol has no way to express it, such as a reference video on xAI. `sound` is the
exception: on models whose sound can't be switched (MiniMax H3 and Gemini Omni always have it) it
isn't sent, and the model's own behavior applies. Values the provider
may reject, like an unsupported duration or too many references, go to the provider, and its error comes back typed.

`start` and `end` are images. They take a URL, data URL, base64 string or bytes, or an asset built with
`Media.image(...)`, which rejects assets known to be video, audio or documents; URLs and provider file references
whose type isn't stated are sent and checked by the provider. `references` take any kind.

`status` is one read, and fails with an `InvalidOutput` reason on a job state the provider never documented
rather than reporting it as running. `result` fails with a `JobIncomplete` reason (`reason.state` is `running`,
`cancelled` or `expired`) when the job has no output, and with the provider's reason (and terminal document on
`reason.body`) when it failed, the same error a `failed` status carries. Moderation
outcomes (xAI `respect_moderation`) fail with a `ContentFilter` reason when no video comes back. Status and result reads
retry transient failures (rate limits, provider 5xx, network errors) with backoff that honors `retry-after`; `start`
and `cancel` never retry. `cancel` fails with an `Unsupported` reason on providers without a cancel endpoint,
such as xAI, where the job keeps running and billing. Finished videos are usually URLs that expire (`expiresAt` when the
provider documents it): download them with `ai.media.write`, `ai.media.chunks` or `ai.media.materialize` before then.

Provider notes:

- **xAI** maps `start` to `image`, `end` to `last_frame`, image references to `reference_images`, audio references to
  `reference_audios`, and `sound` to `generate_audio`, and leaves `aspect: "auto"` out when a start frame sets the
  shape. It has no reference video input. `native.mode: "edit" | "extend"` sends a native `video: { url }`
  source to `/videos/edits` or `/videos/extensions`.
- **OpenRouter** (`openrouter(...).video("google/veo-3.1")`) maps `start` and `end` to `frame_images`,
  references to `input_references` by kind (`image_url`, `video_url`, `audio_url`), `sound` to `generate_audio`, and
  `resolution` to its spelling (`4k` → `4K`), and leaves `aspect: "auto"` out so models that can follow the input image do.
  Frames and references are both sent; when both are present OpenRouter keeps the frames and drops the references. It
  rejects reference videos or audio that aren't http(s) URLs (inline images work). Routing and upstream parameters go under `native.provider` (`only`, `order`,
  `options: { <slug>: {...} }`), and `native.previous_job_id` edits or extends a finished job. Results are
  OpenRouter content URLs that download with the API key, which the asset carries; there is no cancel endpoint.
- **Seedance** (`volcengine(...).video(...)` with `ARK_API_KEY`, `byteplus(...).video(...)` with
  `BYTEPLUS_API_KEY`) builds Ark's `content[]`: the prompt as a `text` item, `start` and `end` as `image_url` items
  with roles `first_frame` and `last_frame`, and references as `reference_image`, `reference_video` or
  `reference_audio` by kind. Your own `Media.ref(...)` assets go as `asset://<id>`. `duration` goes to `duration`,
  `aspect` to `ratio` (`auto` becomes `adaptive`), `resolution` to `resolution` and `sound` to `generate_audio`. Ark
  doesn't allow frames and references in one task; that combination is sent and the provider's error comes back.
  `native.draft_task: { id }` adds a `draft_task` item; `frames`, `seed`, `watermark`, `output_format`,
  `omni_reference_task_type`, `return_last_frame` and the rest go into the body as-is. `cancel` sends `DELETE`, which
  only cancels a queued task: Ark refuses it for a running one and deletes the record of a finished one. Video URLs
  expire 24 hours after the task finished.
- **MiniMax** (`minimax(...).video(id)`, or `@opencode/ai/providers/minimax/videos`) uses the v2 video API
  (H3 and later models). Video builds its `/v2` paths on the API host, so a `baseURL` shared with images or chat (`https://api.minimax.cn/v1`) loses its trailing
  `/v1`, and a bare host (`https://api.minimax.io`) works as is. On H3, `start`, `end` and `references` become `content[]` items with `first_frame`, `last_frame` and `reference_image` /
  `reference_video` / `reference_audio` roles, MiniMax file refs become `mm_file://` URLs, `aspect: "auto"` becomes
  `ratio: "adaptive"`, and `resolution` is uppercased (`480P`, `2K`). H3 requires `resolution` and `duration`, which
  aren't filled in, so MiniMax rejects a request without them. A text-only prompt also needs a concrete `ratio`, so an
  unset or `"auto"` `aspect` sends `16:9` there. H3 always has sound
  and has no field for it, so `sound` isn't sent. Cancel works only while a task is queued. Native fields such as
  `extra.prompt_expansion_mode` and `callback_url` go under `native`.
- **Google** (`google().video("gemini-omni-1.2-flash")`) starts a background Gemini Omni interaction. Omni has no
  role field for media, so `start`, `end` and `references` go into `input` in that order (images, plus video
  references), and `generation_config.video_config.task` is set to `image_to_video` for frames only or
  `reference_to_video` for references only; with both, the prompt decides. `duration` becomes
  `response_format.duration` (`"3s"`), and `aspect` and `resolution` go to `response_format` as is (resolution
  lowercased); `aspect: "auto"` leaves the ratio out. It rejects `end` without `start` (a lone image reads as the
  first frame). Omni always generates audio and has no field for it, so `sound` isn't sent. Videos come back as inline bytes. `cancel` posts to
  `/interactions/{id}/cancel`. `native` takes native Interactions fields, such as `previous_interaction_id`
  to edit or extend a generated video, `generation_config.video_config.task`, `service_tier` and `webhook_config`.

The promise client has the same calls, each accepting `{ signal }`:

<!-- example: media/video-jobs#video-jobs -->

```ts
const model = xai().video("grok-imagine-video-1.5")
const job = await ai.video.start({
  model,
  prompt: "A single red balloon drifting slowly upward against a clear blue sky.",
  aspect: "16:9",
  resolution: "480p",
  duration: 2,
})
// Store job.id with the provider and model ID; reading it back after a restart is the same call.

const status = await ai.video.status(model, job.id) // "running" | "completed" | "failed" | "cancelled" | "expired"
if (status.status !== "completed") {
  // xAI cancels via DELETE /videos/{id}; providers without a cancel endpoint fail with an Unsupported reason.
  await ai.video.cancel(model, job.id).catch((error) => {
    if (!(error instanceof AIError && error.reason._tag === "Unsupported")) throw error
  })
  return status.status
}
const { videos } = await ai.video.result(model, job.id)
const bytes = await ai.media.bytes(videos[0])
```

## Speech generation

Speech (text-to-speech) is one request whose response is parsed incrementally, so every route supports both
`ai.speech.generate` (the whole file) and `ai.speech.stream` (audio chunks as they arrive). Models come from the speech
APIs of the `openai`, `google`, `googleVertex`, `elevenlabs`, `cartesia`, `deepgram`, `xai`, and `openaiCompatible` providers,
and of `opencode`, whose speech models all speak OpenAI's speech API at OpenCode's inference.
Common fields (`voice`, `format`, `speed`, `language`, `instructions`, `timestamps`) lower natively or fail with a
typed `AIError` before any network call; `speed` must be a positive finite number (`> 0`), and provider-native controls
live under `native`, inferred from the selected model. Streams emit `audio-delta` events (interleaved with `timestamps`
when `timestamps: true` is supported) followed by one `finish` carrying the assembled asset.

<!-- example: media/speech.effect#speech -->

```ts
export const program = Effect.gen(function* () {
  const response = yield* ai.speech.generate({
    model,
    text: "Hello from OpenCode.",
    voice: "coral",
    format: "mp3",
    instructions: "Warm and unhurried.",
  })
  const received = yield* ai.speech.stream({ model, text: "Hello from OpenCode.", voice: "coral", format: "pcm" }).pipe(
    Stream.runFold(
      () => 0,
      (total, event) => (event.type === "audio-delta" ? total + event.chunk.byteLength : total),
    ),
  )
  return { mediaType: response.audio.mediaType, received }
})
```

`voice` is the provider's own identifier — a name on OpenAI and Gemini (`"coral"`, `"Kore"`), a voice id on
ElevenLabs and Cartesia. `{ id }` selects an OpenAI custom voice (`{ id: "voice_1234" }`) and means the same as the
plain string elsewhere. There is no cross-provider voice catalog. `format` is the container-level word (`mp3`, `wav`,
`pcm`, `opus`, `aac`, `flac`); sample rates and bitrates live under `native`, and a value the route cannot
produce fails as `Unsupported`. Streams buffer every chunk so `finish` can carry the whole clip.

Provider notes:

- **OpenAI** streams over SSE (`stream_format: "sse"`), which is also the only place it reports token usage; `tts-1`
  and `tts-1-hd` do not support SSE and stream the raw audio body instead. `pcm` is 24 kHz 16-bit mono. `language`
  and `timestamps` are not supported.
- **Gemini TTS** returns the provider's default output: WAV for Gemini 3.8 TTS `generate`, raw 16-bit PCM
  (`audio/L16;codec=pcm;rate=24000`) otherwise. `pcm` is the only explicit `format` it accepts, and it fails typed on
  Gemini 3.8 `generate`; the route never wraps PCM as WAV. Style is directed in the text, so `instructions` and
  `speed` fail typed. Only `gemini-3.1-flash-tts-preview` and later support streaming. Two-speaker audio goes through
  `native.speechConfig.multiSpeakerVoiceConfig`.
- **ElevenLabs** requires `voice` (the path voice id) and authenticates with `xi-api-key`. `format` maps to the
  `output_format` query parameter (`mp3_44100_128`, `pcm_24000`, `wav_24000`, `opus_48000_64`);
  `native.outputFormat` sets the exact string. WAV is only available from `generate`. `timestamps: true`
  selects the `with-timestamps` endpoints and yields character-level alignment. `instructions` is not supported.
- **Cartesia** requires `voice` and pins `Cartesia-Version`. `generate` defaults to MP3 from `/tts/bytes`; streams
  and `timestamps: true` (word-level) use `/tts/sse`, which only serves raw PCM. `native.sampleRate`,
  `bitRate`, and `encoding` complete `output_format`. No usage is reported.
- **Deepgram** Aura's voice is the model id (`aura-2-thalia-en`), so `voice` and `language` fail typed. `format`
  and `native` lower to query parameters (`encoding`, `container`, `sample_rate`, `bit_rate`); `pcm` is
  `linear16` without a container. Auth is `Authorization: Token <DEEPGRAM_API_KEY>`.
- **xAI** speaks through `POST /v1/tts`, which takes no model. `voice` is the `voice_id` (`eve` when unset) and
  `language` is required by xAI, so it defaults to `auto`. `format` is the `output_format` codec (`mp3`, `wav`, `pcm`,
  `mulaw`, `alaw`), at 24 kHz unless `native.sampleRate` names another; `native.bitRate` sets MP3's. Inline speech
  tags such as `[laugh]` pass through in the text. `timestamps: true` returns character-level timing from the JSON
  document xAI answers with then. `instructions` is not supported, and no usage is reported.

The promise client mirrors the Effect API; `ai.speech.stream` is an `AsyncIterable`.

<!-- example: media/speech#speech -->

```ts
// The whole file.
const response = await ai.speech.generate({
  model,
  text: "Hello from OpenCode.",
  voice: "coral",
  format: "mp3",
  instructions: "Warm and unhurried.",
})
response.audio // a Media.Asset; save it with ai.media.write(response.audio, "hello.mp3")

// Chunks as they arrive, then one finish with the assembled clip.
let received = 0
for await (const event of ai.speech.stream({ model, text: "Hello from OpenCode.", voice: "coral", format: "pcm" }))
  if (event.type === "audio-delta") received += event.chunk.byteLength
```

## Transcription

Transcription (speech-to-text) is the one modality whose providers use every route kind: OpenAI and Gemini stream,
Deepgram and ElevenLabs answer inline, and AssemblyAI is queued. `ai.transcription.generate` and `ai.transcription.stream`
work on all of them, polling queued routes like images and video. `ai.transcription.start`, `status`, `result` and `cancel`
address a queued job by the provider's job ID, like video, and fail with `Unsupported` elsewhere; `cancel`
also fails with it on AssemblyAI, which has no cancel endpoint. Models come from the transcription APIs of the `openai`, `google`, `googleVertex`, `deepgram`, `elevenlabs`,
`assemblyai`, `openaiCompatible`, and `opencode` providers. Common fields (`language`, `prompt`,
`timestamps: "none" | "segment" | "word"`, `diarize`, `speakers`) lower natively or fail with a typed `AIError` before
any network call; `speakers` must be a positive integer (`> 0`), and a route may return more than asked.

<!-- example: media/transcription.effect#transcription -->

```ts
const model = openai().transcription("gpt-4o-mini-transcribe")

export const program = Effect.gen(function* () {
  // `ai.media.file` needs an Effect `FileSystem`.
  const audio = yield* ai.media.file(fileURLToPath(new URL("../assets/hello.mp3", import.meta.url)))
  const { text } = yield* ai.transcription.generate({ model, audio, language: "en" })
  const streamed = yield* ai.transcription.stream({ model, audio, language: "en" }).pipe(
    Stream.filter((event) => event.type === "text-delta"),
    Stream.map((event) => event.text),
    Stream.mkString,
  )
  return { text, streamed }
}).pipe(Effect.provide(NodeFileSystem.layer))
```

Inline routes emit only `finish` from `stream` (no faked deltas); queued routes emit `generation-progress`
before it.

Provider notes:

- **OpenAI** takes inline audio only; `diarize` needs `gpt-4o-transcribe-diarize`, timestamps need `whisper-1`, and `whisper-1` does not stream.
- **Gemini** needs a transcribe model (`gemini-3.5-transcribe`); `prompt` and `speakers` fail typed.
- **Deepgram** detects the language unless `language` is set; vocabulary goes in `native.keyterm`.
- **ElevenLabs** (`scribe_v2`) uploads inline audio as the multipart `file` and sends a URL as `source_url`. Words
  always carry timestamps, and segments are speaker turns, so `diarize`, `timestamps: "segment"`, or `speakers` turns
  on diarization. `speakers` is an upper bound (`num_speakers`); `prompt` fails typed (vocabulary goes in
  `native.keyterms`), as do webhook delivery and per-channel output (`use_multi_channel` without
  `multichannel_output_style: "combined"`).
- **AssemblyAI** uploads inline audio before submitting and treats `speakers` as the exact speaker count.

The promise client mirrors the Effect API:

<!-- example: media/transcription#transcription -->

```ts
const model = openai().transcription("gpt-4o-mini-transcribe")
const audio = await ai.media.file(fileURLToPath(new URL("../assets/hello.mp3", import.meta.url)))

const { text } = await ai.transcription.generate({ model, audio, language: "en" })

// Text deltas as the model transcribes, then one finish with the whole transcript.
let streamed = ""
for await (const event of ai.transcription.stream({ model, audio, language: "en" }))
  if (event.type === "text-delta") streamed += event.text
```

<!-- example: media/transcription-jobs#transcription-jobs -->

```ts
// AssemblyAI is queued: `generate` and `stream` poll it for you, or manage the job yourself.
const model = assemblyai({ baseURL: "https://api.eu.assemblyai.com" }).transcription("universal-3-5-pro")
const audio = await ai.media.file(fileURLToPath(new URL("../assets/hello.mp3", import.meta.url)))

const job = await ai.transcription.start({ model, audio, diarize: true }) // uploads the audio, then submits
const status = await ai.transcription.status(model, job.id)
if (status.status !== "completed") {
  // AssemblyAI has no cancel endpoint, so `cancel` fails with an Unsupported reason.
  await ai.transcription.cancel(model, job.id).catch((error) => {
    if (!(error instanceof AIError && error.reason._tag === "Unsupported")) throw error
  })
  return status.status
}
const transcript = await ai.transcription.result(model, job.id)
transcript.segments // [{ text, startSeconds, endSeconds, speaker: "A" }]
```

## Public API

Everything below is exported from `@opencode/ai/effect` unless noted.

- **`ai.request({...})`** — build a provider-neutral `TextRequest`, a plain object. Accepts ergonomic inputs (`system: string`, `prompt: string`) and normalizes them into `system`, `messages` and `tools` arrays. Edit it with a spread, or pass the edited object back to `ai.request`.
- **`ai.generate` / `ai.stream`** — run direct input or a `TextRequest` through the `AI` service for one-import use.
- **`ai.text`** — run one model call from plain input (no `tools`, never a built `TextRequest`; use `ai.generate`, `ai.stream` or `ai.loop` for built requests) and return only a complete text answer; see [Outcomes](#outcomes).
- **`ai.loop`** — stream model calls, running `tool(...)` tools between them until the model stops calling tools. On `@opencode/ai`, the returned `LoopStream` adds `.collect()` to fold the loop into a `LoopResponse`.
- **`StreamEvent.collect`** — fold a `Stream<StreamEvent>` from `ai.stream` or `ai.loop` into a `LoopResponse` (`message`, `steps`, `messages`, `usage`, and `finish`).
- **`Message.user(...)` / `Message.assistant(...)` / `Message.tool(...)`** — message constructors from the canonical schema model. `Message.tool(...)` takes one result or an array of results; string results default to text and other values to JSON unless `resultType` is set.
- **`provider.model(id)`** — the one way to get a language model: from a provider (`openai(...)`, a package path's `model`, or your own `Provider.make(...)`). The model is a plain record; change it with a spread.
- **`ToolCallPart.make(...)` / `ToolResultPart.make(...)` / `ToolDefinition.make(...)`** — tool-related constructors from the canonical schema model.
- **`StreamEvent`** — the discriminated union of stream events; narrow with `event.type === "text-delta"` or a `switch` on `type`.
- **`ai.image.request` / `generate` / `stream` / `start` / `status` / `result` / `cancel`** — images over inline, streaming (partial previews), and queued routes through a provider-neutral request and response model. `start`, `status`, `result` and `cancel` address a queued job by the provider's job ID, like video; see [Image jobs](#image-jobs).
- **`ai.video.request` / `generate` / `stream` / `start` / `status` / `result` / `cancel`** — video generation: polled for you, or as a job addressed by the provider's job ID; see [Video generation](#video-generation).
- **`ai.speech.request` / `generate` / `stream`** — text-to-speech; see [Speech generation](#speech-generation).
- **`ai.transcription.request` / `generate` / `stream` / `start` / `status` / `result` / `cancel`** — speech-to-text, with queued jobs addressed like video; see [Transcription](#transcription).
- **`Media`** — the shared asset type (`Media.Asset`, `Media.Source`) and constructors used by messages, tool results, and media requests.
- **`ai.decide`** — typed predicate, choice, and score questions over text, JSON, and media input.
- **`ai.embed`** — one vector per text or media value, with optional `dimensions` and `inputType`.
- **`AI`** — one Effect service for every operation: `stream`, `generate`, `compact`, `decide` and `embed` at the top level, and media grouped as `image`, `video`, `speech` and `transcription`. `ai.*` from `@opencode/ai/effect` runs through it. `AI.layer` requires Effect's `HttpClient.HttpClient`; `AI.layerWith(http)` and `AI.layerFetch` provide `AI` and the client in one layer. `AI.layerMiddleware` and `AI.withMiddleware` hook HTTP for every call or for one Effect or Stream, and `AI.CurrentTls` carries a request's client certificate to the `HttpClient`.
- **`@opencode/ai`** (Promise root) — a default `ai` with the text calls (`request`, `generate`, `text`, `stream`, `loop`, `compact`, `canCompact`), `decide` and `embed` at the top level, `image`, `video`, `speech` and `transcription` as Promise / `AsyncIterable` APIs, and `media` (`file`, `write`, `bytes`, `base64`, `dataUrl`, `chunks`, and `materialize`) for assets. `AI.make({ fetch?, middleware?, webSocket? })` builds a disposable client (`dispose()` / `await using`) with its own `fetch`, client-wide `middleware` and [WebSocket](#websocket-mode) pool; calling a disposed client fails with `AIError` (`InvalidRequest`). The same `ai` from `@opencode/ai/effect` returns `Effect` and `Stream`.
- **`@opencode/ai/experimental`** — APIs that may change without compatibility guarantees: `Extraction` and `Realtime`. See [Experimental](#experimental).

## Experimental

These APIs may change without compatibility guarantees. They are exported from `@opencode/ai/experimental`.

- **`Extraction`** — typed values read out of text.
- **`Realtime`** — `Realtime.connect` starts an OpenAI, xAI, or Gemini voice session and returns a WebRTC answer SDP or
  a short-lived WebSocket URL and token.

`cloudflareWorkersAIExtractionModel` is part of the same experimental surface.

### Extraction

Extraction models read typed values out of text instead of answering questions with probabilities. A field of type
`text`, `number`, `date`, `time`, `datetime`, `duration`, `list`, `estimate` or `forecast` gets an answer typed to
match; other types are sent and answered as-is. Only Cloudflare's Clairic serves it today.

```ts
import { Effect } from "effect"
import { AI } from "@opencode/ai/effect"
import { cloudflareWorkersAIExtractionModel, Extraction } from "@opencode/ai/experimental"

const response = await Effect.runPromise(
  Extraction.generate({
    model: cloudflareWorkersAIExtractionModel("@cf/cloudflare/clairic", { accountId }),
    input: "Invoice INV-2291, issued 2026-09-02, net 30. Total $1,080.00. Contact: Dana Ruiz, Priya Shah.",
    fields: {
      invoiceNumber: { type: "text" },
      dueDate: { type: "date", instructions: "Issue date plus the net payment days" },
      total: { type: "number", decimals: 2, unit: "USD" },
      contacts: { type: "list", items: "text" },
    },
  }).pipe(Effect.provide(AI.layerFetch)),
)
response.answers.total.value // 1080, or null when the input does not say
```

Value answers carry `guess`, `nullProbability` and `confidence`; text answers carry a `span` into `input`. Estimates and
forecasts return `median`, `p10` and `p90`. Field options other than `type`, `instructions` and `nullThreshold` go to
Clairic as written. Extraction is Effect-only: provide `AI.layerFetch` (or any `HttpClient`). Images are
not supported yet.

## Testing

Use the deterministic test client from `@opencode/ai/testing` to script provider-neutral responses and inspect
the requests sent by code under test:

<!-- example: testing/test-llm.effect#test-llm -->

```ts
import { Effect } from "effect"
import { ai, Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"
import { TestLLM } from "@opencode/ai/testing"

const model = openai().model("gpt-4.1-mini")

// Code under test: it only needs `AI`.
const greet = (name: string) =>
  ai.generate({ model, prompt: `Greet ${name}.` }).pipe(Effect.map((response) => Message.text(response.message)))

// A scripted `AI` for tests: queue responses, then inspect the requests the code sent.
const greetings = Effect.gen(function* () {
  const test = yield* TestLLM.Test
  yield* test.push(TestLLM.text("Hello, Ada!", "text-1"))
  yield* test.always(TestLLM.textWithUsage("Hello again!", "text-2", 12)) // after the queue runs out

  const first = yield* greet("Ada")
  const second = yield* greet("Grace")
  const requests = yield* test.requests()
  return { first, second, prompts: requests.map((request) => Message.text(request.messages[0])) }
}).pipe(Effect.provide(TestLLM.layer()))
```

`TestLLM.layer()` provides its text operations under `AI.Service` and the full object under `TestLLM.Test`. Production
consumes the normal service; tests use the additional controls. Each layer build has fresh state. The `AI` it provides
implements text only; media calls fail as not implemented.

- `test.push(...)` queues one-shot responses in execution order. Each argument is one response.
- `test.always(response)` installs a repeatable fallback. The layer's `fallback` option sets its initial value.
- `test.serve(request => response)` installs a request-dependent fallback. `always` and `serve` replace each
  other without changing queued replies; queued replies take precedence.
- `test.requests()` returns an array snapshot. `transformRequest` changes only the recorded observation;
  `serve` receives the original canonical request.
- `test.wait(count)` waits for request arrivals, not output or completion, and supports concurrent waiters.
- `test.gate()` returns a scoped gate with countable `started` notifications and a `release` Effect. Release
  unblocks all requests captured by that gate; closing its scope also releases it. Effect-aware test runners
  already provide Scope.

Constructing `stream()` or `generate()` does not record a request, invoke a responder, or consume a script.
Each execution does. An exhausted queue without a fallback defects immediately rather than waiting for a
future reply.

Generation responses remain canonical event arrays or arbitrary `Stream<StreamEvent, AIError>` values. The client consumes
supplied streams directly, preserving failure identity, finalizers, incomplete output, and post-finish tails;
it does not repair or truncate them.

For explicit compaction, script a `CompactionResponse` through `push`, `always`, or `serve`. Its `replacement` contains the next context window, including retained user messages. The client returns that result and usage directly, with the same lazy request recording and gates. Generation and compaction reject fixtures for the wrong operation instead of converting between response shapes.

For `compact(request, { mechanism: "trigger" })`, script a `CompactionCheckpointResponse` instead. It carries `checkpoint`, `responseID`, and optional `usage`. Endpoint and trigger calls reject each other's fixtures; both share the same queue, gates, lazy recording, and fallback controls.

Response helpers build common event arrays: `TestLLM.text(value, id)`, `textWithUsage(value, id, inputTokens)`,
`toolCall(id, name, input)`, `stop(...events)`, `toolCalls(...events)`, and
`complete({ reason, usage?, native? }, ...events)`. `failAfter(error, ...events)` and `hangAfter(...events)`
return streams that fail or never finish after the given events.

`compileRequest`, also from `@opencode/ai/testing`, compiles a `TextRequest` through its route without sending it, so
tests can assert the provider payload.

To stub individual operations instead, `TestAI.layer` builds a full `AI` service from the parts you pass, text
operations or members of any media group. A `stream` without a `generate` serves both, so `ai.text`,
`ai.generate` and `ai.loop` all run on it. Anything else fails with an "AI.<operation> is not implemented in this test"
defect when called:

<!-- example: testing/test-ai.effect#test-ai -->

```ts
// Stub only the operations a test needs; anything else fails as not implemented.
const layer = TestAI.layer({
  stream: () => Stream.fromIterable(TestLLM.text("Hello", "text-1")),
  image: { generate: () => Effect.succeed({ images: [Media.bytes(new Uint8Array([1, 2, 3]), "image/png")] }) },
})

export const program = Effect.gen(function* () {
  // A stubbed `stream` serves `ai.text` and `ai.generate` too.
  const text = yield* ai.text({ model: openai().model("gpt-4.1-mini"), prompt: "Hi" })
  const image = yield* ai.image.generate({ model: openai().image("gpt-image-2"), prompt: "A dot" })
  // Compile a request through its route without sending it, to check the provider payload.
  const compiled = yield* compileRequest(ai.request({ model: openai().model("gpt-4.1-mini"), prompt: "Hi" }))
  return { text, images: image.images.length, body: compiled.body }
}).pipe(Effect.provide(layer))
```

`TestAI.make(implementation)` returns the same service value without a layer.

Other modalities and the Promise client have no scripted test double. Test them with a `fetch` that answers the HTTP
requests: `AI.layerWith(http)` for the Effect API, `AI.make({ fetch })` for the Promise API:

<!-- example: testing/fake-fetch#fake-fetch -->
```ts
const sent: Array<string> = []
const fake = (async (input: RequestInfo | URL, init?: RequestInit) => {
  sent.push(String(await new Request(input, init).text()))
  const events = [
    { type: "response.output_text.delta", item_id: "msg_1", output_index: 0, content_index: 0, delta: "Hello!" },
    { type: "response.completed", response: { id: "resp_1", status: "completed", output: [], usage: null } },
  ]
  const body = events.map((event) => `data: ${JSON.stringify(event)}\n\n`).join("")
  return new Response(body, { headers: { "content-type": "text/event-stream" } })
}) as typeof globalThis.fetch

const ai = AI.make({ fetch: fake })
const answer = await ai.text({ model: openai({ apiKey: "test" }).model("gpt-4.1-mini"), prompt: "Hi" })
```

## WebSocket mode

OpenAI Responses can stream over a WebSocket instead of HTTP. A session keeps one socket open across calls, so each call after the first sends `previous_response_id` and only the new input. APIs without WebSocket use HTTP.

Pass `webSocket: { session }` in a call's options. The client decides where sockets come from, in one of three ways.

```ts
import { AI, WebSocket } from "@opencode/ai"

// 1. The client owns a pool, closed by `await using` or `dispose()`. Sockets stay open until then,
//    so long-lived clients that see many sessions should use a pool (2) and close sessions
await using client = AI.make({ webSocket: true })
await client.generate({ model, messages }, { webSocket: { session: "chat-123" } })

// 2. A pool you create, configure and close
const pool = WebSocket.pool({
  rotateAfter: 50 * 60_000,
  closeIdleAfter: 10 * 60_000,
  fallback: "sticky",
  onEvent: (event) => console.log(event.type, event.session, event.attributes),
  onHandshake: ({ url, headers }) => ({ url, headers: { ...headers, "x-trace": "1" } }),
  onSend: ({ frame }) => frame,
  onReceive: ({ frame }) => frame,
})
const shared = AI.make({ webSocket: pool })
await pool.close("chat-123")
await pool.closeAll()

// 3. Your own connector: one socket per request, always sent in full
const custom = AI.make({
  webSocket: {
    connect: async (session, { url, headers }) => {
      const socket = await openSocket(url, headers)
      return { send: (frame) => socket.send(frame), receive: socket.frames(), close: () => socket.close() }
    },
  },
})
```

A pool keeps one socket per session and runs one call per session at a time. It replaces a socket before the next send once it reaches `rotateAfter` (55 minutes by default, under OpenAI's 60-minute limit) or when the handshake URL or headers change. With `closeIdleAfter` set (off by default), a socket left unused between calls for that long closes, and the session's next call opens a new one. A continuation lives on its socket: after a rotation, an idle close, a rejected continuation or a provider error, the next call sends the full request on a new socket.

When a socket fails to open, or doesn't open within `connectTimeout` (15 seconds), the call uses HTTP. With `fallback: "sticky"`, the default, the session then stays on HTTP until `pool.close(session)`, as it does after 5 consecutive calls lost to the socket or a frame over the server's size limit. `"request"` falls back for that call only, and `"never"` fails the call. A call that receives no frame for its `idleTimeout` fails; it defaults to the request's chunk timeout (`http.timeout.chunk`), else 30 minutes.

A call names its session and optionally its `idleTimeout`; the pool's settings configure everything else. Each hook gets the `session` and the `request` it serves, with its model's options merged. `onHandshake` returns the URL and headers to connect with, and its result selects the socket. `onSend` and `onReceive` return the frame to send or decode. `onEvent` reports `connect`, `connect-failure`, `reuse`, `rotation`, `reconnect`, `send`, `terminal`, `rejection`, `cancellation`, `ambiguous-delivery`, `protocol-failure`, `fallback` and `close`.

A channel is `{ send(frame), receive, close() }`: `receive` is an `AsyncIterable` of frames that ends or throws when the socket closes; a binary frame fails the call. Throw an `AIError` with a `Network` reason to choose how a failure is classified, such as a `1009` close code.

In Effect, a pool is a scoped resource that calls read from context as `WebSocket.Service`. Hooks return Effects, and `connectTimeout`, `rotateAfter`, `closeIdleAfter` and `idleTimeout` take a `Duration.Input` such as `"15 seconds"`; from `@opencode/ai` they are milliseconds.

<!-- example: websocket/pool.effect#pool -->

```ts
// The pool is a scoped resource that calls read from context as `WebSocket.Service`. Times take a Duration input.
// Without a connector it opens sockets with the `WebSocketConstructor` in context, else the global WebSocket.
const model = openai().model("gpt-4.1-mini")

export const program = Effect.gen(function* () {
  const events: Array<string> = []
  const pool = yield* WebSocket.pool({
    closeIdleAfter: "10 minutes",
    fallback: "never",
    onEvent: (event) => Effect.sync(() => events.push(event.type)),
  })
  const generate = (messages: ReadonlyArray<Message>) =>
    ai
      .generate({ model, messages }, { webSocket: { session: "chat-123", idleTimeout: "1 minute" } })
      .pipe(Effect.provide(Layer.succeed(WebSocket.Service, pool)))

  const messages: Array<Message> = [Message.user("Remember the number 7. Reply with ok.")]
  const first = yield* generate(messages)
  messages.push(first.message, Message.user("Which number did I ask you to remember?"))
  const second = yield* generate(messages)
  yield* pool.close("chat-123")
  return { answer: Message.text(second.message), events }
}).pipe(Effect.scoped)
// Or provide `WebSocket.layer({ ... })` beside `AI.layerFetch`.
```

A connector in Effect is `{ connect: (session, handshake) => Effect<Channel> }` with `send: (frame) => Effect<void>`, `receive: Stream<string>` and `close: Effect<void>`. Without a connector, a pool opens sockets with the `WebSocketConstructor` in context, else the global `WebSocket` (Bun and Node; browsers can't send handshake headers).

## Provider compaction

Compaction is opt-in. The package supports automatic compaction in OpenAI/Azure Responses and Anthropic Messages (including Claude on Vertex), and explicit compaction calls in OpenAI/Azure/xAI Responses. Model and deployment support still depends on the provider.

This is different from prompt caching, server-side history storage, or truncation. Compaction returns provider-owned context that must be replayed to continue the conversation.

### Explicit compaction

`ai.compact(request)` (equivalently, `{ mechanism: "endpoint" }`) is the caller-controlled operation for OpenAI, Azure, and xAI Responses. It performs exactly one HTTP call to `/responses/compact`, using the selected route's endpoint, credentials, query, and HTTP middleware. It returns a `CompactionResponse` with `replacement: Message[]` and optional `usage`, not a normal generation response. This mechanism does not accept `webSocket`.

Prefer this operation, where supported, when the application owns compaction policy and durable context updates.

<!-- example: compaction/endpoint.effect#endpoint -->

```ts
const request = ai.request({
  model: openai().model("gpt-5.4-mini"),
  messages: [
    Message.user("My name is Ada and I am planning a trip to Lisbon in May."),
    Message.assistant("Great choice! Lisbon in May is warm and sunny."),
    Message.user("I like seafood and old trams."),
  ],
  native: { reasoningEffort: "low" },
})

export const program = Effect.gen(function* () {
  const compacted = yield* ai.compact(request)
  const next = { ...request, messages: [...compacted.replacement, Message.user("What is my name?")] }
  const answer = Message.text((yield* ai.generate(next)).message)
  return { kept: compacted.replacement.length, answer }
})
```

From the Promise API, `await ai.compact(request)` takes the same request and options (with `signal`, and `middleware` in place of `http`) and returns the same result.

`replacement` replaces the complete input window. Do not append it to the original transcript or extract only the encrypted item: the provider may retain additional messages in its output. Retained user and assistant messages remain ordinary messages with typed text, media, or reasoning parts, in their original order. Provider-specific message IDs, status, and phase use `native`, not a raw output array hidden in an assistant message. Unsupported returned item types fail explicitly.

The selected model carries explicit-compaction capability through request construction and updates. Calls using unsupported routes fail type checking. When the model is selected dynamically, narrow the request with `ai.canCompact(request)` before calling `ai.compact`; a model or route switch does not inherit the old capability. Runtime validation still rejects unsupported calls from untyped consumers. Capability describes the route's API, not whether every model or custom deployment supports the operation.

Generation-only `http.body` overlays such as `stream` and `store` are stripped by the compact body schema and not sent to the compact endpoint, while unknown `native` keys pass through to `/responses/compact` as written. Supported compact controls such as service tier and prompt-cache settings preserve request defaults and HTTP-overlay precedence. Retained image and file detail settings survive serialization and replay.

The input must still fit the model's context window. Explicit compaction is not an overflow-recovery operation. Anthropic does not expose this operation in this package; its in-band compaction remains available below. Compatible routes do not inherit an explicit compact endpoint simply because they use a Responses protocol.

### Streamed checkpoint compaction

OpenAI Responses also exposes a separate, explicitly selected mechanism:

<!-- example: compaction/checkpoint.effect#checkpoint -->

```ts
const messages = [
  Message.user("My name is Ada and I am planning a trip to Lisbon in May."),
  Message.assistant("Great choice! Lisbon in May is warm and sunny."),
  Message.user("I like seafood and old trams."),
]
const request = ai.request({ model: openai().model("gpt-5.4-mini"), messages, native: { reasoningEffort: "low" } })

export const program = Effect.gen(function* () {
  if (!ai.canCompact(request, { mechanism: "trigger" })) return yield* Effect.die("No trigger compaction")
  const result = yield* ai.compact(request, { mechanism: "trigger" })
  const next = {
    ...request,
    messages: [Message.assistant([result.checkpoint]), messages[2], Message.user("What is my name?")],
  }
  const answer = Message.text((yield* ai.generate(next)).message)
  return { responseID: result.responseID, answer }
})
```

This appends a native `compaction_trigger` control item to the full input and sends a normal Responses request, with tools and instructions retained, `stream: true`, `store: false`, and parallel tool calls enabled. It removes normal-answer text/output-format controls, forced tool choices, output-token/tool-call limits, and automatic `context_management`. Body overlays cannot replace `input` or supply `previous_response_id`/`conversation`; the complete canonical history is required for safe stateless replay. Request metadata, auth, headers, query parameters, service tier, and supported prompt-cache settings are preserved.

Only a successful `response.completed` with a response ID and exactly one logical encrypted checkpoint succeeds. Repeated item events are correlated by ID/output slot, including ID-less checkpoints. Other output is ignored, not returned as assistant text or dispatched as tools. Failed, incomplete, malformed, and interrupted responses return errors rather than partial checkpoints.

The result is **not a replacement window**. The caller selects retained history, combines it with `result.checkpoint`, and durably installs it before continuing. The operation does not choose a retention budget, prune messages, or modify the original request.

A WebSocket session can reuse a compatible append baseline for the compaction request. On completion the protocol supplies no continuation checkpoint, clearing the old baseline so the next generation sends the newly installed window in full. Validation occurs before transport completion is acknowledged. There is no operation-level retry or fallback to `/responses/compact`; existing safe transport fallback may use SSE, with full history and no connection-local response ID.

Trigger support is separate from endpoint support. Only the OpenAI Responses route advertises it; Azure, xAI, Chat, and compatible Responses routes do not inherit it. Untyped calls still fail before sending: missing route capabilities return `Unsupported`, while unknown mechanism names and invalid inputs return `InvalidRequest`. Dynamic callers must narrow for the selected mechanism with `ai.canCompact(request, { mechanism: "trigger" })`, as shown above.

This capability describes protocol implementation, **not universal availability on OpenAI API deployments**. The host application owns subscription/deployment eligibility, OAuth, endpoint selection, and deployment-specific headers. Local protocol/socket tests do not establish live provider support.

### Advanced: in-band compaction

`native.contextManagement` lets the provider decide when to compact during an ordinary `generate` or `stream` call. This is an advanced option for callers that own persistence and recovery: persist the complete assistant message, including its checkpoint, before continuing. Enabling the option does not provide durable checkpoint storage, interruption recovery, or model-switch policy. Keep the prior context until a successful checkpoint has been persisted.

Enable OpenAI compaction with typed provider options:

```ts
import { Effect } from "effect"
import { ai, Message } from "@opencode/ai/effect"
import { openai } from "@opencode/ai/providers"

const request = ai.request({
  model: openai({ apiKey }).model("gpt-5.3-codex"),
  messages,
  native: {
    contextManagement: [{ type: "compaction", compactThreshold: 200_000 }],
  },
})
const continued = Effect.gen(function* () {
  const response = yield* ai.generate(request)
  return { ...request, messages: [...request.messages, response.message, Message.user("Continue")] }
})
```

`store: false` remains the default. Keep the entire assistant message, not just its text. Compaction events become ordered `CompactionPart`s alongside text and reasoning. The conversation contains everything needed to continue; there is no separate replay object or hidden provider transcript.

A compaction part has `provider` and exactly one representation: `encrypted` for Responses, or `text` for Anthropic. Responses also preserves the optional checkpoint `id`. These fields survive message serialization without becoming visible assistant text. Sending a checkpoint to another provider or an incompatible API fails rather than silently losing context.

```ts
import { CompactionPart } from "@opencode/ai"

CompactionPart.make({ provider: "openai", id: "cmp_123", encrypted: "..." })
CompactionPart.make({ provider: "anthropic", text: "Summary of the conversation..." })
```

For Anthropic, use:

```ts
import { anthropic } from "@opencode/ai/providers"

const request = ai.request({
  model: anthropic({ apiKey }).model("claude-opus-5-5"),
  messages,
  native: {
    contextManagement: {
      edits: [
        {
          type: "compact_20260112",
          trigger: { type: "input_tokens", value: 150_000 },
          pauseAfterCompaction: true,
          instructions: "Summarize the task and decisions. Do not call tools while summarizing.",
        },
      ],
    },
  },
})
```

- The trigger is optional (provider default: 150,000 tokens), with a minimum of 50,000.
- Custom instructions replace Anthropic's default summarization instructions.
- The route adds `compact-2026-01-12` to existing beta headers, including when replaying a checkpoint without enabling new compactions.
- A pause is exposed as `response.finish.raw === "compaction"`. It occurs only if the threshold triggers compaction: `pauseAfterCompaction` does not mean "compact now". The caller explicitly issues the next request; the package never automatically resumes.
- Anthropic can return a compaction block with `content: null` when summarization fails. This becomes a compaction part with `text: null`, which is **not** a successful replacement for prior history. The package never prunes history automatically.
- `Usage` totals include all reported Anthropic `usage.iterations`, including compaction and server-side fallback. `contextTokens` separately reports the final `message` or `fallback_message` iteration's inclusive input size, when available. A compaction-only pause does not report a post-compaction context size. Raw iteration usage remains in `native`.

Provider references: [OpenAI](https://developers.openai.com/api/docs/guides/compaction), [Azure](https://learn.microsoft.com/en-us/azure/foundry/openai/how-to/responses#server-side-compaction), [Anthropic](https://platform.claude.com/docs/en/build-with-claude/compaction), [xAI](https://docs.x.ai/developers/advanced-api-usage/context-compaction).

## Caching

Prompt caching is **on by default**. Every `TextRequest` resolves to `cache: "auto"` unless the caller opts out with `cache: "none"`. Each protocol translates `CacheHint`s to its wire format (`cache_control` on Anthropic, `cachePoint` on Bedrock; OpenAI and Gemini do implicit caching server-side and don't need inline markers — auto is a no-op there).

### Auto placement

`"auto"` places up to four breakpoints — the last tool definition, the first system part, the last system part when distinct, and the final message boundary. These expose successively larger reusable prefixes for tool definitions, system instructions, and the active conversation. The rolling final-message boundary advances on every request so recent conversation prefixes remain reusable during tool loops.

Tools precede every system and conversation block in the provider prefix, so tool definitions must remain byte-stable and deterministically ordered for downstream breakpoints to remain reusable.

Requests below a provider's minimum cacheable size simply do not produce a reusable cache entry.

### Opting out

```ts
ai.request({
  model,
  system,
  prompt: "one-off question",
  cache: "none",
})
```

### Granular policy

```ts
ai.request({
  model,
  prompt: "Summarize the thread.",
  cache: {
    tools: false, // boolean
    system: true, // boolean
    messages: { tail: 2 }, // false | "latest-user-message" | "latest-assistant" | { tail: number }
    ttl: "1h", // CacheTTL: "5m", "30m", "1h", "12h", "24h", ...
  },
})
```

A key that is set replaces that placement, and `false` turns it off. A key that is left out keeps the automatic placement, so `{ tools: false }` is `"auto"` without the tool breakpoint, `{ tools: false, system: false }` caches only the conversation, and `{ ttl: "1h" }` is `"auto"` with a one-hour lifetime.

### Cache lifetime

`ttl` is a duration in models.dev's format (`<number>` followed by `ms`, `s`, `m`, `h` or `d`). It is sent to the provider as given, so use one the provider accepts. Leaving it unset keeps the provider default.

```ts
ai.request({ model, system, prompt, cache: { ttl: "1h" } })
```

| Protocol                                                                  | How `ttl` is sent                                                                          |
| ------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| Anthropic Messages family, Meta Messages                                  | `ttl` on every `cache_control` marker                                                      |
| Bedrock Converse                                                          | `ttl` on every `cachePoint`; older Claude releases that only cache for 5m drop `"1h"`      |
| OpenRouter, DigitalOcean, Alibaba Chat markers                            | `ttl` on every `cache_control` marker                                                      |
| OpenAI Responses (OpenAI, Azure, Cloudflare AI Gateway)                   | `"24h"` → `prompt_cache_retention: "24h"`; anything else → `prompt_cache_options: { ttl }` |
| Chat Completions without markers (OpenAI-compatible, Moonshot, DeepInfra) | same mapping as OpenAI Responses                                                           |

OpenAI's two fields cover different models: `prompt_cache_retention` (`"in_memory"` or `"24h"`) is the only control before GPT-5.6, and GPT-5.6+ reads `prompt_cache_options.ttl` (`"30m"` or `"12h"`). Sending `prompt_cache_options` to an older model returns a 400. `"in_memory"` is not a duration; send it with an HTTP body overlay.

### Manual hints

Inline `CacheHint` (`{ type: "ephemeral", ttl? }`) on any text / system / tool / tool-result part overrides automatic placement. The auto policy preserves manual hints, counts them against Anthropic and Bedrock's four-breakpoint limit, and only fills the remaining slots.

```ts
ai.request({
  model,
  system: [{ type: "text", text: "stable system prompt", cache: { type: "ephemeral" } }],
  prompt: "one-off question",
})
```

### Provider behavior table

| Protocol                | `cache: "auto"`                                                           |
| ----------------------- | ------------------------------------------------------------------------- |
| Anthropic Messages      | emits up to 4 `cache_control` markers (4-breakpoint cap enforced)         |
| Bedrock Converse        | emits up to 4 `cachePoint` blocks (4-breakpoint cap enforced)             |
| OpenRouter              | emits up to 4 `cache_control` markers                                     |
| OpenAI Chat / Responses | no-op (implicit caching above 1024 tokens)                                |
| Gemini                  | no-op (implicit caching on 2.5+; explicit `CachedContent` is out-of-band) |

Normalized cache usage is read back into `response.usage.cacheReadInputTokens` and `cacheWriteInputTokens` across every provider.

## Providers

A provider is a function from settings to a provider value. Settings are the connection keys (`apiKey`, `baseURL`, `headers`, `body`), the provider's own settings and its default API's provider options; any other key is a type error, and other provider options go in `native`. `Provider.SettingsOf<typeof openai>` is that type, derived from the provider. A package path's `model(modelID, settings)` takes settings as config files write them: every key it doesn't read becomes a provider option and is sent like a request's `native` (see [Provider options & HTTP overlays](#provider-options--http-overlays)). `provider.model(id)` returns a model on the provider's first language API, and `provider.model(id, { api })` picks another language API by name. `provider.image(id)`, `video`, `speech`, `transcription`, `decision` and `embedding` return a model on that kind's first API (or the one `{ api }` names). Each accessor, `model` included, exists only for the kinds the provider serves, and naming an API of another kind is a type error (an `AIError` with an `Unsupported` reason for untyped callers). The model holds its API with the host's base URL, auth and the key its `native` metadata goes under. URL settings (Amazon Bedrock's region, Google Vertex's project and location, Azure's resource) are read when the model is created, from the settings passed in or `process.env`, and a missing or invalid one throws an `AIError` with a `ProviderConfiguration` reason then. A `ConfigProvider` supplied to a request doesn't change them, and Bedrock signs with the region its URL uses. API keys and other credentials are read when each request is sent.

```ts
import { openai, cloudflareAIGateway } from "@opencode/ai/providers"

const gpt = openai({ apiKey: process.env.OPENAI_API_KEY }).model("gpt-4o-mini")
const gateway = cloudflareAIGateway({ accountId, gatewayApiKey: process.env.CLOUDFLARE_API_TOKEN }).model(
  "workers-ai/@cf/meta/llama-3.1-8b-instruct",
)
```

For a provider that needs no key, such as a local server, pass `apiKey: false`: the package skips the environment lookup and sends no auth header (Amazon Bedrock and Google Vertex keep their own auth).

Included LLM providers: OpenAI, Anthropic, Google (Gemini), Google Vertex, Amazon Bedrock (Converse and Mantle), Azure OpenAI, Alibaba, Baseten, Cerebras, Cohere, Cloudflare AI Gateway, Cloudflare Workers AI, DeepInfra, DeepSeek, DigitalOcean, Fireworks, Groq, Meta, MiniMax, Mistral, Moonshot, OpenRouter, TogetherAI, Venice, Vercel AI Gateway, xAI, Z.ai, and Z.ai Coding Plan. TypeSafe AI exposes decision models only. OpenCode serves every API format its models use (see [OpenCode](#opencode)). Generic Chat Completions, Responses, and Anthropic Messages-compatible entrypoints support custom endpoints.

Each named provider owns its module, endpoint and authentication. Providers with the same wire format share the protocol module's API:

<!-- example: providers/built-in#providers -->
```ts
// A provider is a function from settings to a provider value. Without `apiKey` it reads its environment variables
// (OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY, ...) when each request is sent.
const provider = openai()
const gpt = provider.model("gpt-4.1-mini") // the provider's default language API: Responses
const chat = provider.model("gpt-4.1-mini", { api: "chat-completions" }) // another language API by name
const claude = anthropic().model("claude-haiku-4-5")
const gemini = google().model("gemini-2.5-flash")

// A `Secret` prints as "<redacted>" from String, JSON.stringify and console.log.
const keyed = openai({ apiKey: Secret.make(process.env.OPENAI_API_KEY ?? "") }).model("gpt-4.1-mini")

// Each provider's package path exports `model(id, settings)` for hosts that load providers by name.
const fromPath = responses("gpt-4.1-mini", { headers: { "x-application": "examples" } })

// A model is a plain record: change it with a spread.
const short = { ...gpt, options: { ...gpt.options, maxTokens: 20 } }
```

`@opencode/ai/providers` exports one function per provider (`openai`, `anthropic`, `google`, `deepseek`, …). Import `Provider` from `@opencode/ai` (Promise) or `@opencode/ai/effect` (Effect). Each provider's package path (`@opencode/ai/providers/openai`) also exports its `model(modelID, settings)` (for language providers), `Settings`, option types and hosted tools. `openaiCompatible({ baseURL })` configures generic endpoints with an explicit `baseURL` (Chat Completions by default, Responses via `.model(id, { api: "responses" })`, plus images, embeddings, speech, transcription, and decisions).

### Provider entrypoints

Provider modules are available through dedicated exports from `@opencode/ai`. Each LLM entrypoint exports `model(modelID, settings)`, where `settings` contains provider configuration plus common `headers` and `body` overlays.

```ts
import { model } from "@opencode/ai/providers/openai/responses"

const selected = model("gpt-5", {
  apiKey: process.env.OPENAI_API_KEY,
  headers: { "x-application": "example" },
})
```

APIs have separate entrypoints:

- `@opencode/ai/providers/openai/chat`
- `@opencode/ai/providers/openai/responses`
- `@opencode/ai/providers/openai-compatible/responses`
- `@opencode/ai/providers/anthropic-compatible`
- `@opencode/ai/providers/google-vertex/gemini`
- `@opencode/ai/providers/google-vertex/interactions`
- `@opencode/ai/providers/google-vertex/chat`
- `@opencode/ai/providers/google-vertex/responses`
- `@opencode/ai/providers/google-vertex/messages`
- `@opencode/ai/providers/google-vertex/mistral`
- `@opencode/ai/providers/google/interactions-images`
- `@opencode/ai/providers/google-vertex/interactions-images`

OpenAI Responses has one semantic route and uses HTTP by default. Callers may send it over a pooled WebSocket instead (see [WebSocket mode](#websocket-mode)); transport policy does not change provider settings, model identity, or route identity. The provider-neutral Open Responses implementation owns the reusable WebSocket request and event contract, while each provider opts in with its own handshake and connection policy. Azure follows the same Chat/Responses split at `providers/azure/chat` and `providers/azure/responses`. Generic OpenAI-compatible Chat remains at `providers/openai-compatible`; the Responses adapter at `providers/openai-compatible/responses` uses the provider-neutral Open Responses protocol. OpenAI Responses extends that baseline with OpenAI tools, event variants, metadata, and defaults. Generic Anthropic Messages-compatible providers use `providers/anthropic-compatible`, which the named Anthropic provider composes. Google Gemini and Amazon Bedrock expose their single native API through their existing provider paths.

Vertex Gemini, Vertex Interactions, Vertex Chat, Vertex Responses, and Vertex Messages are separate API entrypoints. All accept `project`, `location`, and an optional `accessToken`; when no explicit token or auth override is supplied they lazily use Google Application Default Credentials. Vertex Gemini and Interactions instead select express mode when `apiKey` or `GOOGLE_VERTEX_API_KEY` is present (explicit `project` or `location` selects ADC over an ambient key). Vertex Chat targets MaaS models through the OpenAI-compatible Chat Completions endpoint, while Vertex Responses targets Grok models and defaults `store` to `false` as required by Vertex. `providers/google-vertex` remains the default alias for `providers/google-vertex/gemini`.

Tuned Vertex Gemini deployments use model ids shaped like `endpoints/1234567890` and require OAuth or ADC; Vertex express-mode API keys support publisher models only.

```ts
import { model } from "@opencode/ai/providers/google-vertex/gemini"

model("gemini-3.5-flash", { project: "my-project", location: "global" })
```

```ts
import { model } from "@opencode/ai/providers/google-vertex/chat"

model("deepseek-ai/deepseek-v3.2-maas", { project: "my-project", location: "global" })
```

```ts
import { model } from "@opencode/ai/providers/google-vertex/responses"

model("xai/grok-4.20-reasoning", { project: "my-project", location: "global" })
```

```ts
import { model } from "@opencode/ai/providers/google-vertex/messages"

model("claude-sonnet-4-6", { project: "my-project", location: "global" })
```

Additional provider entrypoints include:

- `@opencode/ai/providers/baseten`
- `@opencode/ai/providers/deepseek`
- `@opencode/ai/providers/fireworks`
- `@opencode/ai/providers/cloudflare-ai-gateway`
- `@opencode/ai/providers/cloudflare-workers-ai`

### Bundled models

All 33 first-class providers present in [models.dev](https://models.dev) (every built-in provider except `assemblyai`, `cartesia`, `deepgram`, and the generic `openai-compatible` and `anthropic-compatible` adapters) bundle their models.dev models across the SDK kinds and APIs they serve (chat, image, video, speech, transcription, embedding and decision). `model(id)`
— and any other kind accessor such as `image(id)` — with a bundled ID builds the model on the API models.dev
recommends for it; chat entries also populate capabilities, compatibility, `limits`, `cost` (models.dev's v2 pricing,
keys in camelCase) and `modalities`. IDs autocomplete, any string is accepted, and `provider.models` lists the bundled
IDs. Unknown IDs build on that kind's first API as before.

A second argument defines the model instead, and the bundled entry for the ID is not read: what the definition leaves
out stays unknown, and nothing is merged in. `{ api }` alone is such a definition, so it builds the model as before.
Connection settings (`apiKey`, `baseURL`, ...) are provider settings, not a definition, so they keep the bundled entry.
Package paths (`@opencode/ai/providers/<P>`'s `model`) never read it—hosts that load them bring their own catalog—except `@opencode/ai/providers/opencode`, whose `model(id, settings)` delegates to `opencode(settings).model(id)` so bundled OpenCode models still select their API and endpoint.

```ts
import { opencode } from "@opencode/ai/providers"

const bundled = opencode().model("claude-opus-5-5") // messages, limits.context 1000000
const proxied = opencode({ baseURL: "https://proxy.example.com/v1" }).model("claude-opus-5-5") // still bundled
const defined = opencode().model("claude-opus-5-5", { api: "messages", limits: { context: 200_000 } }) // only this
const fresh = opencode().model("claude-opus-6", { api: "messages" }) // not bundled yet
```

`bun run catalog [path-or-url]` (or `bun script/catalog.ts [path-or-url]`) regenerates `src/providers/catalog/*.json` and syncs the Rust copies in `packages/ai-rs/crates/opencode-ai/catalog/*.json` from models.dev's v2 catalog.

## Provider options & HTTP overlays

Request options in order of stability:

1. **Portable knobs** — `maxTokens`, `temperature`, `topP`, `topK`, `frequencyPenalty`, `presencePenalty`, `seed` and `stop`, at the top level of a text request (defined by the `GenerationOptions` schema, exported from `@opencode/ai` and `@opencode/ai/effect`), plus `reasoning?: ReasoningEffort` (`"none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"`, or any provider string). Omitting `reasoning` keeps the provider default; non-reasoning models (`capabilities.reasoning.supported === false`) ignore it. Unknown strings pass through unclamped; known values are clamped to `model.capabilities.reasoning` (searching up, then down; `"none"` clamps up on always-on models, and toggle-only / budget-only models map to enable/disable or default token budgets clamped to `[min, max]`) and lowered to the protocol's `native` field with precedence `model.options.native < reasoning < request.native`.
2. **`affinity`** — stable cache affinity, lowered by each protocol to its provider's field (OpenAI `prompt_cache_key`, xAI `x-grok-conv-id`, …).
3. **`native: { ... }`** — flat options inferred from the selected model (OpenAI `store`, Anthropic `thinking`, Gemini `thinkingConfig`, OpenRouter routing). Every API maps the keys it types to its own fields and sends any other key as written, so a parameter the API doesn't type yet still reaches the provider. A text request puts unknown keys at the top level of the body, except Gemini, which puts them in `generationConfig` with its other generation settings, and Bedrock Converse, which puts them in `additionalModelRequestFields`. A field the API maps from a typed key wins over the same field written directly, and a typed key the API has no field for, such as `reasoningSummary` on Chat Completions, isn't sent. Media routes put unknown keys where their provider takes parameters: the top level, `generationConfig`, `parameters`, the query or a multipart field. A language model's `model.api.nativeKeys` lists the keys its API types.
4. **`http: { headers, timeout, fetch, query, body, encoding, tls }`** — per-request HTTP settings. `headers` merge over the provider's, `timeout` is a limit for the whole request, `false` or `{ total, headers, chunk }`, each limit a `Duration.Input` such as `"30 seconds"` in a request from `@opencode/ai/effect` and milliseconds otherwise, and `fetch` (requests only) sends the call through your own `fetch`. `headers` defaults to 5 minutes (`300_000` ms), `chunk` defaults to 15 minutes (`900_000` ms), and `total` is unbounded by default. Pass `false` (or `Duration.infinity` in Effect) to disable a phase or the whole-request timeout; zero, negative, and non-finite values are rejected with `InvalidRequest` (matching `HttpTimeout`). `query` and `body` are last-resort serializable overlays merged into the final HTTP request. Use `body` for raw edits to the body, such as a value `native` wouldn't put where the provider expects it, or a field the API builds that you need to replace. Models and routes take the same `http` under their options, without `fetch` and with time limits in milliseconds, since both entry points share them.

API and provider defaults are overridden by request-level values for each axis.

The selected model supplies the provider-specific option type, so per-request overrides stay flat while the canonical runtime request remains provider-neutral:

<!-- example: http/overlays#native -->
```ts
const model = openai().model("gpt-4.1-mini")
// The keys this API maps from `native`. Any other key goes to the provider as written.
const mapped = model.api.nativeKeys

const answer = await ai.text({
  model,
  prompt: "Say ok.",
  native: {
    serviceTier: "default", // mapped: sent as service_tier
    prompt_cache_retention: "in_memory", // not mapped: sent as written
  },
})
```

<!-- example: http/overlays#http -->

```ts
const overlaid = await ai.text({
  model,
  prompt: "Say ok.",
  // Typed for the selected model, mapped to the provider's wire names.
  native: { serviceTier: "default", textVerbosity: "medium" },
  http: {
    headers: { "x-request-source": "examples" }, // merged over the provider's headers
    // The last word on the body, for a field nothing maps yet.
    body: { metadata: { example: "overlays" } },
  },
})
```


<!-- example: http/timeouts#timeouts -->
```ts
// In the Promise API every time is in milliseconds.
const base = openai().model("gpt-4.1-mini")
// A model default: no more than 10 seconds to the response headers.
const model = { ...base, options: { ...base.options, http: { timeout: { headers: 10_000 } } } }

// A request's own limit: the whole call, or per phase. `false` turns a limit off.
const quick = await ai.text({ model, prompt: "Say one.", http: { timeout: 30_000 } })
const phased = await ai.text({
  model,
  prompt: "Say two.",
  http: { timeout: { total: 60_000, headers: 15_000, chunk: 5_000 } },
})
```

## Providers and APIs

`Provider.make({ id, baseURL, auth, metadataKey, apis })` from `@opencode/ai` (or `@opencode/ai/effect`, where `baseURL` may also be an `Effect`) builds a provider from plain data, with its APIs grouped by kind (`language`, `image`, `speech`, `transcription`, `video`, `embedding`, `decision`); the first API of each kind is that kind's default. `requireBaseURL: true` makes every model fail without a `baseURL` setting, and `name` is how such errors name the provider. Duplicate API names throw `AIError` (`ProviderConfiguration`). `Provider.apiKey(env, { header, prefix, authToken })` is API key auth as data; with `authToken: true` a bearer `authToken` setting replaces the key. `@opencode/ai/apis` exports the built-in wire APIs by name: `ChatCompletions`, `Responses`, `Messages`, `Gemini`, `Interactions`, `Converse`, `CohereChat`, `MistralChat`, `OpenAIImages`, `OpenAIEmbeddings` and `SystemOne`. `Responses` is the provider-neutral Responses format; for OpenAI's own Responses API against another host, use `openai({ baseURL })`. `api.with({ baseURL, metadataKey, query, auth, options, compatibility, capabilities })` returns a copy with what one host changes (`baseURL` is a plain string; for an `Effect` base URL, use `Api.with(api, { baseURL })` from `@opencode/ai/effect`). A provider's `apis` show each API's `name`, `kind` and `with`; how an API encodes requests and reaches its host is internal. Every model comes from a provider and is a plain record: its `kind` (`language`, `image`, …), `id`, `provider` and the `api` it is reached through. There is no other constructor; to change one, spread it (`{ ...model, options: { ...model.options, maxTokens: 512 } }`) or ask the provider again with a definition (`provider.model(id, { limits })`). Unsupported request shapes fail during protocol lowering.

<!-- example: providers/provider-make#provider-make -->

```ts
// A provider from plain data, serving the built-in Chat Completions API against any compatible host.
const local = Provider.make({
  id: "my-openai",
  baseURL: "https://api.openai.com/v1",
  auth: Provider.apiKey("OPENAI_API_KEY"),
  apis: { language: ChatCompletions },
})
const model = local().model("gpt-4.1-mini")
model.api.nativeKeys // the `native` keys the API maps; any other key is sent as written

// `api.with` copies an API with what one host changes.
const proxied = Provider.make({
  id: "proxy",
  auth: Provider.apiKey("OPENAI_API_KEY"),
  apis: { language: ChatCompletions.with({ baseURL: "https://api.openai.com/v1" }) },
})

const answers = [
  await ai.text({ model, prompt: "Reply with the single word: one." }),
  await ai.text({ model: proxied().model("gpt-4.1-mini"), prompt: "Reply with the single word: two." }),
]
```

`Api.make({ name, kind: "language", stream })` defines a language API from one function, for a client or SDK the
package doesn't speak natively. A provider serves it like a built-in API, `with` included. `stream` gets the request
already normalized: tool namespaces flattened (definitions, past calls and results, a forced choice), chronological
system messages turned into `<system-update>` user text in place, tool updates folded into `request.tools`, and tool
schemas as given. The model is `request.model`, and `context.apiKey` is the resolved API key (the request's `apiKey`,
else the provider's key or environment variable; `undefined` for keyless or non-key auth such as AWS SigV4,
OAuth/token flows, or `authToken`). An explicit empty `apiKey: ""` still fails with `Authentication`.

From `@opencode/ai`, `stream` is an async generator of `StreamEvent`s ending in a `finish`. Its context also has a
`fetch` that behaves like `fetch`, returning every response with failed statuses included, and a `signal` that aborts
when the call is interrupted. The request's TLS, timeouts and `fetch` apply to it, and so do the caller's and the
client's middleware. Hand that `fetch` to the SDK the API wraps. `stream` may throw anything, and the package
classifies it:

1. What the call's `fetch` threw, as is or in an error's `cause` chain, keeps its own failure.
2. An `AIError` fails the call as is.
3. A thrown failed `Response` is classified like a built-in API's failed response. An SDK that reports HTTP errors
   its own way can rebuild one: `throw new Response(error.body, { status: error.status, headers: error.headers })`.
4. A runtime network `Error` with a code such as `ECONNRESET` becomes a `Network` failure.
5. Anything else fails by its message (and a provider error body when it has one).

<!-- example: providers/custom-api#custom-api -->

```ts
// A language API from one function, for a client or SDK the package doesn't speak natively. Its `fetch` goes
// through the client: timeouts, TLS and middleware apply, and failed statuses come back like `fetch`'s. `apiKey` is
// the request's key, else the provider's key or its environment variable.
const completions = Api.make({
  name: "plain-completions",
  kind: "language",
  async *stream(request, { fetch, apiKey }) {
    const response = await fetch("https://api.openai.com/v1/chat/completions", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        authorization: `Bearer ${apiKey}`,
      },
      body: JSON.stringify({
        model: request.model.id,
        messages: request.messages.map((message) => ({
          role: message.role,
          content: message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join(""),
        })),
      }),
    })
    // A failed Response thrown here is classified like a built-in API's.
    if (!response.ok) throw response
    const body = await response.json()
    yield StreamEvent.textDelta({ id: "text-0", text: body.choices[0].message.content })
    yield StreamEvent.finish({ reason: "stop" })
  },
})

const custom = Provider.make({
  id: "custom",
  auth: Provider.apiKey("OPENAI_API_KEY"),
  apis: { language: completions },
})
const answer = await ai.text({ model: custom().model("gpt-4.1-mini"), prompt: "Reply with the single word: custom." })
```

From `@opencode/ai/effect`, `stream` returns a `Stream` and sends with the `HttpClient` in its context, which goes
through the same client path. A failed status fails with the classified `AIError` as the `HttpClientError`'s cause, an
`HttpClientError` fails the call as that `AIError` or as a `Network` failure, and interruption takes the place of
`signal`.

<!-- example: providers/custom-api.effect#custom-api -->

```ts
const Completion = Schema.Struct({
  choices: Schema.Array(Schema.Struct({ message: Schema.Struct({ content: Schema.String }) })),
})

// `stream` sends with the `HttpClient` in its context, which goes through the client. `apiKey` is the request's key,
// else the provider's key or its environment variable.
const completions = Api.make({
  name: "plain-completions",
  kind: "language",
  stream: (request, { apiKey }) =>
    HttpClient.execute(
      HttpClientRequest.post("https://api.openai.com/v1/chat/completions").pipe(
        HttpClientRequest.setHeader("authorization", `Bearer ${apiKey}`),
        HttpClientRequest.bodyJsonUnsafe({
          model: request.model.id,
          messages: request.messages.map((message) => ({
            role: message.role,
            content: message.content.flatMap((part) => (part.type === "text" ? [part.text] : [])).join(""),
          })),
        }),
      ),
    ).pipe(
      Effect.flatMap(HttpClientResponse.schemaBodyJson(Completion)),
      Effect.map((body) =>
        Stream.make(
          StreamEvent.textDelta({ id: "text-0", text: body.choices[0].message.content }),
          StreamEvent.finish({ reason: "stop" }),
        ),
      ),
      // A body that doesn't decode is the provider's fault, not a transport failure.
      Effect.catchTag("SchemaError", (error) =>
        Effect.fail(new AIError({ reason: new AIError.InvalidOutput({ message: error.message }) })),
      ),
      Stream.unwrap,
    ),
})

const custom = Provider.make({ id: "custom", auth: Provider.apiKey("OPENAI_API_KEY"), apis: { language: completions } })

export const program = ai.text({ model: custom().model("gpt-4.1-mini"), prompt: "Reply with the single word: custom." })
```

`StreamEvent.toolCallText` builds a tool call from JSON text, and `Media.fromToolFile` reads a tool-result file as an
asset.

## Effect

This package is built on Effect. Public methods in `@opencode/ai/effect` return `Effect` or `Stream`; provide `AI.layerFetch` (or `AI.layerWith(http)`) for every modality, and build models with the providers from `@opencode/ai/providers`. Runnable examples of every API, Promise and Effect side by side, are in [`examples/`](examples/README.md); `examples/tutorial.ts` is a longer walkthrough.

## See also

- `AGENTS.md` — contributor guide: package principles, code style and tests
- `examples/` — runnable examples of every API, run offline in `test/examples.test.ts`; blocks marked `<!-- example: ... -->` in this README come from their regions (`bun script/examples.ts readme`)
- `examples/tutorial.ts` — runnable end-to-end walkthrough (`bun examples/tutorial.ts <example>`)
- `test/provider/*.test.ts` — fixture-first protocol tests; `*.recorded.test.ts` files cover live cassettes
