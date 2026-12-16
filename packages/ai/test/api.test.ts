import { describe, expect } from "bun:test"
import { ConfigProvider, Effect, Stream } from "effect"
import { Headers, HttpClient, HttpClientRequest } from "effect/http"
import { Api } from "../src/api.js"
import { ai, Provider, Secret, StreamEvent } from "../src/effect.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { BedrockAuth } from "../src/protocols/utils/bedrock-auth.js"
import { Auth } from "../src/route/auth.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"
import { deltaChunk, usageChunk } from "./lib/openai-chunks.js"
import { protocolStream } from "./lib/response.js"
import { sseEvents } from "./lib/sse.js"
import { languageModel } from "./lib/model.js"

const ChatCompletions = OpenAIChat.api

const host = { baseURL: "https://api.deepseek.com/v1", auth: Auth.bearer("fixture"), metadataKey: "deepseek" }

const response = sseEvents(
  deltaChunk({ role: "assistant", content: "Hello!" }),
  deltaChunk({}, "stop"),
  usageChunk({ prompt_tokens: 5, completion_tokens: 2, total_tokens: 7 }),
)

const send = (request: ReturnType<typeof ai.request>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* ai
      .stream(request)
      .pipe(
        Stream.runCollect,
        Effect.provide(
          dynamicResponse((input) =>
            observe(calls, input).pipe(
              Effect.map(() => input.respond(response, { headers: { "content-type": "text/event-stream" } })),
            ),
          ),
        ),
      )
    // Trace headers differ per request.
    return calls.map((call) => ({
      ...call,
      headers: Object.fromEntries(
        [...call.headers.entries()].filter(([name]) => name !== "b3" && name !== "traceparent"),
      ),
    }))
  })

const model = (api: Api.Language) => languageModel({ id: "deepseek-chat", provider: "deepseek", api })

describe("Api.with", () => {
  it.effect("returns a copy that sends to the host it names", () =>
    Effect.gen(function* () {
      const api = ChatCompletions.with(host)
      expect(ChatCompletions.baseURL).toBeUndefined()
      expect(api).not.toBe(ChatCompletions)
      expect(api.protocol).toBe(ChatCompletions.protocol)
      const calls = yield* send(ai.request({ model: model(api), prompt: "hi" }))
      expect(calls[0]?.url).toBe("https://api.deepseek.com/v1/chat/completions")
      expect(calls[0]?.headers).toMatchObject({ authorization: "Bearer fixture" })
    }),
  )

  it.effect("merges capabilities, compatibility and options over the API's", () =>
    Effect.sync(() => {
      const api = { ...ChatCompletions, capabilities: { store: false, tools: { strict: true } } }
        .with({ capabilities: { tools: { choice: ["auto"] } }, compatibility: { maxTokensField: "max_tokens" } })
        .with({ compatibility: { reasoningField: "reasoning" }, options: { native: { a: 1 } } })
        .with({ options: (modelID) => ({ native: { b: modelID } }) })
      expect(api.capabilities).toEqual({ store: false, tools: { strict: true, choice: ["auto"] } })
      expect(api.compatibility).toEqual({ maxTokensField: "max_tokens", reasoningField: "reasoning" })
      expect(languageModel({ id: "m", provider: "p", api }).options).toEqual({ native: { a: 1, b: "m" } })
    }),
  )

  it.effect("sends the API's query and headers", () =>
    Effect.gen(function* () {
      const api = { ...ChatCompletions, headers: () => ({ "x-version": "1" }) }.with({ ...host, query: { v: "2" } })
      const calls = yield* send(ai.request({ model: model(api), prompt: "hi" }))
      expect(calls[0]?.url).toBe("https://api.deepseek.com/v1/chat/completions?v=2")
      expect(calls[0]?.headers).toMatchObject({ "x-version": "1" })
    }),
  )

  it.effect("merges query params and ignores explicit undefined fields across chained with calls", () =>
    Effect.gen(function* () {
      const base = ChatCompletions.with({ ...host, query: { "api-version": "2025-01-01" } })
      const chained = base.with({ query: { trace: "1" } }).with({ baseURL: undefined, metadataKey: "custom" })
      const calls = yield* send(ai.request({ model: model(chained), prompt: "hi" }))
      expect(calls[0]?.url).toBe("https://api.deepseek.com/v1/chat/completions?api-version=2025-01-01&trace=1")
      expect(chained.baseURL).toBe(host.baseURL)
      expect(chained.metadataKey).toBe("custom")
    }),
  )

  it.effect("reads an effect base URL when the request is sent and fails on bad settings", () =>
    Effect.gen(function* () {
      const lazy = ChatCompletions.with({ ...host, baseURL: Effect.succeed("https://lazy.test/v1") })
      expect((yield* send(ai.request({ model: model(lazy), prompt: "hi" })))[0]?.url).toBe(
        "https://lazy.test/v1/chat/completions",
      )
      const missing = yield* compileRequest(ai.request({ model: model(ChatCompletions), prompt: "hi" })).pipe(
        Effect.flip,
      )
      expect(missing.reason).toMatchObject({
        _tag: "InvalidRequest",
        message: "deepseek/chat-completions needs a baseURL",
      })
    }),
  )
})

