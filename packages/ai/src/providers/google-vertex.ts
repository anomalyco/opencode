import type { AnyAuthClient, GoogleAuthOptions } from "google-auth-library"
import { Config, Effect, Option, Redacted, Schema, Struct } from "effect"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { Gemini } from "../protocols/gemini.js"
import { GoogleImages } from "../protocols/google-images.js"
import { GoogleInteractions } from "../protocols/google-interactions.js"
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
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { Auth, MissingCredentialError } from "../route/auth.js"
import { Protocol } from "../route/protocol.js"
import { HttpTransport } from "../route/transport/index.js"
import { ProviderConfigurationError, ProviderID, type LLMRequest } from "../schema/index.js"
import { statelessResponses, type OpenResponsesProviderOptionsInput } from "./open-responses-options.js"
import type { OpenAIProviderOptionsInput } from "./openai-options.js"

export type { VertexOptionsInput as GoogleVertexEmbeddingOptions } from "../protocols/google-vertex-embed-content.js"
export type { OptionsInput as GoogleVertexPredictEmbeddingOptions } from "../protocols/google-vertex-predict-embeddings.js"
export type GoogleInteractionsOptionsInput = GoogleInteractions.OptionsInput
export type AnthropicOptionsInput = AnthropicMessages.OptionsInput
export type AnthropicProviderOptionsInput = AnthropicMessages.ProviderOptionsInput
export type AnthropicThinkingInput = AnthropicMessages.ThinkingInput

export interface GeminiOptionsInput extends Gemini.OptionsInput {
  readonly labels?: Readonly<Record<string, string>>
}

export type GeminiProviderOptionsInput = GeminiOptionsInput

export interface Location {
  readonly baseURL?: string
  readonly location?: string
  readonly project?: string
}

/** Gemini, Interactions, images and embeddings take project credentials or an Express Mode API key. */
export type Settings<Options = GeminiProviderOptionsInput> = ProviderPackage.Settings &
  Options &
  Location &
  (
    | { readonly accessToken?: string; readonly apiKey?: never }
    | { readonly accessToken?: never; readonly apiKey?: string }
  )

/** Chat, Responses, Anthropic Messages and Mistral take project credentials only. */
export type OAuthSettings<Options> = ProviderPackage.Settings &
  Options &
  Location & {
    readonly accessToken?: string
    readonly apiKey?: never
  }

type VertexEmbeddingOptions = VertexOptionsInput & PredictOptionsInput

const SCOPE = "https://www.googleapis.com/auth/cloud-platform"
const ID = ProviderID.make("google-vertex")
const EXPRESS_BASE_URL = "https://aiplatform.googleapis.com/v1/publishers/google"

export const loadADCClient = async (project?: string) => {
  const { GoogleAuth } = await import("google-auth-library")
  // google-auth-library 10.5.0 ignores CLOUDSDK_CONFIG during ADC file discovery.
  // Fix this in shipped AI code: a repository-level Bun dependency patch would not
  // reach npm or Bun consumers of the published @opencode/ai package.
  // Override only the well-known-file lookup: keyFilename bypasses ADC's quota-project
  // preparation. Keep explicit credentials and metadata fallback in Google's ADC chain.
  class CloudSDKAuth extends GoogleAuth {
    override async _tryGetApplicationCredentialsFromWellKnownFile(options?: GoogleAuthOptions["clientOptions"]) {
      const config = process.env.CLOUDSDK_CONFIG
      if (!config) return super._tryGetApplicationCredentialsFromWellKnownFile(options)
      // Keep local filesystem helpers lazy for explicitly authenticated Worker callers;
      // this ADC-file lookup itself requires a Node-compatible filesystem.
      const { existsSync } = await import("node:fs")
      const { homedir } = await import("node:os")
      const { join } = await import("node:path")
      const directory = config === "~" ? homedir() : config.startsWith("~/") ? join(homedir(), config.slice(2)) : config
      const file = join(directory, "application_default_credentials.json")
      if (!existsSync(file)) return null
      return this._getApplicationCredentialsFromFilePath(file, options)
    }
  }
  return new CloudSDKAuth({ projectId: project, scopes: [SCOPE] }).getClient()
}

