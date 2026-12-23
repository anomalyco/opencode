import { expect } from "bun:test"
import { AIHttpClient } from "@opencode/core/effect/app-node-platform"
import { Credential } from "@opencode/core/credential"
import { Integration } from "@opencode/core/integration"
import { Model } from "@opencode/core/model"
import { ModelsDev } from "@opencode/core/models-dev"
import { Provider } from "@opencode/core/provider"
import { Voice } from "@opencode/core/voice"
import { Effect, Layer } from "effect"
import { HttpClient, type HttpClientRequest, HttpClientResponse } from "effect/http"
import { TestClock } from "effect/testing"
import { testEffect } from "./lib/effect"

const it = testEffect(Layer.empty)

const credential = (id: string, method: "key" | "oauth") => ({
  type: "credential" as const,
  id: Credential.ID.make(id),
  label: id,
  method,
})

const keys: Record<string, string> = {
  active: "sk-active",
  stored: "sk-stored",
  XAI_API_KEY: "xai-env-key",
  GEMINI_API_KEY: "gemini-env-key",
  OPENCODE_API_KEY: "opencode-env-key",
}

// A ChatGPT sign-in can't start voice sessions, so resolving one fails the test; an OpenCode Console sign-in can.
const resolveCredential: Integration.Interface["connection"]["resolve"] = (connection) => {
  if (connection.type === "env") return Effect.succeed(Credential.Key.make({ type: "key", key: keys[connection.name] }))
  if (connection.id === "chatgpt") return Effect.die("a ChatGPT sign-in was resolved")
  if (connection.id === "console")
    return Effect.succeed(
      Credential.OAuth.make({
        type: "oauth",
        methodID: Integration.MethodID.make("device"),
        access: "console-access",
        refresh: "console-refresh",
        expires: 1,
        metadata: { orgID: "wrk_console" },
      }),
    )
  return Effect.succeed(Credential.Key.make({ type: "key", key: keys[connection.id] }))
}

const unused = () => Effect.die("unused")

const voice = (id: string, name: string, api: string, releaseDate: string) => ({ id, name, api, releaseDate })

const modelsDev = Layer.mock(ModelsDev.Service, {
  get: () =>
    Effect.succeed(
      Object.entries({
        openai: [
          voice("gpt-live-1", "GPT-Live 1", "live", "2026-09-10"),
          voice("gpt-realtime-2.1", "GPT-Realtime-2.1", "realtime", "2026-07-06"),
          voice("gpt-live-1.1", "GPT-Live 1.1", "live", "2026-11-19"),
        ],
        xai: [voice("grok-voice-3.0", "Grok Voice 3.0", "realtime", "2026-10-14")],
        google: [voice("gemini-3.8-live", "Gemini 3.8 Live", "bidi-generate-content", "2026-09-15")],
        opencode: [voice("gpt-live-1", "GPT-Live 1", "live", "2026-09-10")],
      }).map(([id, voices]) => ({
        info: {
          id: Provider.ID.make(id),
          name: id,
          activation: "auto" as const,
          package: "@opencode/ai/providers/openai",
        },
        models: [],
        voices,
        environment: [],
      })),
    ),
})

// A realtime model the model service lists, as models.dev or config leaves it on.
const realtime = (provider: string, id: string, name: string, baseURL?: string) => ({
  ...Model.Info.default(Provider.ID.make(provider), Model.ID.make(id)),
  type: "realtime",
  name,
  ...(baseURL === undefined ? {} : { settings: { baseURL } }),
})

// Newest first, as the model service sorts each type.
const onModels = [
  realtime("openai", "gpt-live-1.1", "GPT-Live 1.1"),
  realtime("openai", "gpt-live-1", "GPT-Live 1"),
  realtime("openai", "gpt-realtime-2.1", "GPT-Realtime-2.1"),
  realtime("xai", "grok-voice-3.0", "Grok Voice 3.0"),
  realtime("google", "gemini-3.8-live", "Gemini 3.8 Live"),
  realtime("opencode", "gpt-live-1", "GPT-Live 1", "https://opencode.ai/inference/openai/v1"),
]

