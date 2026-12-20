import { Clock, Effect, Schema } from "effect"
import { HttpClientRequest } from "effect/http"
import { RequestExecutor } from "../route/executor.js"
import { AIError, type RequestTimeout } from "../schema/index.js"
import { encodeJson } from "../utils/json.js"
import { Secret, type ApiKeyInput } from "../secret.js"
import { reportedCode } from "../utils/provider-codes.js"

const OPENAI_BASE_URL = "https://api.openai.com/v1"
const XAI_BASE_URL = "https://api.x.ai/v1"
const GOOGLE_BASE_URL = "https://generativelanguage.googleapis.com/v1beta"

export type RealtimeTransportInput =
  | { readonly type: "webrtc"; readonly sdp: string; readonly dcid?: number }
  | { readonly type: "websocket" }

export type RealtimeTransportType = RealtimeTransportInput["type"]

export type RealtimeTransport =
  | { readonly type: "webrtc"; readonly sdp: string; readonly interaction?: string }
  | {
      readonly type: "websocket"
      readonly url: string
      readonly token: string
      readonly expiresAt: number
      /** The session the client attaches to, for engines whose socket opens with it (Gemini Live Interactions' `interaction.connect`). */
      readonly interaction?: string
    }

export type RealtimeSession = Readonly<Record<string, unknown>>

export type RealtimeAuth = "ephemeral" | "none" | "direct"

export interface RealtimeConnectInput {
  readonly engine: RealtimeEngine
  readonly model: string
  /** Provider API key. Optional for keyless local endpoints (`auth: "none"` or unauthenticated WebRTC/HTTP servers). */
  readonly apiKey?: ApiKeyInput
  /** Base URL for the realtime API, overriding the engine's default upstream host. */
  readonly baseURL?: string
  /** Extra HTTP headers sent on session negotiation requests. */
  readonly headers?: Readonly<Record<string, string>>
  /** WebSocket auth mode: mint an ephemeral token (`"ephemeral"`, default), send no key (`"none"`), or pass `apiKey` directly (`"direct"`). */
  readonly auth?: RealtimeAuth
  readonly timeout?: RequestTimeout
  readonly session?: RealtimeSession
  readonly transport: RealtimeTransportInput
}

// The voice APIs this package speaks, by provider and models.dev API. Which models they start comes from models.dev.
export const engines = [
  { id: "openai-live", provider: "openai", api: "live", transports: ["webrtc"] },
  { id: "openai-realtime", provider: "openai", api: "realtime", transports: ["webrtc", "websocket"] },
  { id: "xai-realtime", provider: "xai", api: "realtime", transports: ["websocket"] },
  { id: "gemini-live", provider: "google", api: "bidi-generate-content", transports: ["websocket"] },
  { id: "gemini-live-interactions", provider: "google", api: "live-interactions", transports: ["webrtc", "websocket"] },
] as const

export type RealtimeEngine = (typeof engines)[number]

