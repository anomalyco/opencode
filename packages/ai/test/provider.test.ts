import { internal } from "../src/api-internal.js"
import { describe, expect } from "bun:test"
import { ConfigProvider, Effect, Layer, Stream } from "effect"
import { Api } from "../src/api.js"
import { AI, ai, AIError } from "../src/effect.js"
import { OpenAIChat } from "../src/protocols/openai-chat.js"
import { OpenAIImages } from "../src/protocols/openai-images.js"
import { OpenAIResponses } from "../src/protocols/openai-responses.js"
import { SystemOne } from "../src/protocols/system-one.js"
import { XAIResponses } from "../src/protocols/xai-responses.js"
import { Provider } from "../src/provider.js"
import { AmazonBedrock } from "../src/providers/amazon-bedrock.js"
import { Anthropic } from "../src/providers/anthropic.js"
import { AnthropicCompatible } from "../src/providers/anthropic-compatible.js"
import { Google } from "../src/providers/google.js"
import { Secret } from "../src/secret.js"
import { GoogleVertex } from "../src/providers/google-vertex.js"
import { OpenAI } from "../src/providers/openai.js"
import { XAI } from "../src/providers/xai.js"
import { it } from "./lib/effect.js"
import { inProcessEnv } from "./lib/env.js"
import { dynamicResponse, observe, type Call } from "./lib/http.js"

const localInput = {
  id: "local",
  baseURL: "https://local.test/v1",
  auth: Provider.apiKey("LOCAL_API_KEY"),
  apis: {
    language: [OpenAIChat.api, OpenAIResponses.api.with({ baseURL: "https://responses.test/v1", metadataKey: "open" })],
    image: OpenAIImages.api,
    decision: SystemOne.api,
  },
} as const

const local = Provider.make(localInput)

const thrown = (make: () => unknown) => {
  try {
    make()
  } catch (error) {
    return error
  }
  throw new Error("expected a throw")
}

const withEnv = (env: Record<string, string>) => Effect.provide(ConfigProvider.layer(ConfigProvider.fromEnv({ env })))