const mockModels = (models: readonly Model.Info[] = onModels) =>
  Layer.mock(Model.Service, {
    available: (types) => Effect.succeed(models.filter((model) => types?.includes(model.type ?? "chat"))),
  })

const mockIntegration = (
  connections: (id: Integration.ID) => Integration.Info["connections"],
  resolve: Integration.Interface["connection"]["resolve"] = () => Effect.die("Voice.models resolved a credential"),
) =>
  Layer.mock(Integration.Service, {
    revision: () => 0,
    get: (id) => Effect.succeed({ id, name: id, methods: [], connections: connections(id) }),
    connection: {
      active: unused,
      resolve,
      key: unused,
      external: unused,
      activate: unused,
      remove: unused,
      status: unused,
    },
    oauth: { connect: unused, status: unused, complete: unused, cancel: unused },
    command: { connect: unused, status: unused, cancel: unused },
  })

// Starts a session with each integration's connections, recording the requests it sends upstream.
const start = (
  model: string,
  connections: Partial<Record<string, Integration.Info["connections"]>>,
  requests: HttpClientRequest.HttpClientRequest[],
  models: readonly Model.Info[] = onModels,
) =>
  Effect.flatMap(Voice.Service, (voice) =>
    voice.session({
      model,
      transport:
        model.startsWith("grok-") || model.startsWith("gemini-")
          ? { type: "websocket" }
          : { type: "webrtc", sdp: "v=0" },
    }),
  ).pipe(
    Effect.provide(
      Voice.layer.pipe(
        Layer.provide(
          Layer.mergeAll(
            modelsDev,
            mockModels(models),
            mockIntegration((id) => connections[id] ?? [], resolveCredential),
            Layer.effect(AIHttpClient, Effect.service(HttpClient.HttpClient)).pipe(
              Layer.provide(
                Layer.succeed(
                  HttpClient.HttpClient,
                  HttpClient.make((req: HttpClientRequest.HttpClientRequest) =>
                    Effect.sync(() => {
                      requests.push(req)
                      return HttpClientResponse.fromWeb(
                        req,
                        model.startsWith("gemini-")
                          ? Response.json({ name: "auth_tokens/ek_gemini" })
                          : model.startsWith("grok-")
                            ? Response.json({ value: "ek_xai", expires_at: 1760000999 })
                            : Response.json({ transport: { sdp: "v=0\r\no=answer\r\n" } }),
                      )
                    }),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    ),
  )

it.effect("uses the first key or env connection Integration lists and never a ChatGPT sign-in", () =>
  Effect.gen(function* () {
    yield* TestClock.setTime(1760000000_000)
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const call = (model: string, connections: Partial<Record<string, Integration.Info["connections"]>>) =>
      start(model, connections, requests)

    yield* call("gpt-live-1", { openai: [credential("active", "key"), credential("stored", "key")] })
    yield* call("gpt-live-1", { openai: [credential("chatgpt", "oauth"), credential("stored", "key")] })
    const grok = yield* call("grok-voice-3.0", { xai: [{ type: "env", name: "XAI_API_KEY" }] })
    const gemini = yield* call("gemini-3.8-live", { google: [{ type: "env", name: "GEMINI_API_KEY" }] })
    expect(requests.map((req) => req.headers.authorization ?? req.headers["x-goog-api-key"])).toEqual([
      "Bearer sk-active",
      "Bearer sk-stored",
      "Bearer xai-env-key",
      "gemini-env-key",
    ])
    expect(grok).toEqual({
      type: "websocket",
      url: "wss://api.x.ai/v1/realtime?model=grok-voice-3.0",
      token: "ek_xai",
      expiresAt: 1760000999,
    })
    expect(gemini).toEqual({
      type: "websocket",
      url: "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained",
      token: "auth_tokens/ek_gemini",
      expiresAt: 1760000060,
    })

    const signInOnly = yield* call("gpt-live-1", { openai: [credential("chatgpt", "oauth")] }).pipe(Effect.flip)
    expect(signInOnly._tag).toBe("Voice.UnavailableError")
    expect(signInOnly.message).toContain("OpenAI API key")

    const missingGoogle = yield* call("gemini-3.8-live", {}).pipe(Effect.flip)
    expect(missingGoogle).toMatchObject({ _tag: "Voice.UnavailableError", service: "google" })
    expect(missingGoogle.message).toContain("GEMINI_API_KEY")
  }),
)

it.effect(
  "starts GPT-Live on OpenCode's hosted endpoint with an OpenCode Console connection only without an OpenAI key",
  () =>
    Effect.gen(function* () {
      const requests: HttpClientRequest.HttpClientRequest[] = []
      const opencode = { opencode: [credential("console", "oauth")] }

      yield* start("gpt-live-1", { openai: [credential("chatgpt", "oauth")], ...opencode }, requests)
      yield* start("gpt-live-1", { opencode: [{ type: "env", name: "OPENCODE_API_KEY" }] }, requests)
      yield* start("gpt-live-1", { openai: [credential("active", "key")], ...opencode }, requests)
      expect(
        requests.map((req): (string | undefined)[] => [
          req.url,
          req.headers.authorization,
          req.headers["x-opencode-org-id"],
        ]),
      ).toEqual([
        ["https://opencode.ai/inference/openai/v1/live/sessions", "Bearer console-access", "wrk_console"],
        ["https://opencode.ai/inference/openai/v1/live/sessions", "Bearer opencode-env-key", undefined],
        ["https://api.openai.com/v1/live/sessions", "Bearer sk-active", undefined],
      ])

      const realtime = yield* start("gpt-realtime-2.1", opencode, requests).pipe(Effect.flip)
      expect(realtime).toMatchObject({ _tag: "Voice.UnavailableError", service: "openai" })

      const unlisted = yield* start("gpt-live-1.1", opencode, requests).pipe(Effect.flip)
      expect(unlisted).toMatchObject({ _tag: "Voice.InvalidRequestError" })
      expect(unlisted.message).toBe(
        "Unsupported voice model: gpt-live-1.1. This server lists gpt-live-1, gpt-realtime-2.1, grok-voice-3.0, gemini-3.8-live.",
      )
      expect(requests).toHaveLength(3)
    }),
)

it.effect("lists voice models with availability and default without resolving credentials", () =>
  Effect.gen(function* () {
    const list = (connections: Partial<Record<string, Integration.Info["connections"]>>) =>
      Effect.flatMap(Voice.Service, (voice) => voice.models()).pipe(
        Effect.provide(
          Voice.layer.pipe(
            Layer.provide(
              Layer.mergeAll(
                modelsDev,
                mockModels(),
                mockIntegration((id) => connections[id] ?? []),
                Layer.succeed(
                  AIHttpClient,
                  HttpClient.make(() => Effect.die("Unexpected HTTP request")),
                ),
              ),
            ),
          ),
        ),
      )

    // Each model's provider and availability, and the default, for one set of connections.
    const summary = (connections: Partial<Record<string, Integration.Info["connections"]>>) =>
      list(connections).pipe(
        Effect.map((result) => ({
          models: result.models.map((item) => [item.model, item.provider, item.available]),
          default: result.default,
        })),
      )

    expect(yield* list({ openai: [credential("active", "key")] })).toEqual({
      models: [
        {
          model: "gpt-live-1.1",
          name: "GPT-Live 1.1",
          engine: "openai-live",
          provider: "openai",
          transports: ["webrtc"],
          available: true,
        },
        {
          model: "gpt-live-1",
          name: "GPT-Live 1",
          engine: "openai-live",
          provider: "openai",
          transports: ["webrtc"],
          available: true,
        },
        {
          model: "gpt-realtime-2.1",
          name: "GPT-Realtime-2.1",
          engine: "openai-realtime",
          provider: "openai",
          transports: ["webrtc", "websocket"],
          available: true,
        },
        {
          model: "grok-voice-3.0",
          name: "Grok Voice 3.0",
          engine: "xai-realtime",
          provider: "xai",
          transports: ["websocket"],
          available: false,
        },
        {
          model: "gemini-3.8-live",
          name: "Gemini 3.8 Live",
          engine: "gemini-live",
          provider: "google",
          transports: ["websocket"],
          available: false,
        },
      ],
      default: "gpt-live-1.1",
    })

    expect(
      yield* summary({
        openai: [credential("chatgpt", "oauth")],
        xai: [{ type: "env", name: "XAI_API_KEY" }],
        google: [credential("gemini", "key")],
      }),
    ).toEqual({
      models: [
        ["gpt-live-1.1", "openai", false],
        ["gpt-live-1", "openai", false],
        ["gpt-realtime-2.1", "openai", false],
        ["grok-voice-3.0", "xai", true],
        ["gemini-3.8-live", "google", true],
      ],
      default: "grok-voice-3.0",
    })

    expect(
      yield* summary({ openai: [credential("chatgpt", "oauth")], opencode: [credential("console", "oauth")] }),
    ).toEqual({
      models: [
        ["gpt-live-1", "opencode", true],
        ["gpt-realtime-2.1", "openai", false],
        ["grok-voice-3.0", "xai", false],
        ["gemini-3.8-live", "google", false],
      ],
      default: "gpt-live-1",
    })

    expect(yield* summary({ openai: [credential("chatgpt", "oauth")] })).toEqual({
      models: [
        ["gpt-live-1.1", "openai", false],
        ["gpt-live-1", "openai", false],
        ["gpt-realtime-2.1", "openai", false],
        ["grok-voice-3.0", "xai", false],
        ["gemini-3.8-live", "google", false],
      ],
      default: undefined,
    })
  }),
)

it.effect("offers hosted GPT-Live only while its config leaves it on, at the URL config gives it", () =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const opencode = { opencode: [credential("console", "oauth")] }
    const others = onModels.filter((model) => model.providerID !== "opencode")
    const list = (models: readonly Model.Info[]) =>
      Effect.flatMap(Voice.Service, (voice) => voice.models()).pipe(
        Effect.map((result) => result.models.filter((item) => item.provider === "opencode").map((item) => item.model)),
        Effect.provide(
          Voice.layer.pipe(
            Layer.provide(
              Layer.mergeAll(
                modelsDev,
                mockModels(models),
                mockIntegration((id) => (id === "opencode" ? opencode.opencode : [])),
                Layer.succeed(
                  AIHttpClient,
                  HttpClient.make(() => Effect.die("Unexpected HTTP request")),
                ),
              ),
            ),
          ),
        ),
      )

    // A workspace that turned GPT-Live off sends it disabled, so the model service leaves it out.
    expect(yield* list(others)).toEqual([])
    const off = yield* start("gpt-live-1", opencode, requests, others).pipe(Effect.flip)
    expect(off).toMatchObject({ _tag: "Voice.InvalidRequestError" })

    const dev = realtime("opencode", "gpt-live-1", "GPT-Live 1", "https://console.dev.example/inference/openai/v1")
    expect(yield* list([...others, dev])).toEqual(["gpt-live-1"])
    yield* start("gpt-live-1", opencode, requests, [...others, dev])
    expect(requests.map((req) => req.url)).toEqual(["https://console.dev.example/inference/openai/v1/live/sessions"])
  }),
)

it.effect("offers and connects custom gateway and keyless local realtime models", () =>
  Effect.gen(function* () {
    yield* TestClock.setTime(1760000000_000)
    const requests: HttpClientRequest.HttpClientRequest[] = []

    const litellmDirect: Model.Info = {
      ...Model.Info.default(Provider.ID.make("litellm"), Model.ID.make("vertex-gemini-live")),
      modelID: Model.ID.make("vertex_ai/gemini-live-2.5-flash"),
      type: "realtime",
      name: "Gemini Live (Vertex via LiteLLM)",
      realtime: { protocol: "openai-realtime", transports: ["websocket"], auth: "direct" },
      settings: { baseURL: "https://litellm.example.com/v1", apiKey: "sk-litellm-virtual" },
      headers: { "x-tenant": "acme" },
    }

    const litellmEphemeral: Model.Info = {
      ...Model.Info.default(Provider.ID.make("litellm"), Model.ID.make("openai-realtime-proxy")),
      modelID: Model.ID.make("gpt-realtime-2.1"),
      type: "realtime",
      name: "OpenAI Realtime (via LiteLLM)",
      realtime: { protocol: "openai-realtime", transports: ["websocket"] },
      settings: { baseURL: "https://litellm.example.com/v1", apiKey: "sk-litellm-virtual" },
      headers: { "x-tenant": "acme" },
    }

    const localVllm: Model.Info = {
      ...Model.Info.default(Provider.ID.make("vllm"), Model.ID.make("voxtral-realtime")),
      modelID: Model.ID.make("mistralai/Voxtral-Mini-4B-Realtime-2602"),
      type: "realtime",
      name: "Voxtral Realtime (Local)",
      realtime: { protocol: "openai-realtime", transports: ["websocket"], auth: "none" },
      settings: { baseURL: "http://127.0.0.1:8000/v1", apiKey: "" },
    }

    const missingBaseURL: Model.Info = {
      ...Model.Info.default(Provider.ID.make("custom"), Model.ID.make("no-url")),
      type: "realtime",
      name: "Missing Base URL",
      realtime: { protocol: "openai-realtime", transports: ["websocket"], auth: "none" },
    }

    const missingKey: Model.Info = {
      ...Model.Info.default(Provider.ID.make("custom"), Model.ID.make("needs-key")),
      type: "realtime",
      name: "Needs Key",
      realtime: { protocol: "openai-realtime", transports: ["websocket"] },
      settings: { baseURL: "https://custom.example.com/v1" },
    }

    const customModels = [litellmDirect, litellmEphemeral, localVllm, missingBaseURL, missingKey]
    const layer = Voice.layer.pipe(
      Layer.provide(
        Layer.mergeAll(
          modelsDev,
          mockModels(customModels),
          mockIntegration(() => []),
          Layer.effect(AIHttpClient, Effect.service(HttpClient.HttpClient)).pipe(
            Layer.provide(
              Layer.succeed(
                HttpClient.HttpClient,
                HttpClient.make((req: HttpClientRequest.HttpClientRequest) =>
                  Effect.sync(() => {
                    requests.push(req)
                    return HttpClientResponse.fromWeb(req, Response.json({ value: "ek_proxy", expires_at: 1760000060 }))
                  }),
                ),
              ),
            ),
          ),
        ),
      ),
    )

    const listed = yield* Effect.flatMap(Voice.Service, (voice) => voice.models()).pipe(Effect.provide(layer))
    expect(listed.default).toBe("litellm/vertex-gemini-live")
    expect(
      listed.models
        .filter((item) => item.provider === "litellm" || item.provider === "vllm" || item.provider === "custom")
        .map((item) => [item.model, item.engine, item.transports, item.available]),
    ).toEqual([
      ["litellm/vertex-gemini-live", "openai-realtime", ["websocket"], true],
      ["litellm/openai-realtime-proxy", "openai-realtime", ["websocket"], true],
      ["vllm/voxtral-realtime", "openai-realtime", ["websocket"], true],
      ["custom/no-url", "openai-realtime", ["websocket"], false],
      ["custom/needs-key", "openai-realtime", ["websocket"], false],
    ])

    const directTransport = yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "litellm/vertex-gemini-live", transport: { type: "websocket" } }),
    ).pipe(Effect.provide(layer))
    expect(directTransport).toEqual({
      type: "websocket",
      url: "wss://litellm.example.com/v1/realtime?model=vertex_ai%2Fgemini-live-2.5-flash",
      token: "sk-litellm-virtual",
      expiresAt: 1760003600,
    })

    const localTransport = yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "vllm/voxtral-realtime", transport: { type: "websocket" } }),
    ).pipe(Effect.provide(layer))
    expect(localTransport).toEqual({
      type: "websocket",
      url: "ws://127.0.0.1:8000/v1/realtime?model=mistralai%2FVoxtral-Mini-4B-Realtime-2602",
      token: "",
      expiresAt: 1760003600,
    })
    expect(requests).toHaveLength(0)

    const ephemeralTransport = yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "litellm/openai-realtime-proxy", transport: { type: "websocket" } }),
    ).pipe(Effect.provide(layer))
    expect(ephemeralTransport).toEqual({
      type: "websocket",
      url: "wss://litellm.example.com/v1/realtime?model=gpt-realtime-2.1",
      token: "ek_proxy",
      expiresAt: 1760000060,
    })
    expect(requests.map((req) => [req.url, req.headers.authorization, req.headers["x-tenant"]])).toEqual([
      ["https://litellm.example.com/v1/realtime/client_secrets", "Bearer sk-litellm-virtual", "acme"],
    ])

    const disallowedRtc = yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "litellm/vertex-gemini-live", transport: { type: "webrtc", sdp: "v=0" } }),
    ).pipe(Effect.provide(layer), Effect.flip)
    expect(disallowedRtc._tag).toBe("Voice.InvalidRequestError")

    const noUrlError = yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "custom/no-url", transport: { type: "websocket" } }),
    ).pipe(Effect.provide(layer), Effect.flip)
    expect(noUrlError).toMatchObject({ _tag: "Voice.UnavailableError", service: "custom" })
    expect(noUrlError.message).toContain("settings.baseURL")

    const noKeyError = yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "custom/needs-key", transport: { type: "websocket" } }),
    ).pipe(Effect.provide(layer), Effect.flip)
    expect(noKeyError).toMatchObject({ _tag: "Voice.UnavailableError", service: "custom" })
    expect(noKeyError.message).toContain("API key")

    // OAuth credentials must never be forwarded under `auth: "direct"`.
    const oauthDirectModel: Model.Info = {
      ...Model.Info.default(Provider.ID.make("opencode"), Model.ID.make("gpt-live-1")),
      type: "realtime",
      name: "GPT-Live 1",
      realtime: { protocol: "openai-live", transports: ["webrtc"], auth: "direct" },
      settings: { baseURL: "https://opencode.ai/inference/openai/v1" },
    }
    const oauthDirectRejected = yield* start("gpt-live-1", { opencode: [credential("console", "oauth")] }, requests, [
      oauthDirectModel,
    ]).pipe(Effect.flip)
    expect(oauthDirectRejected).toMatchObject({ _tag: "Voice.UnavailableError", service: "openai" })
  }),
)

