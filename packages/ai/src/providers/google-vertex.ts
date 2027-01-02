import { configurationError } from "../provider-error.js"
import type { AnyAuthClient } from "google-auth-library"
import { Config, Effect, Option, Struct } from "effect"
import { Headers } from "effect/http"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { Gemini } from "../protocols/gemini.js"
import { GoogleDecisions } from "../protocols/google-decisions.js"
import { GoogleImages } from "../protocols/google-images.js"
import { GoogleInteractions } from "../protocols/google-interactions.js"
import { GoogleInteractionsImages } from "../protocols/google-interactions-images.js"
import { GoogleSpeech } from "../protocols/google-speech.js"
import { GoogleTranscription } from "../protocols/google-transcription.js"
import { GoogleVertexEmbedContent, type VertexOptionsInput } from "../protocols/google-vertex-embed-content.js"
import {
  GoogleVertexPredictEmbeddings,
  MAX_INSTANCES,
  type OptionsInput as PredictOptionsInput,
} from "../protocols/google-vertex-predict-embeddings.js"
import { MistralChat } from "../protocols/mistral-chat.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { ProviderShared } from "../protocols/shared.js"
import { GoogleADC } from "../protocols/utils/google-adc.js"
import { Provider } from "../provider.js"
import { Secret, type ApiKeyInput } from "../secret.js"
import { Auth } from "../route/auth.js"
import { causeChain, networkError } from "../route/executor-service.js"
import { Protocol } from "../route/protocol.js"
import { HttpTransport } from "../route/transport/http.js"
import { AIError, ProviderID, type TextRequest } from "../schema/index.js"
import catalog from "./catalog/google-vertex.json" with { type: "json" }
import { statelessResponses, type OpenResponsesNativeOptionsInput } from "./open-responses-options.js"
import type { OpenAINativeOptionsInput } from "./openai-options.js"

export type { VertexOptionsInput as GoogleVertexEmbeddingOptions } from "../protocols/google-vertex-embed-content.js"
export type { OptionsInput as GoogleVertexPredictEmbeddingOptions } from "../protocols/google-vertex-predict-embeddings.js"
export type GoogleInteractionsOptionsInput = GoogleInteractions.OptionsInput
export type {
  GoogleInteractionsImageAnnotation,
  GoogleInteractionsImageOptions,
  GoogleInteractionsImageResponseFormat,
} from "../protocols/google-interactions-images.js"
export type AnthropicOptionsInput = AnthropicMessages.OptionsInput
export type AnthropicNativeOptionsInput = AnthropicMessages.NativeOptionsInput
export type AnthropicThinkingInput = AnthropicMessages.ThinkingInput

export interface GeminiOptionsInput extends Gemini.OptionsInput {
  readonly labels?: Readonly<Record<string, string>>
}

export type GeminiNativeOptionsInput = GeminiOptionsInput

export interface Location {
  readonly baseURL?: string
  readonly location?: string
  readonly project?: string
}

/** Chat, Responses, Anthropic Messages and Mistral take project credentials only, or none with `apiKey: false`. */
export type OAuthSettings<Options> = Provider.Settings<Options> &
  Location & {
    readonly accessToken?: ApiKeyInput
    readonly apiKey?: false
  }

type VertexEmbeddingOptions = VertexOptionsInput & PredictOptionsInput

const ID = ProviderID.make("google-vertex")
const EXPRESS_BASE_URL = "https://aiplatform.googleapis.com/v1/publishers/google"

// A value from settings, or one read from the environment when it is needed.
type Lazy<A> = A | Effect.Effect<A, AIError>

const chain = <A, B>(value: Lazy<A>, f: (value: A) => Lazy<B>): Lazy<B> =>
  Effect.isEffect(value) ? value.pipe(Effect.flatMap((resolved) => Effect.suspend(() => lift(f(resolved))))) : f(value)

const lift = <A>(value: Lazy<A>) => (Effect.isEffect(value) ? value : Effect.succeed(value))

const env = (names: ReadonlyArray<string>) =>
  Effect.forEach(names, (name) => Config.option(Config.String(name)).pipe(Effect.map(Option.getOrUndefined))).pipe(
    Effect.map((values) => values.find((value) => value !== undefined)),
    Effect.mapError((error) => configurationError(ID, error.message)),
  )

