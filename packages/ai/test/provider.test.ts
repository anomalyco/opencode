import { describe, expect } from "bun:test"
import { ConfigProvider, Effect, Layer, Stream } from "effect"
import { HttpClientRequest } from "effect/http"
import { Api } from "../src/api.js"
import {
  AI,
  ai,
  DecisionModel,
  ImageModel,
  LanguageModel,
  ProviderConfigurationError,
  StreamEvent,
} from "../src/effect.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAIImages } from "../src/protocols/openai-images.js"
import { OpenAIResponses } from "../src/protocols/openai-responses.js"
import { SystemOne } from "../src/protocols/system-one.js"
import { XAIResponses } from "../src/protocols/xai-responses.js"
import { Provider } from "../src/provider.js"
import { AmazonBedrock } from "../src/providers/amazon-bedrock.js"
import { GoogleVertex } from "../src/providers/google-vertex.js"
import { OpenAI } from "../src/providers/openai.js"
import { XAI } from "../src/providers/xai.js"
import { compileRequest } from "../src/route/client.js"
import { it } from "./lib/effect.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"

const local = Provider.make({
  id: "local",
  baseURL: "https://local.test/v1",
  auth: Provider.apiKey("LOCAL_API_KEY"),
  apis: {
    language: [OpenAIChat.api, OpenAIResponses.api.with({ baseURL: "https://responses.test/v1", metadataKey: "open" })],
    image: OpenAIImages.api,
    decision: SystemOne.api,
  },
})

const withEnv = (env: Record<string, string>) => Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env })))

// Every request is answered with a 400, so a case only reads what was sent.
const sent = (effect: Effect.Effect<unknown, unknown, AI.Service>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* effect.pipe(
      Effect.exit,
      Effect.provide(
        AI.executorLayer.pipe(
          Layer.provide(
            dynamicResponse((input) => observe(calls, input).pipe(Effect.as(input.respond("{}", { status: 400 })))),
          ),
        ),
      ),
    )
    return calls
  })

describe("Provider.make", () => {
  it.effect("builds models on the first language API unless one is named", () =>
    Effect.sync(() => {
      const provider = local()
      expect(String(provider.id)).toBe("local")
      const chat = provider.model("m")
      expect(chat).toBeInstanceOf(LanguageModel)
      expect(chat.api.name).toBe("chat-completions")
      expect(chat.api.baseURL).toBe("https://local.test/v1")
      expect(chat.api.metadataKey).toBe("local")
      const responses = provider.model("m", { api: "responses" })
      expect(responses.api.baseURL).toBe("https://responses.test/v1")
      expect(responses.api.metadataKey).toBe("open")
      expect(provider.model("m", { api: "openai-images" })).toBeInstanceOf(ImageModel)
      expect(provider.model("m", { api: "system-one" })).toBeInstanceOf(DecisionModel)
    }),
  )

  it.effect("sends connection settings and provider options", () =>
    Effect.gen(function* () {
      const model = local({
        apiKey: "fixture",
        baseURL: "https://override.test/v1",
        headers: { "x-source": "test" },
        body: { extra: true },
        providerOptions: { user: "someone", query: { v: "2" } },
      }).model("m", { api: "responses" })
      expect(model.api.baseURL).toBe("https://override.test/v1")
      expect(model.options).toMatchObject({
        http: { headers: { "x-source": "test" }, body: { extra: true } },
        // As before, `query` is not a connection setting.
        providerOptions: { user: "someone", query: { v: "2" } },
      })
      const calls = yield* sent(ai.generate(ai.request({ model, prompt: "hi" })))
      expect(calls[0]?.url).toBe("https://override.test/v1/responses")
      expect(calls[0]?.headers.get("authorization")).toBe("Bearer fixture")
      expect(calls[0]?.headers.get("x-source")).toBe("test")
    }),
  )

  it.effect("sends every other package settings key as a provider option", () =>
    Effect.sync(() => {
      const model = Provider.entrypoint(local)("m", { user: "someone", providerOptions: { query: { v: "2" } } })
      expect(model.options).toMatchObject({ providerOptions: { user: "someone", query: { v: "2" } } })
    }),
  )

  it.effect("reads the API key from the environment when a request is sent", () =>
    Effect.gen(function* () {
      const model = local().model("m")
      const fromEnv = yield* sent(ai.generate(ai.request({ model, prompt: "hi" }))).pipe(
        withEnv({ LOCAL_API_KEY: "from-env" }),
      )
      expect(fromEnv[0]?.headers.get("authorization")).toBe("Bearer from-env")
      const keyless = yield* sent(ai.generate(ai.request({ model: local({ apiKey: false }).model("m"), prompt: "hi" })))
      expect(keyless[0]?.headers.get("authorization")).toBeNull()
      const missing = yield* ai
        .generate(ai.request({ model, prompt: "hi" }))
        .pipe(
          withEnv({}),
          Effect.provide(AI.executorLayer.pipe(Layer.provide(dynamicResponse(() => Effect.die("no request"))))),
          Effect.flip,
        )
      expect(missing.reason).toMatchObject({ _tag: "Authentication", message: "LOCAL_API_KEY is not set" })
    }),
  )

  it.effect("carries an API's compaction operations into its models", () =>
    Effect.sync(() => {
      expect(OpenAI.openai().model("gpt-5.4").api.compact).toBe(OpenAIResponses.api.compact)
      expect(XAI.xai().model("grok-4.3").api.compact?.endpoint).toBe(XAIResponses.compact)
      expect(local().model("m").api.compact).toBeUndefined()
    }),
  )

  it.effect("names a model's API in errors", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .compact(ai.request({ model: local().model("m"), prompt: "hi" }) as never)
        .pipe(
          Effect.provide(AI.executorLayer.pipe(Layer.provide(dynamicResponse(() => Effect.die("no request"))))),
          Effect.flip,
        )
      expect(error.message).toBe("local/chat-completions does not support explicit compaction")
    }),
  )
})