it.effect("forwards configured baseURL and headers for built-in voice providers", () =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const proxiedOpenAI: Model.Info = {
      ...realtime("openai", "gpt-realtime-2.1", "GPT-Realtime-2.1", "https://proxy.example.com/v1"),
      headers: { "x-proxy": "yes" },
    }
    const result = yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "gpt-realtime-2.1", transport: { type: "websocket" } }),
    ).pipe(
      Effect.provide(
        Voice.layer.pipe(
          Layer.provide(
            Layer.mergeAll(
              modelsDev,
              mockModels([proxiedOpenAI]),
              mockIntegration((id) => (id === "openai" ? [credential("active", "key")] : []), resolveCredential),
              Layer.effect(AIHttpClient, Effect.service(HttpClient.HttpClient)).pipe(
                Layer.provide(
                  Layer.succeed(
                    HttpClient.HttpClient,
                    HttpClient.make((req: HttpClientRequest.HttpClientRequest) =>
                      Effect.sync(() => {
                        requests.push(req)
                        return HttpClientResponse.fromWeb(
                          req,
                          Response.json({ value: "ek_proxied", expires_at: 1760000060 }),
                        )
                      }),
                    ),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    )
    expect(result).toEqual({
      type: "websocket",
      url: "wss://proxy.example.com/v1/realtime?model=gpt-realtime-2.1",
      token: "ek_proxied",
      expiresAt: 1760000060,
    })
    expect(requests.map((req) => [req.url, req.headers.authorization, req.headers["x-proxy"]])).toEqual([
      ["https://proxy.example.com/v1/realtime/client_secrets", "Bearer sk-active", "yes"],
    ])
  }),
)

it.effect("does not let a local OpenAI key shadow OpenCode Console realtime models", () =>
  Effect.gen(function* () {
    const requests: HttpClientRequest.HttpClientRequest[] = []
    const consoleLive: Model.Info = {
      ...Model.Info.default(Provider.ID.make("opencode"), Model.ID.make("gpt-live-1.1")),
      type: "realtime",
      name: "Console GPT-Live 1.1",
      realtime: { protocol: "openai-live", transports: ["webrtc"] },
      settings: { baseURL: "https://live.console.example/v1" },
    }
    const connections = {
      openai: [credential("active", "key")],
      opencode: [credential("console", "oauth")],
    }
    const layer = Voice.layer.pipe(
      Layer.provide(
        Layer.mergeAll(
          modelsDev,
          mockModels([...onModels, consoleLive]),
          mockIntegration((id) => connections[id as keyof typeof connections] ?? [], resolveCredential),
          Layer.effect(AIHttpClient, Effect.service(HttpClient.HttpClient)).pipe(
            Layer.provide(
              Layer.succeed(
                HttpClient.HttpClient,
                HttpClient.make((req: HttpClientRequest.HttpClientRequest) =>
                  Effect.sync(() => {
                    requests.push(req)
                    return HttpClientResponse.fromWeb(req, Response.json({ transport: { sdp: "v=0\r\no=answer\r\n" } }))
                  }),
                ),
              ),
            ),
          ),
        ),
      ),
    )

    const listed = yield* Effect.flatMap(Voice.Service, (voice) => voice.models()).pipe(Effect.provide(layer))
    expect(listed.default).toBe("opencode/gpt-live-1.1")
    expect(
      listed.models
        .filter((item) => item.engine === "openai-live")
        .map((item) => [item.model, item.provider, item.available]),
    ).toEqual([
      ["opencode/gpt-live-1.1", "opencode", true],
      ["gpt-live-1.1", "openai", true],
      ["gpt-live-1", "openai", true],
      ["opencode/gpt-live-1", "opencode", true],
    ])

    // Console's configured realtime model connects using Console OAuth and org header even when OpenAI key is set.
    yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "opencode/gpt-live-1.1", transport: { type: "webrtc", sdp: "v=0" } }),
    ).pipe(Effect.provide(layer))
    // Console's models.dev hosted model is also directly reachable alongside OpenAI's bare model.
    yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "opencode/gpt-live-1", transport: { type: "webrtc", sdp: "v=0" } }),
    ).pipe(Effect.provide(layer))
    yield* Effect.flatMap(Voice.Service, (voice) =>
      voice.session({ model: "gpt-live-1", transport: { type: "webrtc", sdp: "v=0" } }),
    ).pipe(Effect.provide(layer))
    expect(
      requests.map((req): (string | undefined)[] => [
        req.url,
        req.headers.authorization,
        req.headers["x-opencode-org-id"],
      ]),
    ).toEqual([
      ["https://live.console.example/v1/live/sessions", "Bearer console-access", "wrk_console"],
      ["https://opencode.ai/inference/openai/v1/live/sessions", "Bearer console-access", "wrk_console"],
      ["https://api.openai.com/v1/live/sessions", "Bearer sk-active", undefined],
    ])
  }),
)

it.effect("leaves out a voice model another provider serves", () =>
  Effect.gen(function* () {
    const [served, own] = onModels
    if (!served || !own) throw new Error("Expected models")
    const models = [{ ...served, experimental: { providerOverride: { id: Provider.ID.make("xai") } } }, own]
    const listed = yield* Effect.flatMap(Voice.Service, (voice) => voice.models()).pipe(
      Effect.provide(
        Voice.layer.pipe(
          Layer.provide([
            modelsDev,
            mockModels(models),
            mockIntegration(() => [credential("active", "key")]),
            Layer.succeed(
              AIHttpClient,
              HttpClient.make(() => Effect.die("unused")),
            ),
          ]),
        ),
      ),
    )
    expect(listed.models.map((item) => item.model)).toEqual(["gpt-live-1"])
  }),
)