const fail = (message: string) => Effect.fail(configurationError(ID, message))

const host = (location: string) => {
  if (location === "global") return "aiplatform.googleapis.com"
  // Jurisdictional multi-regions use Regional Endpoint Platform domains.
  if (location === "eu" || location === "us") return `aiplatform.${location}.rep.googleapis.com`
  return `${location}-aiplatform.googleapis.com`
}

const adc = (project: Lazy<string | undefined>) => {
  let client: Promise<AnyAuthClient> | undefined
  return Auth.custom((input) =>
    lift(project).pipe(
      Effect.mapError((error) => adcError(error.message, error)),
      Effect.flatMap((resolved) =>
        Effect.tryPromise({
          try: async () => {
            // A failed load is dropped so the next request tries again, e.g. after `gcloud auth application-default login`.
            client ??= GoogleADC.loadClient(resolved).catch((error: unknown) => {
              client = undefined
              throw error
            })
            const token = await (await client).getAccessToken()
            if (!token.token) throw new Error("Google ADC returned an empty access token")
            return token.token
          },
          // A connection, DNS, or timeout failure reaching the token endpoint is retryable, not a credential problem.
          catch: (cause) => {
            const message = cause instanceof Error ? cause.message : String(cause)
            if (isTimeoutError(cause)) {
              return new AIError({ reason: new AIError.Timeout({ message, cause, operation: "request" }) })
            }
            return networkError(cause, "request") ?? adcError(message, cause)
          },
        }),
      ),
      Effect.map((token) =>
        Headers.has(Headers.fromInput(input.request.http?.headers), "authorization")
          ? input.headers
          : Headers.set(input.headers, "authorization", `Bearer ${token}`),
      ),
    ),
  )
}

const isTimeoutError = (error: unknown) =>
  causeChain(error).some((item) => {
    if (!ProviderShared.isRecord(item)) return false
    if (item.name === "TimeoutError" || item.code === "TimeoutError") return true
    // On Node.js a timed-out token request rejects with a plain AbortError. Only its signal says it was a timeout.
    const signal = ProviderShared.isRecord(item.config) ? item.config.signal : undefined
    return signal instanceof AbortSignal && signal.aborted && signal.reason?.name === "TimeoutError"
  })

const adcError = (detail: string, cause: unknown) =>
  new AIError({
    reason: new AIError.Authentication({ message: `Google Application Default Credentials: ${detail}`, cause }),
  })

const tuned = (modelID: string) => modelID.startsWith("endpoints/")

const gemini = {
  ...Gemini.api,
  protocol: Protocol.extend(Gemini.protocol, {
    nativeKeys: ["labels"],
    from: Effect.fn("GoogleVertex.fromRequest")(function* (request: TextRequest, base) {
      const { serviceTier: _, ...body } = yield* base(request)
      const value = request.native?.labels
      const labels = ProviderShared.isRecord(value)
        ? Object.fromEntries(
            Object.entries(value).filter((entry): entry is [string, string] => typeof entry[1] === "string"),
          )
        : undefined
      return { ...body, labels }
    }),
  }),
  path: ({ request }: { readonly request: TextRequest }) => {
    const model = request.model.id
    return `/${tuned(model) ? model : `models/${model}`}:streamGenerateContent?alt=sse`
  },
  headers: serviceTierHeader,
}

function serviceTierHeader({ request }: { readonly request: TextRequest }): Record<string, string> {
  const serviceTier = request.native?.serviceTier
  return typeof serviceTier === "string" ? { "x-vertex-ai-llm-shared-request-type": serviceTier } : {}
}

const VERSION = "vertex-2023-10-16" as const

const messages = {
  ...AnthropicMessages.api,
  protocol: Protocol.extend(AnthropicMessages.protocol, {
    from: (request, base) =>
      base(request).pipe(Effect.map((body) => ({ ...Struct.omit(body, ["model"]), anthropic_version: VERSION }))),
  }),
  path: ({ request }: { readonly request: TextRequest }) => `/${request.model.id}:streamRawPredict`,
  transport: AnthropicMessages.transport<
    Omit<AnthropicMessages.AnthropicMessagesBody, "model"> & { readonly anthropic_version: typeof VERSION }
  >(),
}