describe("cloud providers", () => {
  it.effect("read the region when a request is sent", () =>
    Effect.gen(function* () {
      const model = AmazonBedrock.amazonBedrock({ apiKey: "k" }).model("m")
      expect(typeof model.api.baseURL).not.toBe("string")
      const resolved = yield* Api.resolveBaseURL(model).pipe(withEnv({ AWS_REGION: "eu-west-3" }))
      expect(resolved.baseURL).toBe("https://bedrock-runtime.eu-west-3.amazonaws.com")
      expect((yield* Api.resolveBaseURL(model).pipe(withEnv({}))).baseURL).toBe(
        "https://bedrock-runtime.us-east-1.amazonaws.com",
      )
      expect(AmazonBedrock.amazonBedrock({ apiKey: "k", region: "ap-south-1" }).model("m").api.baseURL).toBe(
        "https://bedrock-runtime.ap-south-1.amazonaws.com",
      )
    }),
  )

  it.effect("surface bad settings as typed errors, not throws", () =>
    Effect.gen(function* () {
      const model = AmazonBedrock.amazonBedrock({ apiKey: "k", auth: "sigv4" }).model("m", { api: "responses" })
      const error = yield* Api.resolveBaseURL(model).pipe(Effect.flip)
      expect(error).toBeInstanceOf(ProviderConfigurationError)
      expect(error.message).toBe("Amazon Bedrock Mantle SigV4 auth does not accept apiKey")
      const request = yield* compileRequest(ai.request({ model, prompt: "hi" })).pipe(Effect.flip)
      expect(request.reason).toMatchObject({
        _tag: "InvalidRequest",
        message: "Amazon Bedrock Mantle SigV4 auth does not accept apiKey",
      })
    }),
  )

  it.effect("read Google Vertex's project and location from the environment", () =>
    Effect.gen(function* () {
      const model = GoogleVertex.googleVertex({ accessToken: "t" }).model("gemini-3.5-flash")
      const resolved = yield* Api.resolveBaseURL(model).pipe(
        withEnv({ GOOGLE_CLOUD_PROJECT: "env-project", GOOGLE_CLOUD_LOCATION: "us-east5" }),
      )
      expect(resolved.baseURL).toBe(
        "https://us-east5-aiplatform.googleapis.com/v1beta1/projects/env-project/locations/us-east5/publishers/google",
      )
      const tuned = yield* Api.resolveBaseURL(
        GoogleVertex.googleVertex({ accessToken: "t", project: "p", location: "global" }).model("endpoints/42"),
      )
      expect(tuned.baseURL).toBe("https://aiplatform.googleapis.com/v1beta1/projects/p/locations/global")
    }),
  )
})