// A value from settings, or one read from the environment when a request is sent.
type Lazy<A> = A | Effect.Effect<A, ProviderConfigurationError>

const chain = <A, B>(value: Lazy<A>, f: (value: A) => Lazy<B>): Lazy<B> =>
  Effect.isEffect(value) ? value.pipe(Effect.flatMap((resolved) => Effect.suspend(() => lift(f(resolved))))) : f(value)

const lift = <A>(value: Lazy<A>) => (Effect.isEffect(value) ? value : Effect.succeed(value))

const env = (names: ReadonlyArray<string>) =>
  Effect.forEach(names, (name) => Config.option(Config.String(name)).pipe(Effect.map(Option.getOrUndefined))).pipe(
    Effect.map((values) => values.find((value) => value !== undefined)),
    Effect.mapError((error) => new ProviderConfigurationError({ provider: ID, message: error.message })),
  )

const fail = (message: string) => Effect.fail(new ProviderConfigurationError({ provider: ID, message }))

export const host = (location: string) => {
  if (location === "global") return "aiplatform.googleapis.com"
  // Jurisdictional multi-regions use Regional Endpoint Platform domains.
  if (location === "eu" || location === "us") return `aiplatform.${location}.rep.googleapis.com`
  return `${location}-aiplatform.googleapis.com`
}

const VertexSettings = Schema.Struct({
  accessToken: Schema.optional(Schema.String),
  apiKey: Schema.optional(Schema.String),
  baseURL: Schema.optional(Schema.String),
  location: Schema.optional(Schema.String),
  project: Schema.optional(Schema.String),
})

const adc = (project: Lazy<string | undefined>) => {
  let client: Promise<AnyAuthClient> | undefined
  return Auth.effect(
    lift(project).pipe(
      Effect.mapError((error) => new MissingCredentialError("Google Application Default Credentials", error.message)),
      Effect.flatMap((resolved) =>
        Effect.tryPromise({
          try: async () => {
            client ??= loadADCClient(resolved)
            const token = await (await client).getAccessToken()
            if (!token.token) throw new Error("Google ADC returned an empty access token")
            return Redacted.make(token.token)
          },
          catch: () => new MissingCredentialError("Google Application Default Credentials"),
        }),
      ),
    ),
  ).bearer()
}

const tuned = (modelID: string) => modelID.startsWith("endpoints/")

const gemini = {
  ...Gemini.api,
  protocol: {
    ...Gemini.protocol,
    body: {
      ...Gemini.protocol.body,
      from: Effect.fn("GoogleVertex.fromRequest")(function* (request: LLMRequest) {
        const { serviceTier: _, ...body } = yield* Gemini.protocol.body.from(request)
        const value = request.providerOptions?.labels
        const labels = ProviderShared.isRecord(value)
          ? Object.fromEntries(
              Object.entries(value).filter((entry): entry is [string, string] => typeof entry[1] === "string"),
            )
          : undefined
        return { ...body, labels }
      }),
    },
  },
  path: ({ request }: { readonly request: LLMRequest }) => {
    const model = request.model.id
    return `/${tuned(model) ? model : `models/${model}`}:streamGenerateContent?alt=sse`
  },
  headers: serviceTierHeader,
}

function serviceTierHeader({ request }: { readonly request: LLMRequest }): Record<string, string> {
  const serviceTier = request.providerOptions?.serviceTier
  return typeof serviceTier === "string" ? { "x-vertex-ai-llm-shared-request-type": serviceTier } : {}
}

const VERSION = "vertex-2023-10-16" as const