// Mistral on Vertex takes the Mistral chat body, model included, through the publisher's streamRawPredict method.
// Vertex validates the body strictly and rejects prompt_cache_key, which Mistral's own API accepts.
const mistral = {
  ...MistralChat.api,
  protocol: Protocol.extend(MistralChat.protocol, {
    from: (request, base) => base(request).pipe(Effect.map((body) => Struct.omit(body, ["prompt_cache_key"]))),
  }),
  path: ({ request }: { readonly request: TextRequest }) => `/${request.model.id}:streamRawPredict`,
  transport: HttpTransport.sseJson.with<Omit<MistralChat.MistralBody, "prompt_cache_key">>().with({
    framing: MistralChat.framing,
  }),
}

/**
 * Google Vertex AI in `project` and `location`, which fall back to `GOOGLE_VERTEX_PROJECT`, `GOOGLE_CLOUD_PROJECT`,
 * `GCP_PROJECT`, `GCLOUD_PROJECT` and `GOOGLE_VERTEX_LOCATION`, `GOOGLE_CLOUD_LOCATION`, `VERTEX_LOCATION`, then
 * `global`. Gemini, Interactions, decisions, images, speech, transcription and embeddings take an Express Mode `apiKey`, or
 * `GOOGLE_VERTEX_API_KEY` when neither credentials nor a project or location are configured; every other API uses an
 * `accessToken` or Application Default Credentials. `apiKey: false` sends neither, so the caller's own `authorization`
 * header is the credential. The project, location and Express Mode key's presence are read when a model is made;
 * credentials when a request is sent.
 */