// Every request is answered with a 400, so a case only reads what was sent.
const sent = (effect: Effect.Effect<unknown, unknown, AI.Service>) =>
  Effect.gen(function* () {
    const calls: Array<Call> = []
    yield* effect.pipe(
      Effect.exit,
      Effect.provide(
        AI.layer.pipe(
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
      expect(chat.kind).toBe("language")
      expect(chat.api.name).toBe("chat-completions")
      expect(chat.api.baseURL).toBe("https://local.test/v1")
      expect(chat.api.metadataKey).toBe("local")
      const responses = provider.model("m", { api: "responses" })
      expect(responses.api.baseURL).toBe("https://responses.test/v1")
      expect(responses.api.metadataKey).toBe("open")
      expect(provider.image("m", { api: "openai-images" }).kind).toBe("image")
      expect(provider.decision("m", { api: "system-one" }).kind).toBe("decision")
    }),
  )

  it.effect("rejects duplicate API names eagerly when defining a provider", () =>
    Effect.sync(() => {
      const sameKind = thrown(() =>
        Provider.make({ id: "dup", apis: { language: [OpenAIChat.api, OpenAIChat.api] } }),
      )
      expect(sameKind).toBeInstanceOf(AIError)
      expect((sameKind as AIError).reason).toBeInstanceOf(AIError.ProviderConfiguration)
      expect((sameKind as AIError).message).toBe('dup defines duplicate API name "chat-completions"')

      const crossKind = thrown(() =>
        Provider.make({
          id: "dup",
          apis: {
            language: Api.make({
              name: "shared",
              kind: "language",
              stream: () => Stream.make({ type: "finish", reason: "stop" } as const),
            }),
            image: OpenAIImages.api,
            // Force a same-name second API of another kind to prove uniqueness holds across kinds too.
            decision: { ...SystemOne.api, name: "shared" },
          },
        }),
      )
      expect(crossKind).toBeInstanceOf(AIError)
      expect((crossKind as AIError).reason).toBeInstanceOf(AIError.ProviderConfiguration)
      expect((crossKind as AIError).message).toBe('dup defines duplicate API name "shared"')
    }),
  )

  it.effect("fails with an AIError instead of building a model on another kind's API", () =>
    Effect.sync(() => {
      // Untyped callers, such as JavaScript or config, can still name an API of another kind.
      const model = local().model as (modelID: string, definition: { readonly api: string }) => unknown
      const error = (() => {
        try {
          return model("m", { api: "openai-images" })
        } catch (error) {
          return error
        }
      })()
      expect(error).toBeInstanceOf(AIError)
      expect((error as AIError).reason).toBeInstanceOf(AIError.Unsupported)
      expect((error as AIError).message).toBe("local serves no language API named openai-images")
    }),
  )

  it.effect("sends connection settings and provider options", () =>
    Effect.gen(function* () {
      const model = local({
        apiKey: "fixture",
        baseURL: "https://override.test/v1",
        headers: { "x-source": "test" },
        body: { extra: true },
        native: { user: "someone", query: { v: "2" } },
      }).model("m", { api: "responses" })
      expect(model.api.baseURL).toBe("https://override.test/v1")
      expect(model.options).toMatchObject({
        http: { headers: { "x-source": "test" }, body: { extra: true } },
        // As before, `query` is not a connection setting.
        native: { user: "someone", query: { v: "2" } },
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
      expect(model.options).toMatchObject({ native: { user: "someone", query: { v: "2" } } })
      const named = Provider.entrypoint(local)("m", { provider: "console-local" })
      expect(String(named.provider)).toBe("local")
      expect(named.options?.native).toBeUndefined()
      const image = local({ provider: "console-local" } as Provider.Settings).image("m")
      expect(String(image.provider)).toBe("local")
      expect(image.native).toBeUndefined()
      const routed = Provider.entrypoint(local)("m", { provider: { order: ["fast"] } })
      expect(routed.options?.native).toEqual({ provider: { order: ["fast"] } })
      const generic = Provider.make({ ...localInput, idFromSettings: true })({
        provider: "console-local",
      } as Provider.Settings)
      expect(String(generic.id)).toBe("console-local")
      expect(generic.model("m").api.metadataKey).toBe("console-local")
      expect(generic.model("m").options?.native).toBeUndefined()
      expect(String(generic.image("m").provider)).toBe("console-local")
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
          Effect.provide(AI.layer.pipe(Layer.provide(dynamicResponse(() => Effect.die("no request"))))),
          Effect.flip,
        )
      expect(missing.reason).toMatchObject({ _tag: "Authentication", message: "LOCAL_API_KEY is not set" })
    }),
  )

  it.effect("carries an API's compaction operations into its models", () =>
    Effect.sync(() => {
      expect(internal(OpenAI.openai().model("gpt-5.4").api).compact).toBe(OpenAIResponses.api.compact)
      expect(internal(XAI.xai().model("grok-4.3").api).compact?.endpoint).toBe(XAIResponses.compact)
      expect(internal(local().model("m").api).compact).toBeUndefined()
    }),
  )

  it.effect("names a model's API in errors", () =>
    Effect.gen(function* () {
      const error = yield* ai
        .compact(ai.request({ model: local().model("m"), prompt: "hi" }) as never)
        .pipe(
          Effect.provide(AI.layer.pipe(Layer.provide(dynamicResponse(() => Effect.die("no request"))))),
          Effect.flip,
        )
      expect(error.message).toBe("local/chat-completions does not support explicit compaction")
    }),
  )
})

describe("cloud providers", () => {
  it.effect("read the region when the model is made", () =>
    Effect.gen(function* () {
      const model = (env: Record<string, string | undefined>) =>
        inProcessEnv(env, () => AmazonBedrock.amazonBedrock({ apiKey: "k" }).model("m"))
      expect(model({ AWS_REGION: "eu-west-3" }).api.baseURL).toBe("https://bedrock-runtime.eu-west-3.amazonaws.com")
      expect(model({ AWS_REGION: undefined, AWS_DEFAULT_REGION: undefined }).api.baseURL).toBe(
        "https://bedrock-runtime.us-east-1.amazonaws.com",
      )
      expect(AmazonBedrock.amazonBedrock({ apiKey: "k", region: "ap-south-1" }).model("m").api.baseURL).toBe(
        "https://bedrock-runtime.ap-south-1.amazonaws.com",
      )
    }),
  )

  it.effect("throw bad settings as typed errors when the model is made", () =>
    Effect.gen(function* () {
      const error = thrown(() =>
        AmazonBedrock.amazonBedrock({ apiKey: "k", auth: "sigv4" }).model("m", { api: "responses" }),
      )
      expect(error).toBeInstanceOf(AIError)
      expect(error).toMatchObject({ reason: { _tag: "ProviderConfiguration", provider: "amazon-bedrock" } })
      expect(error).toMatchObject({ message: "Amazon Bedrock Mantle SigV4 auth does not accept apiKey" })
    }),
  )

  it.effect("reads Google's API key from the first set of its environment variables", () =>
    Effect.gen(function* () {
      const request = ai.request({ model: Google.google().model("gemini-3.5-flash"), prompt: "hi" })
      const key = (env: Record<string, string>) =>
        sent(ai.generate(request)).pipe(
          withEnv(env),
          Effect.map((calls) => calls[0]?.headers.get("x-goog-api-key")),
        )
      expect(yield* key({ GEMINI_API_KEY: "gemini", GOOGLE_API_KEY: "google" })).toBe("gemini")
      expect(yield* key({ GOOGLE_API_KEY: "google" })).toBe("google")
      expect(yield* key({ GOOGLE_GENERATIVE_AI_API_KEY: "generative", GEMINI_API_KEY: "gemini" })).toBe("generative")
    }),
  )

  it.effect("read Google Vertex's project and location from the environment", () =>
    Effect.gen(function* () {
      const model = inProcessEnv({ GOOGLE_CLOUD_PROJECT: "env-project", GOOGLE_CLOUD_LOCATION: "us-east5" }, () =>
        GoogleVertex.googleVertex({ accessToken: "t" }).model("gemini-3.5-flash", { api: "generate-content" }),
      )
      expect(model.api.baseURL).toBe(
        "https://us-east5-aiplatform.googleapis.com/v1beta1/projects/env-project/locations/us-east5/publishers/google",
      )
      const tuned = GoogleVertex.googleVertex({ accessToken: "t", project: "p", location: "global" }).model(
        "endpoints/42",
      )
      expect(tuned.api.baseURL).toBe("https://aiplatform.googleapis.com/v1beta1/projects/p/locations/global")
    }),
  )

  it.effect("accepts Secret for Bedrock apiKey, Anthropic authToken, and Vertex accessToken", () =>
    Effect.gen(function* () {
      const bedrock = AmazonBedrock.amazonBedrock({ apiKey: Secret.make("bedrock-key"), region: "us-east-1" }).model(
        "anthropic.claude-sonnet-4-6",
      )
      const anthropic = Anthropic.anthropic({ authToken: Secret.make("anthropic-token") }).model("claude-sonnet-4-6")
      const anthropicCompat = AnthropicCompatible.anthropicCompatible({
        baseURL: "https://anthropic.test/v1",
        authToken: Secret.make("compat-token"),
      }).model("claude-sonnet-4-6")
      const vertex = GoogleVertex.googleVertex({
        accessToken: Secret.make("vertex-token"),
        project: "p",
        location: "us-central1",
      }).model("gemini-2.5-flash")

      const [bedrockCalls, anthropicCalls, compatCalls, vertexCalls] = yield* Effect.all([
        sent(ai.generate(ai.request({ model: bedrock, prompt: "hi" }))),
        sent(ai.generate(ai.request({ model: anthropic, prompt: "hi" }))),
        sent(ai.generate(ai.request({ model: anthropicCompat, prompt: "hi" }))),
        sent(ai.generate(ai.request({ model: vertex, prompt: "hi" }))),
      ])

      expect(bedrockCalls[0]?.headers.get("authorization")).toBe("Bearer bedrock-key")
      expect(anthropicCalls[0]?.headers.get("authorization")).toBe("Bearer anthropic-token")
      expect(compatCalls[0]?.headers.get("authorization")).toBe("Bearer compat-token")
      expect(vertexCalls[0]?.headers.get("authorization")).toBe("Bearer vertex-token")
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
        .pipe(Effect.provide(AI.layer.pipe(Layer.provide(dynamicResponse(() => Effect.die("no request"))))))
      expect(response.finish.reason).toBe("stop")
    }),
  )
})