const messages = {
  ...AnthropicMessages.api,
  protocol: Protocol.make({
    id: AnthropicMessages.protocol.id,
    body: {
      schema: Schema.Struct({
        ...Struct.omit(AnthropicMessages.AnthropicMessagesBody.fields, ["model"]),
        anthropic_version: Schema.Literal(VERSION),
      }),
      from: (request) =>
        AnthropicMessages.protocol.body
          .from(request)
          .pipe(Effect.map((body) => ({ ...Struct.omit(body, ["model"]), anthropic_version: VERSION }))),
    },
    stream: AnthropicMessages.protocol.stream,
    supportsEffortUpdates: AnthropicMessages.protocol.supportsEffortUpdates,
    toolUpdates: AnthropicMessages.protocol.toolUpdates,
  }),
  path: ({ request }: { readonly request: LLMRequest }) => `/${request.model.id}:streamRawPredict`,
  transport: AnthropicMessages.transport<
    Omit<AnthropicMessages.AnthropicMessagesBody, "model"> & { readonly anthropic_version: typeof VERSION }
  >(),
}

// Mistral on Vertex takes the Mistral chat body, model included, through the publisher's streamRawPredict method.
// Vertex validates the body strictly and rejects prompt_cache_key, which Mistral's own API accepts.
const mistral = {
  ...MistralChat.api,
  protocol: Protocol.make({
    id: MistralChat.protocol.id,
    body: {
      schema: Schema.Struct(Struct.omit(MistralChat.MistralBody.fields, ["prompt_cache_key"])),
      from: (request) =>
        MistralChat.protocol.body.from(request).pipe(Effect.map((body) => Struct.omit(body, ["prompt_cache_key"]))),
    },
    stream: MistralChat.protocol.stream,
  }),
  path: ({ request }: { readonly request: LLMRequest }) => `/${request.model.id}:streamRawPredict`,
  transport: HttpTransport.sseJson.with<Omit<MistralChat.MistralBody, "prompt_cache_key">>().with({
    framing: MistralChat.framing,
  }),
}

/**
 * Google Vertex AI in `project` and `location`, which fall back to `GOOGLE_VERTEX_PROJECT`, `GOOGLE_CLOUD_PROJECT`,
 * `GCP_PROJECT`, `GCLOUD_PROJECT` and `GOOGLE_VERTEX_LOCATION`, `GOOGLE_CLOUD_LOCATION`, `VERTEX_LOCATION`, then
 * `global`. Gemini, Interactions, images and embeddings also take an Express Mode `apiKey`, or
 * `GOOGLE_VERTEX_API_KEY` when neither credentials nor a project or location are configured; every other API uses an
 * `accessToken` or Application Default Credentials. The environment is read when a request is sent.
 */