describe("Api.make on a provider", () => {
  it.effect("streams a custom API's events", () =>
    Effect.gen(function* () {
      const echo = Provider.make({
        id: "echo",
        apis: {
          language: Api.make({
            name: "echo",
            kind: "language",
            stream: () => Stream.make({ type: "finish", reason: "stop" } as const),
          }),
        },
      })
      const response = yield* ai
        .generate(ai.request({ model: echo().model("m"), prompt: "hi" }))
        .pipe(Effect.provide(AI.executorLayer.pipe(Layer.provide(dynamicResponse(() => Effect.die("no request"))))))
      expect(response.finish.reason).toBe("stop")
    }),
  )

  // Sends one request to the provider's host and one elsewhere, and answers with what the first sent.
  const relay = Provider.make({
    id: "relay",
    baseURL: "https://relay.test/v1",
    auth: Provider.apiKey("RELAY_API_KEY"),
    apis: {
      language: Api.make({
        name: "relay",
        kind: "language",
        stream: (_request, _model, options) =>
          Stream.unwrap(
            Effect.gen(function* () {
              const own = yield* options.execute(
                HttpClientRequest.post(`${options.baseURL}/answer`).pipe(HttpClientRequest.bodyText("hi")),
              )
              yield* options.execute(HttpClientRequest.get("https://media.test/image.png"))
              return Stream.make(
                StreamEvent.textDelta({ id: "text-0", text: yield* own.text.pipe(Effect.orDie) }),
                StreamEvent.finish({ reason: "stop" }),
              )
            }),
          ),
      }),
    },
  })

  const relayed = (model: LanguageModel) =>
    Effect.gen(function* () {
      const calls: Array<Call> = []
      const text = yield* ai
        .text({ model, prompt: "hi" })
        .pipe(
          Effect.provide(
            dynamicResponse((input) => observe(calls, input).pipe(Effect.map(({ call }) => input.respond(call.url)))),
          ),
        )
      return { text, calls }
    })

  it.effect("sends a custom API's requests to the provider's base URL with its auth and headers", () =>
    Effect.gen(function* () {
      const result = yield* relayed(relay({ apiKey: "secret", headers: { "x-custom": "1" } }).model("m"))
      expect(result.text).toBe("https://relay.test/v1/answer")
      expect(
        result.calls.map((call) => [call.url, call.headers.get("authorization"), call.headers.get("x-custom")]),
      ).toEqual([
        ["https://relay.test/v1/answer", "Bearer secret", "1"],
        ["https://media.test/image.png", null, null],
      ])
    }),
  )

  it.effect("lets a custom API's base URL come from settings", () =>
    Effect.gen(function* () {
      const result = yield* relayed(relay({ apiKey: "secret", baseURL: "https://proxy.test" }).model("m"))
      expect(result.calls.map((call) => [call.url, call.headers.get("authorization")])).toEqual([
        ["https://proxy.test/answer", "Bearer secret"],
        ["https://media.test/image.png", null],
      ])
    }),
  )

  it.effect("fails a custom API's call when the provider's key is missing", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .text({ model: relay().model("m"), prompt: "hi" })
        .pipe(Effect.flip, withEnv({}), Effect.provide(dynamicResponse(() => Effect.die("no request"))))
      expect(error.reason._tag).toBe("Authentication")
    }),
  )

  it.effect("sends a custom API's requests without auth or headers when the provider has no base URL", () =>
    Effect.gen(function* () {
      const unscoped = Provider.make({
        id: "unscoped",
        auth: Provider.apiKey("UNSCOPED_API_KEY"),
        apis: {
          language: Api.make({
            name: "unscoped",
            kind: "language",
            stream: (_request, _model, options) =>
              Stream.unwrap(
                options
                  .execute(HttpClientRequest.get("https://unscoped.test/answer"))
                  .pipe(Effect.as(Stream.make(StreamEvent.finish({ reason: "stop" })))),
              ),
          }),
        },
      })
      const calls: Array<Call> = []
      yield* ai
        .text({ model: unscoped({ apiKey: "secret", headers: { "x-custom": "1" } }).model("m"), prompt: "hi" })
        .pipe(
          Effect.exit,
          Effect.provide(
            dynamicResponse((input) => observe(calls, input).pipe(Effect.map(({ call }) => input.respond(call.url)))),
          ),
        )
      expect(calls.map((call) => [call.url, call.headers.get("authorization"), call.headers.get("x-custom")])).toEqual([
        ["https://unscoped.test/answer", null, null],
      ])
    }),
  )

  it.effect("resolves a custom API with no base URL", () =>
    Effect.gen(function* () {
      const keyless = Provider.make({
        id: "keyless",
        apis: { language: Api.make({ name: "keyless", kind: "language", stream: () => Stream.empty }) },
      })
      const api = yield* Api.resolveBaseURL(keyless().model("m"))
      expect(api.baseURL).toBeUndefined()
    }),
  )
})