export const connect = Effect.fn("Realtime.connect")(function* (input: RealtimeConnectInput) {
  const resolved = input.engine
  if (!resolved.transports.some((type) => type === input.transport.type))
    return yield* invalidRequest(`${input.model} only supports ${resolved.transports.join(", ")} transport`)
  const session = { ...input.session, model: input.model }
  const auth = input.auth ?? "ephemeral"

  switch (resolved.id) {
    case "openai-live": {
      const baseURL = normalizeBaseURL(input.baseURL ?? OPENAI_BASE_URL)
      const data = yield* post(
        resolved.id,
        `${baseURL}/live/sessions`,
        input.apiKey,
        { session, transport: input.transport },
        LiveSessionResponse,
        { headers: input.headers, timeout: input.timeout },
      )
      return { type: "webrtc" as const, sdp: data.transport.sdp }
    }
    case "openai-realtime": {
      const baseURL = normalizeBaseURL(input.baseURL ?? OPENAI_BASE_URL)
      if (input.transport.type === "websocket") {
        if (auth !== "ephemeral")
          return yield* directWebSocket(resolved.id, realtimeWebSocketURL(baseURL, input.model), auth, input.apiKey)
        return yield* clientSecret(
          resolved.id,
          baseURL,
          input.model,
          input.apiKey,
          {
            expires_after: { anchor: "created_at", seconds: 60 },
            session,
          },
          { headers: input.headers, timeout: input.timeout },
        )
      }
      const form = new FormData()
      form.append("sdp", input.transport.sdp)
      form.append("session", encodeJson(session))
      const query = input.transport.dcid === undefined ? "" : `?dcid=${input.transport.dcid}`
      const sdp = yield* post(resolved.id, `${baseURL}/realtime/calls${query}`, input.apiKey, form, Schema.String, {
        headers: input.headers,
        timeout: input.timeout,
      })
      return { type: "webrtc" as const, sdp }
    }
    case "xai-realtime": {
      const baseURL = normalizeBaseURL(input.baseURL ?? XAI_BASE_URL)
      if (auth !== "ephemeral")
        return yield* directWebSocket(resolved.id, realtimeWebSocketURL(baseURL, input.model), auth, input.apiKey)
      return yield* clientSecret(
        resolved.id,
        baseURL,
        input.model,
        input.apiKey,
        {
          expires_after: { seconds: 60 },
        },
        { headers: input.headers, timeout: input.timeout },
      )
    }
    case "gemini-live": {
      const baseURL = normalizeBaseURL(input.baseURL ?? GOOGLE_BASE_URL)
      const wsBase = toWebSocketURL(baseURL).replace(/\/v1(?:alpha|beta)$/, "")
      if (auth !== "ephemeral")
        return yield* directWebSocket(
          resolved.id,
          `${wsBase}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent`,
          auth,
          input.apiKey,
        )
      const now = yield* Clock.currentTimeMillis
      const expiresAt = now + 60_000
      const data = yield* post(
        resolved.id,
        `${baseURL}/auth_tokens`,
        input.apiKey,
        {
          uses: 1,
          expireTime: new Date(now + 30 * 60_000).toISOString(),
          newSessionExpireTime: new Date(expiresAt).toISOString(),
          bidiGenerateContentSetup: { ...input.session, model: `models/${input.model}` },
        },
        AuthTokenResponse,
        { authHeader: "x-goog-api-key", headers: input.headers, timeout: input.timeout },
      )
      return {
        type: "websocket" as const,
        url: `${wsBase}/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContentConstrained`,
        token: data.name,
        expiresAt: Math.floor(expiresAt / 1000),
      }
    }
    case "gemini-live-interactions": {
      const baseURL = normalizeBaseURL(input.baseURL ?? GOOGLE_BASE_URL)
      const options = { authHeader: "x-goog-api-key", headers: input.headers, timeout: input.timeout }
      // Live Interactions sessions must not be stored.
      const interaction = yield* post(
        resolved.id,
        `${baseURL}/interactions`,
        input.apiKey,
        { ...input.session, model: input.model, store: false },
        InteractionResponse,
        options,
      )
      if (input.transport.type === "webrtc") {
        const data = yield* post(
          resolved.id,
          `${baseURL}/interactions/${encodeURIComponent(interaction.id)}:webrtc`,
          input.apiKey,
          { offer_sdp: input.transport.sdp },
          WebRTCAnswerResponse,
          options,
        )
        return { type: "webrtc" as const, sdp: data.answer_sdp, interaction: interaction.id }
      }
      const url = `${toWebSocketURL(baseURL)}/interactions/live`
      if (auth !== "ephemeral")
        return { ...(yield* directWebSocket(resolved.id, url, auth, input.apiKey)), interaction: interaction.id }
      // The token stays valid for reconnects to the same interaction until it expires (30 minutes by default).
      const token = yield* post(
        resolved.id,
        `${baseURL}/interactions/${encodeURIComponent(interaction.id)}/auth_tokens`,
        input.apiKey,
        {},
        InteractionAuthTokenResponse,
        options,
      )
      return {
        type: "websocket" as const,
        url,
        token: token.auth_token,
        expiresAt: Math.floor(Date.parse(token.expires_at) / 1000),
        interaction: interaction.id,
      }
    }
  }
})

export const Realtime = {
  engines,
  connect,
} as const

const DIRECT_WEBSOCKET_TTL_MS = 3600_000

const normalizeBaseURL = (url: string) => url.replace(/\/+$/, "")

const toWebSocketURL = (url: string) => normalizeBaseURL(url).replace(/^http/i, "ws")