export const googleVertex = (input: Partial<Settings<Readonly<Record<string, unknown>>>> = {}) => {
  const { accessToken, apiKey, baseURL, location, project, ...settings } = input
  const decoded = Schema.decodeUnknownExit(VertexSettings)({ accessToken, apiKey, baseURL, location, project })
  const invalid =
    decoded._tag === "Failure"
      ? `Invalid google-vertex settings: ${String(decoded.cause)}`
      : apiKey !== undefined && accessToken !== undefined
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
    accessToken !== undefined
      ? undefined
      : apiKey !== undefined
        ? apiKey
        : project !== undefined || location !== undefined
          ? undefined
          : env(["GOOGLE_VERTEX_API_KEY"])
  const at = (url: (project: string, location: string) => string): Lazy<string> =>
    chain(region, (resolved) =>
      chain(scope, (value) =>
        value ? url(value, resolved) : fail("Google Vertex requires a project when baseURL is not configured"),
      ),
    )
  const oauth = accessToken === undefined ? adc(scope) : Auth.bearer(accessToken)
  const auth = Effect.isEffect(key)
    ? Auth.custom((request) =>
        key.pipe(
          Effect.orElseSucceed(() => undefined),
          Effect.flatMap((resolved) =>
            Auth.toEffect(resolved === undefined ? oauth : Auth.header("x-goog-api-key", resolved))(request),
          ),
        ),
      )
    : key === undefined
      ? oauth
      : Auth.header("x-goog-api-key", key)
  // Gemini, images and `:predict` embeddings; tuned models are deployed to `endpoints/{id}` outside `publishers/google`.
  const publisher = (modelID: string): Lazy<string> => {
    if (invalid !== undefined) return fail(invalid)
    return chain(key, (resolved) => {
      if (resolved !== undefined && tuned(modelID))
        return fail("Google Vertex tuned models do not support Express Mode API keys")
      if (baseURL !== undefined) return baseURL
      if (resolved !== undefined) return EXPRESS_BASE_URL
      return chain(region, (value) =>
        at(
          (project) =>
            `https://${host(value)}/v1beta1/projects/${project}/locations/${value}${tuned(modelID) ? "" : "/publishers/google"}`,
        ),
      )
    })
  }
  const oauthOnly = (label: string, url: (project: string, location: string) => string): Lazy<string> => {
    if (decoded._tag === "Failure") return fail(`Invalid google-vertex settings: ${String(decoded.cause)}`)
    if (apiKey !== undefined) return fail(`Google Vertex ${label} does not support API keys`)
    return baseURL ?? at(url)
  }
  const openapi = (project: string, location: string) =>
    `https://aiplatform.googleapis.com/v1/projects/${project}/locations/${location}/endpoints/openapi`
  return Provider.make({
    id: ID,
    metadataKey: "vertex",
    auth,
    apis: {
      language: [
        gemini.with<GeminiProviderOptionsInput>({ baseURL: publisher }),
        { ...GoogleInteractions.api, headers: serviceTierHeader }.with<GoogleInteractions.ProviderOptionsInput>({
          query: { alt: "sse" },
          baseURL:
            invalid !== undefined
              ? fail(invalid)
              : (baseURL ??
                chain(key, (resolved) =>
                  chain(region, (value) =>
                    resolved === undefined
                      ? at((project) => `https://${host(value)}/v1beta1/projects/${project}/locations/${value}`)
                      : `https://${host(value)}/v1beta1/locations/${value}`,
                  ),
                )),
        }),
        OpenAIChat.api.with<OpenAIProviderOptionsInput>({ baseURL: oauthOnly("Chat", openapi), auth: oauth }),
        OpenResponses.api.with<OpenResponsesProviderOptionsInput>({
          baseURL: oauthOnly("Responses", openapi),
          auth: oauth,
          options: statelessResponses,
        }),
        messages.with<AnthropicMessages.ProviderOptionsInput>({
          baseURL: oauthOnly(
            "Messages",
            (project, location) =>
              `https://${host(location)}/v1/projects/${project}/locations/${location}/publishers/anthropic/models`,
          ),
          auth: oauth,
        }),
        mistral.with<MistralChat.ProviderOptionsInput>({
          baseURL: oauthOnly(
            "Mistral",
            (project, location) =>
              `https://${host(location)}/v1/projects/${project}/locations/${location}/publishers/mistralai/models`,
          ),
          auth: oauth,
        }),
      ],
      image: GoogleImages.api.with({ baseURL: publisher }),
      embedding: [
        // `gemini-embedding-001` takes one text per `:predict` request.
        GoogleVertexPredictEmbeddings.api.with<VertexEmbeddingOptions>({
          baseURL: publisher,
          maxValues: (modelID) => (modelID.startsWith("gemini-embedding-001") ? 1 : MAX_INSTANCES),
        }),
        GoogleVertexEmbedContent.api.with<VertexEmbeddingOptions>({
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

export const model: ProviderPackage.Model<Settings, GeminiProviderOptionsInput> = Provider.entrypoint(googleVertex)

export * as GoogleVertex from "./google-vertex.js"