describe("Api variants", () => {
  it.effect("a spread keeps the parent's codec and changes only what it names", () =>
    Effect.gen(function* () {
      const Variant = { ...ChatCompletions, name: "chat-v2" as const, path: "/v2/chat" }
      expect(Variant.protocol).toBe(ChatCompletions.protocol)
      expect(Variant.transport).toBe(ChatCompletions.transport)
      const compiled = yield* compileRequest(ai.request({ model: model(Variant.with(host)), prompt: "hi" }))
      expect(compiled.api).toBe("chat-v2")
      expect(compiled.body).toEqual(
        (yield* compileRequest(ai.request({ model: model(ChatCompletions.with(host)), prompt: "hi" }))).body,
      )
      expect((yield* send(ai.request({ model: model(Variant.with(host)), prompt: "hi" })))[0]?.url).toBe(
        "https://api.deepseek.com/v1/v2/chat",
      )
    }),
  )

  it.effect("framing builds the same HTTP transport", () =>
    Effect.gen(function* () {
      const framed = Api.http({
        name: "chat-completions",
        kind: "language",
        protocol: OpenAIChat.protocol,
        path: OpenAIChat.PATH,
        framing: OpenAIChat.framing,
      })
      const request = (api: Api.Language) =>
        ai.request({ model: model(api.with(host)), prompt: "Reply with exactly: Hello!" })
      expect(yield* send(request(framed))).toEqual(yield* send(request(ChatCompletions)))
    }),
  )
})