export const googleVertex = (
  input: Provider.Settings<GeminiNativeOptionsInput> &
    Location &
    // Gemini, Interactions, decisions, images, speech, transcription and embeddings also accept an Express Mode API key.
    (| { readonly accessToken?: ApiKeyInput; readonly apiKey?: false }
      | { readonly accessToken?: never; readonly apiKey?: ApiKeyInput }
    ) = {},
) => {
  const { accessToken, apiKey, baseURL, location, project, ...settings } = input
  const invalid =
    apiKey !== undefined && apiKey !== false && accessToken !== undefined
      ? "Google Vertex apiKey cannot be combined with accessToken or auth"
      : undefined
  const region: Lazy<string> =
    location ??
    env(["GOOGLE_VERTEX_LOCATION", "GOOGLE_CLOUD_LOCATION", "VERTEX_LOCATION"]).pipe(
      Effect.map((value) => value ?? "global"),
    )
  const scope: Lazy<string | undefined> =
    project ?? env(["GOOGLE_VERTEX_PROJECT", "GOOGLE_CLOUD_PROJECT", "GCP_PROJECT", "GCLOUD_PROJECT"])
  // Same precedence as Google's Gen AI SDK: an explicit project or location selects Google credentials, so an
  // ambient API key cannot replace them.
  const key: Lazy<string | undefined> =
    accessToken !== undefined || apiKey === false
      ? undefined
      : apiKey !== undefined
        ? Secret.value(apiKey)
        : project !== undefined || location !== undefined
          ? undefined
          : env(["GOOGLE_VERTEX_API_KEY"])
  const at = (url: (project: string, location: string) => string): Lazy<string> =>
    chain(region, (resolved) =>
      chain(scope, (value) =>
        value ? url(value, resolved) : fail("Google Vertex requires a project when baseURL is not configured"),
      ),
    )
  const oauth = accessToken !== undefined ? Auth.bearer(accessToken) : apiKey === false ? Auth.none : adc(scope)
  const expressKey = Provider.apiKey([], { header: "x-goog-api-key" })
  const apiKeyAuth = (credential: Auth.Credential) => Auth.fromApiKey(expressKey, credential)
  const auth = Auth.withKey(
    Effect.isEffect(key)
      ? Auth.custom((request) =>
          key.pipe(
            Effect.mapError(
              (error) =>
                new AIError({
                  reason: new AIError.Authentication({
                    message: `Failed to resolve auth config: ${error.message}`,
                    cause: error,
                  }),
                }),
            ),
            Effect.flatMap((resolved) =>
              Auth.toEffect(resolved === undefined ? oauth : apiKeyAuth(Auth.apiKeyCredential([], resolved)))(request),
            ),
          ),
        )
      : key === undefined
        ? oauth
        : apiKeyAuth(Auth.apiKeyCredential([], key)),
    apiKeyAuth,
  )
  // Gemini, images and `:predict` embeddings; tuned models are deployed to `endpoints/{id}` outside `publishers/google`.
  const publisher = (modelID: string): Lazy<string> => {
    if (invalid !== undefined) return fail(invalid)
    return chain(key, (resolved) => {
      if (resolved !== undefined && tuned(modelID))
        return fail("Google Vertex tuned models do not support Express Mode API keys")
      if (baseURL !== undefined && baseURL !== null) return baseURL
      // An empty key still authenticates as Express Mode but keeps the project URL.
      if (resolved) return EXPRESS_BASE_URL
      return chain(region, (value) =>
        at(
          (project) =>
            `https://${host(value)}/v1beta1/projects/${project}/locations/${value}${tuned(modelID) ? "" : "/publishers/google"}`,
        ),
      )
    })
  }
  const oauthOnly = (label: string, url: (project: string, location: string) => string): Lazy<string> => {
    if (apiKey !== undefined && apiKey !== false) return fail(`Google Vertex ${label} does not support API keys`)
    return baseURL ?? at(url)
  }
  const interactions =
    invalid !== undefined
      ? fail(invalid)
      : (baseURL ??
        chain(key, (resolved) =>
          chain(region, (value) =>
            resolved === undefined
              ? at((project) => `https://${host(value)}/v1beta1/projects/${project}/locations/${value}`)
              : `https://${host(value)}/v1beta1/locations/${value}`,
          ),
        ))
  const openapi = (project: string, location: string) =>
    `https://aiplatform.googleapis.com/v1/projects/${project}/locations/${location}/endpoints/openapi`
  return Provider.make({
    id: ID,
    metadataKey: "vertex",
    catalog,
    apis: {
      language: [
        gemini.with<GeminiNativeOptionsInput>({ baseURL: publisher, auth }),
        { ...GoogleInteractions.api, headers: serviceTierHeader }.with<GoogleInteractions.NativeOptionsInput>({
          auth,
          query: { alt: "sse" },
          baseURL: interactions,
        }),
        OpenAIChat.api.with<OpenAINativeOptionsInput>({ baseURL: oauthOnly("Chat", openapi), auth: oauth }),
        OpenResponses.api.with<OpenResponsesNativeOptionsInput>({
          baseURL: oauthOnly("Responses", openapi),
          auth: oauth,
          options: statelessResponses,
        }),
        messages.with<AnthropicMessages.NativeOptionsInput>({
          baseURL: oauthOnly(
            "Messages",
            (project, location) =>
              `https://${host(location)}/v1/projects/${project}/locations/${location}/publishers/anthropic/models`,
          ),
          auth: oauth,
        }),
        mistral.with<MistralChat.NativeOptionsInput>({
          baseURL: oauthOnly(
            "Mistral",
            (project, location) =>
              `https://${host(location)}/v1/projects/${project}/locations/${location}/publishers/mistralai/models`,
          ),
          auth: oauth,
        }),
      ],
      image: [
        GoogleImages.api.with({ baseURL: publisher, auth }),
        GoogleInteractionsImages.api.with({ baseURL: interactions, auth }),
      ],
      speech: GoogleSpeech.api.with({ baseURL: publisher, auth }),
      decision: GoogleDecisions.api.with<GoogleDecisions.OptionsInput>({ baseURL: interactions, auth }),
      transcription: GoogleTranscription.api.with({ baseURL: publisher, auth }),
      embedding: [
        // `gemini-embedding-001` takes one text per `:predict` request.
        GoogleVertexPredictEmbeddings.api.with<VertexEmbeddingOptions>({
          baseURL: publisher,
          auth,
          maxValues: (modelID) => (modelID.startsWith("gemini-embedding-001") ? 1 : MAX_INSTANCES),
        }),
        GoogleVertexEmbedContent.api.with<VertexEmbeddingOptions>({
          auth,
          baseURL: (modelID) =>
            chain(key, (resolved) =>
              resolved !== undefined && baseURL === undefined && !tuned(modelID) && invalid === undefined
                ? fail("Google Vertex embedContent does not support Express Mode API keys; use project credentials")
                : publisher(modelID),
            ),
        }),
      ],
    },
  })(settings)
}

export type Settings = Provider.SettingsOf<typeof googleVertex>

export const model = Provider.entrypoint(googleVertex)

export * as GoogleVertex from "./google-vertex.js"