const realtimeWebSocketURL = (baseURL: string, model: string) =>
  `${toWebSocketURL(baseURL)}/realtime?model=${encodeURIComponent(model)}`

const LiveSessionResponse = Schema.fromJsonString(
  Schema.Struct({
    transport: Schema.Struct({ sdp: Schema.String }),
  }),
)

// xAI's ephemeral-token docs (https://docs.x.ai/developers/model-capabilities/audio/ephemeral-tokens)
// document the request body (`{ expires_after: { seconds } }`, no `anchor` or `session`) but not the response payload; we assume
// it mirrors OpenAI's `{ value, expires_at }` response shape.
const ClientSecretResponse = Schema.fromJsonString(
  Schema.Struct({
    value: Schema.String,
    expires_at: Schema.Number,
  }),
)

const AuthTokenResponse = Schema.fromJsonString(
  Schema.Struct({
    name: Schema.String,
  }),
)

const InteractionResponse = Schema.fromJsonString(Schema.Struct({ id: Schema.String }))

const WebRTCAnswerResponse = Schema.fromJsonString(Schema.Struct({ answer_sdp: Schema.String }))

const InteractionAuthTokenResponse = Schema.fromJsonString(
  Schema.Struct({
    auth_token: Schema.String,
    expires_at: Schema.String,
  }),
)

const invalidRequest = (message: string) => new AIError({ reason: new AIError.InvalidRequest({ message }) })

const directWebSocket = Effect.fnUntraced(function* (
  route: string,
  url: string,
  auth: Exclude<RealtimeAuth, "ephemeral">,
  apiKey: ApiKeyInput | undefined,
) {
  const token = auth === "none" ? "" : apiKey ? Secret.value(apiKey) : ""
  if (auth === "direct" && token === "") return yield* invalidRequest(`${route} direct auth requires an API key`)
  const now = yield* Clock.currentTimeMillis
  return {
    type: "websocket" as const,
    url,
    token,
    expiresAt: Math.floor((now + DIRECT_WEBSOCKET_TTL_MS) / 1000),
  }
})

const post = <A>(
  route: string,
  url: string,
  apiKey: ApiKeyInput | undefined,
  body: Record<string, unknown> | FormData,
  response: Schema.Codec<A, string>,
  options: {
    readonly authHeader?: string
    readonly headers?: Readonly<Record<string, string>>
    readonly timeout?: RequestTimeout
  } = {},
) =>
  Effect.gen(function* () {
    const executor = yield* RequestExecutor.current
    const authValue = apiKey === undefined ? "" : Secret.value(apiKey)
    const res = yield* RequestExecutor.withTimeout(
      executor.execute,
      options.timeout,
    )(
      HttpClientRequest.post(url).pipe(
        HttpClientRequest.setHeaders(options.headers ?? {}),
        authValue !== ""
          ? options.authHeader
            ? HttpClientRequest.setHeader(options.authHeader, authValue)
            : HttpClientRequest.bearerToken(authValue)
          : (request) => request,
        body instanceof FormData
          ? HttpClientRequest.bodyFormData(body)
          : HttpClientRequest.bodyText(encodeJson(body), "application/json"),
      ),
    )
    const http = RequestExecutor.responseHttp(res)
    const fail = (message: string, cause?: unknown, raw?: string) =>
      new AIError({
        reason: new AIError.InvalidOutput({ route, message, body: raw, http, cause, code: reportedCode(raw, http) }),
      })
    const text = yield* RequestExecutor.responseText(res)
    return yield* Schema.decodeEffect(response)(text).pipe(
      Effect.mapError((cause) => fail(`${route} returned an invalid response`, cause, text)),
    )
  })

const clientSecret = (
  route: string,
  baseURL: string,
  model: string,
  apiKey: ApiKeyInput | undefined,
  body: Record<string, unknown>,
  options: {
    readonly headers?: Readonly<Record<string, string>>
    readonly timeout?: RequestTimeout
  } = {},
) =>
  post(route, `${baseURL}/realtime/client_secrets`, apiKey, body, ClientSecretResponse, options).pipe(
    Effect.map(
      (data): RealtimeTransport => ({
        type: "websocket",
        url: realtimeWebSocketURL(baseURL, model),
        token: data.value,
        expiresAt: data.expires_at,
      }),
    ),
  )