describe("Api.make", () => {
  const echo = Api.make({
    name: "echo",
    kind: "language",
    stream: (request) =>
      Stream.make(
        StreamEvent.textDelta({
          id: "text-0",
          text: `${request.model.id}:${request.messages.length}`,
        }),
        StreamEvent.finish({ reason: "stop" }),
      ),
  })
  const model = languageModel({ id: "echo-1", provider: "local", api: echo })

  it.effect("streams the function's events", () =>
    Effect.gen(function* () {
      const events = yield* protocolStream(ai.request({ model, prompt: "hi", includeRaw: true })).pipe(
        Stream.runCollect,
        Effect.provide(dynamicResponse(() => Effect.die("custom APIs send no HTTP"))),
      )
      expect(Array.from(events)).toEqual([
        StreamEvent.textDelta({ id: "text-0", text: "echo-1:1" }),
        StreamEvent.finish({ reason: "stop" }),
      ])
    }),
  )

  it.effect("sends the function's HttpClient requests through the executor with the caller's middleware", () =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const fetching = languageModel({
        id: "m",
        provider: "local",
        api: Api.make({
          name: "fetching",
          kind: "language",
          // The README's example.
          stream: (request) =>
            HttpClient.execute(
              HttpClientRequest.post("https://echo.example/v1/answer").pipe(
                HttpClientRequest.bodyJsonUnsafe({ model: request.model.id, messages: request.messages.length }),
              ),
            ).pipe(
              Effect.flatMap((response) => response.text),
              Effect.map((text) =>
                Stream.make(StreamEvent.textDelta({ id: "text-0", text }), StreamEvent.finish({ reason: "stop" })),
              ),
              Stream.unwrap,
            ),
        }),
      })
      const events = yield* ai
        .stream(ai.request({ model: fetching, prompt: "hi" }), {
          http: (request, handler) => handler(HttpClientRequest.setHeader(request, "x-middleware", "applied")),
        })
        .pipe(
          Stream.runCollect,
          Effect.provide(
            dynamicResponse((input) =>
              observe(calls, input).pipe(
                Effect.map(({ call }) => input.respond(`${call.headers.get("x-middleware")} ${call.body}`)),
              ),
            ),
          ),
        )
      expect(calls.map((call) => call.url)).toEqual(["https://echo.example/v1/answer"])
      expect(Array.from(events)[0]).toMatchObject({ text: 'applied {"model":"m","messages":1}' })
    }),
  )

  it.effect("fails a failed status with the classified AIError the HttpClientError carries", () =>
    Effect.gen(function* () {
      const causes: Array<unknown> = []
      const limited = languageModel({
        id: "m",
        provider: "local",
        api: Api.make({
          name: "limited",
          kind: "language",
          stream: () =>
            Stream.fromEffect(
              HttpClient.get("https://custom.test/v1/answer").pipe(
                Effect.tapError((error) => Effect.sync(() => causes.push(error.reason.cause))),
              ),
            ).pipe(Stream.flatMap(() => Stream.make(StreamEvent.finish({ reason: "stop" })))),
        }),
      })
      const error = yield* ai.stream(ai.request({ model: limited, prompt: "hi" })).pipe(
        Stream.runCollect,
        Effect.flip,
        Effect.provide(
          dynamicResponse((input) =>
            Effect.succeed(
              input.respond(JSON.stringify({ error: { message: "Slow down" } }), {
                status: 429,
                headers: { "retry-after": "2" },
              }),
            ),
          ),
        ),
      )
      expect(error.reason).toMatchObject({ _tag: "RateLimit", message: "Slow down", retryAfterMs: 2000 })
      expect(causes).toEqual([error])
    }),
  )
  it.effect("compiles with the API's name and the whole request as body", () =>
    Effect.gen(function* () {
      const compiled = yield* compileRequest(ai.request({ model, prompt: "hi" }))
      expect(compiled.api).toBe("echo")
      expect(compiled.protocol).toBe("echo")
      // A provider names the API's metadata key after itself when the API sets none.
      expect(compiled.model.api.metadataKey).toBe("local")
      expect(compiled.body).toMatchObject({ messages: [{ role: "user" }] })
    }),
  )

  it.effect("fails when the function's stream ends without finishing", () =>
    Effect.gen(function* () {
      const unfinished = languageModel({
        id: "m",
        provider: "local",
        api: Api.make({
          name: "unfinished",
          kind: "language",
          stream: () => Stream.make(StreamEvent.textDelta({ id: "t", text: "x" })),
        }),
      })
      const error = yield* ai
        .stream(ai.request({ model: unfinished, prompt: "hi" }))
        .pipe(
          Stream.runCollect,
          Effect.flip,
          Effect.provide(dynamicResponse(() => Effect.die("custom APIs send no HTTP"))),
        )
      expect(error.reason).toMatchObject({ _tag: "Provider", problem: "incomplete-stream" })
    }),
  )

  describe("context.apiKey", () => {
    const capture = Api.make({
      name: "capture",
      kind: "language",
      stream: (_request, context) =>
        Stream.make(
          ...(context.apiKey === undefined ? [] : [StreamEvent.textDelta({ id: "t", text: context.apiKey })]),
          StreamEvent.finish({ reason: "stop" }),
        ),
    })
    const bare = Provider.make({ id: "bare", apis: { language: capture } })
    const keyed = Provider.make({
      id: "keyed",
      auth: Provider.apiKey(["CUSTOM_PRIMARY_KEY", "CUSTOM_FALLBACK_KEY"], { authToken: true }),
      apis: { language: capture },
    })
    const readKey = (request: ReturnType<typeof ai.request>, env: Record<string, string> = {}) =>
      ai.generate(request).pipe(
        Effect.map((response) => {
          const first = response.message.content[0]
          return first?.type === "text" ? first.text : undefined
        }),
        Effect.provide(dynamicResponse(() => Effect.die("custom APIs send no HTTP"))),
        Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env }))),
      )

    it.effect("passes provider-level keys, Secret values, and per-request overrides", () =>
      Effect.gen(function* () {
        expect(yield* readKey(ai.request({ model: bare({ apiKey: "sk-bare" }).model("m"), prompt: "hi" }))).toBe(
          "sk-bare",
        )
        expect(yield* readKey(ai.request({ model: keyed({ apiKey: "sk-keyed" }).model("m"), prompt: "hi" }))).toBe(
          "sk-keyed",
        )
        expect(
          yield* readKey(ai.request({ model: keyed({ apiKey: Secret.make("sk-secret") }).model("m"), prompt: "hi" })),
        ).toBe("sk-secret")
        expect(
          yield* readKey(
            ai.request({ model: keyed({ apiKey: "sk-provider" }).model("m"), prompt: "hi", apiKey: "sk-request" }),
          ),
        ).toBe("sk-request")
        expect(
          yield* readKey(
            ai.request({
              model: keyed({ apiKey: "sk-provider" }).model("m"),
              prompt: "hi",
              apiKey: Secret.make("sk-request-secret"),
            }),
          ),
        ).toBe("sk-request-secret")
      }),
    )

    it.effect("reads env defaults and passes undefined when unset", () =>
      Effect.gen(function* () {
        expect(
          yield* readKey(ai.request({ model: keyed().model("m"), prompt: "hi" }), { CUSTOM_FALLBACK_KEY: "sk-env" }),
        ).toBe("sk-env")
        expect(yield* readKey(ai.request({ model: keyed().model("m"), prompt: "hi" }))).toBeUndefined()
      }),
    )

    it.effect("fails with Authentication on an empty or redacted explicit key", () =>
      Effect.gen(function* () {
        const emptyModel = { ...bare().model("m"), auth: { type: "key" as const, key: Secret.make("") } }
        const emptyExplicit = yield* readKey(ai.request({ model: emptyModel, prompt: "hi" })).pipe(Effect.flip)
        expect(emptyExplicit.reason._tag).toBe("Authentication")

        const redactedExplicit = yield* readKey(
          ai.request({ model: keyed({ apiKey: "<redacted>" }).model("m"), prompt: "hi" }),
        ).pipe(Effect.flip)
        expect(redactedExplicit.reason._tag).toBe("Authentication")

        const emptyRequest = yield* readKey(
          ai.request({ model: keyed({ apiKey: "sk-provider" }).model("m"), prompt: "hi", apiKey: "" }),
        ).pipe(Effect.flip)
        expect(emptyRequest.reason._tag).toBe("Authentication")

        const redactedRequest = yield* readKey(
          ai.request({ model: keyed({ apiKey: "sk-provider" }).model("m"), prompt: "hi", apiKey: "<redacted>" }),
        ).pipe(Effect.flip)
        expect(redactedRequest.reason._tag).toBe("Authentication")
      }),
    )

    it.effect("leaves keyless and non-key auth undefined", () =>
      Effect.gen(function* () {
        const sigv4 = Provider.make({
          id: "sigv4",
          apis: {
            language: capture.with({
              auth: BedrockAuth.auth(
                { credentials: { accessKeyId: "AKIA", secretAccessKey: "secret" }, region: "us-east-1" },
                { mode: "sigv4" },
              ),
            }),
          },
        })
        const oauth = Provider.make({
          id: "oauth",
          apis: {
            language: capture.with({
              auth: Auth.custom((input) => Effect.succeed(Headers.set(input.headers, "authorization", "Bearer tok"))),
            }),
          },
        })
        expect(yield* readKey(ai.request({ model: bare().model("m"), prompt: "hi" }))).toBeUndefined()
        expect(yield* readKey(ai.request({ model: keyed({ apiKey: false }).model("m"), prompt: "hi" }))).toBeUndefined()
        expect(
          yield* readKey(
            ai.request({
              model: keyed({ authToken: "bearer-token" } as Provider.Settings & Provider.AuthTokenSettings).model("m"),
              prompt: "hi",
            }),
          ),
        ).toBeUndefined()
        expect(
          yield* readKey(ai.request({ model: sigv4({ apiKey: "sk-ignored" }).model("m"), prompt: "hi" })),
        ).toBeUndefined()
        expect(
          yield* readKey(ai.request({ model: oauth({ apiKey: "sk-ignored" }).model("m"), prompt: "hi" })),
        ).toBeUndefined()
      }),
    )
  })
})
