import { Effect, Schema } from "effect"
import { Api } from "../api.js"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIDecisions } from "../protocols/openai-decisions.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { OpenAIImages, type OpenAIImageSizing } from "../protocols/openai-images.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { ProviderShared } from "../protocols/shared.js"
import { gatewayProtocol } from "../protocols/utils/gateway-protocol.js"
import { XAIImages } from "../protocols/xai-images.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { Framing } from "../route/framing.js"
import type { Protocol } from "../route/protocol.js"
import { type LLMRequest, NativeMetadata, ReasoningEffort } from "../schema/index.js"
import { statelessResponses, type OpenResponsesNativeOptionsInput } from "./open-responses-options.js"

export interface GatewayOptions {
  /** Service-owned options added by the Gateway without requiring an SDK update. */
  readonly [key: string]: unknown
  /** Enables Gateway automatic prompt-cache breakpoint injection (`"auto"`). */
  readonly caching?: "auto" | (string & {})
  /** Provider slugs that are the only ones allowed to serve the request (e.g. `["anthropic", "vertex"]`). */
  readonly only?: ReadonlyArray<string>
  /** Provider slugs specifying the order in which providers are tried (e.g. `["bedrock", "anthropic"]`). */
  readonly order?: ReadonlyArray<string>
  /** Sort candidate providers by cost (`"cost"`), throughput (`"tps"`), or time-to-first-token (`"ttft"`). */
  readonly sort?: "cost" | "tps" | "ttft" | (string & {})
  /** Fallback models to try in order. */
  readonly models?: ReadonlyArray<string | Readonly<Record<string, unknown>>>
  /** Restrict routing to providers with zero data retention agreements. */
  readonly zeroDataRetention?: boolean
  /** Restrict routing to providers that do not train on prompt data. */
  readonly disallowPromptTraining?: boolean
  /**
   * Restrict routing to provider models that satisfy every entry: capability
   * tags (`"implicit-caching"`, `"reasoning"`, `"structured-output"`,
   * `"tool-use"`, `"vision"`) or weight-format filters (`"quantization:fp8"`,
   * `"!quantization:fp8"`).
   */
  readonly has?: ReadonlyArray<
    | "implicit-caching"
    | "reasoning"
    | "structured-output"
    | "tool-use"
    | "vision"
    | `quantization:${string}`
    | `!quantization:${string}`
    | (string & {})
  >
  /** Entity identifier against which Gateway quota is tracked. */
  readonly quotaEntityId?: string
  /** Unified service tier intent (`"flex"` or `"priority"`). */
  readonly serviceTier?: "flex" | "priority" | (string & {})
  /** End-user identifier for spend tracking and attribution. */
  readonly user?: string
  /** User-specified tags for reporting and filtering usage. */
  readonly tags?: ReadonlyArray<string>
  /** Request-scoped BYOK credentials keyed by provider slug, used instead of cached workspace credentials. */
  readonly byok?: Readonly<Record<string, ReadonlyArray<Readonly<Record<string, unknown>>>>>
  /** Preferred inference region for upstream provider routing. */
  readonly inferenceRegion?: string
  /** Per-provider timeouts in milliseconds (e.g. `{ byok: { anthropic: 3000 } }`). */
  readonly providerTimeouts?: {
    readonly [key: string]: unknown
    readonly byok?: Readonly<Record<string, number>>
  }
}

export type NativeOptionsInput = OpenResponsesNativeOptionsInput &
  Omit<AnthropicMessages.OptionsInput, "thinking"> & {
    /** Reasoning configuration for Messages (`thinking`) or Chat (`reasoning.enabled` + `reasoning.max_tokens`). */
    readonly thinking?:
      | AnthropicMessages.OptionsInput["thinking"]
      | {
          readonly type: "enabled" | "adaptive" | "disabled" | (string & {})
          readonly budgetTokens?: number
          readonly budget_tokens?: number
        }
    /** Gateway routing, fallback, BYOK, compliance, and attribution options sent under `body.providerOptions.gateway`. */
    readonly gateway?: GatewayOptions
    /** Provider-specific options forwarded under their upstream namespace in `body.providerOptions` (e.g. `{ anthropic: { ... } }`). */
    readonly upstream?: Readonly<Record<string, Readonly<Record<string, unknown>>>>
    /** Responses API automatic-cache lifetime (`"5m"` or `"1h"`), sent as top-level `cache_ttl`. */
    readonly cacheTTL?: "5m" | "1h" | (string & {})
    /** Responses API count of stable input items to anchor for caching, sent as top-level `cache_anchor_items`. */
    readonly cacheAnchorItems?: number
  }

const GatewayOptionsSchema = Schema.Struct({
  gateway: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  upstream: Schema.optional(NativeMetadata),
  reasoningEffort: Schema.optional(ReasoningEffort),
  thinking: Schema.optional(
    Schema.Struct({
      type: Schema.String,
      budgetTokens: Schema.optional(Schema.Number),
      budget_tokens: Schema.optional(Schema.Number),
    }),
  ),
  cacheTTL: Schema.optional(Schema.String),
  cacheAnchorItems: Schema.optional(Schema.Number),
})
const decodeOptions = ProviderShared.validateWith(Schema.decodeUnknownEffect(GatewayOptionsSchema))

const prepare = (api: "messages" | "responses" | "chat") =>
  Effect.fnUntraced(function* (request: LLMRequest) {
    const options = yield* decodeOptions(request.native ?? {})
    const providerOptions = (() => {
      if (!options.upstream && !options.gateway) return undefined
      if (!options.gateway) return options.upstream
      return { ...options.upstream, gateway: options.gateway }
    })()
    switch (api) {
      case "messages": {
        const effort = options.reasoningEffort
        if (effort === undefined) return { request, body: { providerOptions } }
        const enabled = effort !== "none"
        const thinking = request.native?.thinking ?? { type: enabled ? "adaptive" : "disabled" }
        const next = {
          ...request,
          native: {
            ...request.native,
            effort: enabled ? effort : undefined,
            thinking,
          },
        }
        return { request: next, body: { providerOptions } }
      }
      case "responses":
        return {
          request,
          body: {
            providerOptions,
            cache_ttl: options.cacheTTL,
            cache_anchor_items: options.cacheAnchorItems,
          },
        }
      case "chat": {
        if (!options.thinking) return { request, body: { providerOptions } }
        const reasoning = {
          enabled: options.thinking.type !== "disabled",
          max_tokens: options.thinking.budgetTokens ?? options.thinking.budget_tokens,
        }
        return { request, body: { providerOptions, reasoning } }
      }
    }
  })

// The `native` keys each `prepare` case maps; Anthropic Messages maps `thinking` itself.
const gatewayKeys = {
  messages: ["gateway", "upstream", "reasoningEffort"],
  responses: ["gateway", "upstream", "cacheTTL", "cacheAnchorItems"],
  chat: ["gateway", "upstream", "thinking"],
} satisfies Record<string, ReadonlyArray<keyof typeof GatewayOptionsSchema.Type>>

const api = <const Name extends string, Body, Event, State>(input: {
  readonly name: Name
  readonly id: string
  readonly protocol: Protocol<Body, string, Event, State>
  readonly api: "messages" | "responses" | "chat"
  readonly path: string
  readonly framing: Framing.Definition<string>
}) =>
  Api.http({
    name: input.name,
    kind: "language",
    protocol: gatewayProtocol(input.protocol, {
      id: input.id,
      prepare: prepare(input.api),
      nativeKeys: gatewayKeys[input.api],
    }),
    path: input.path,
    framing: input.framing,
    headers: ({ request }): Record<string, string> =>
      request.affinity ? { "x-session-affinity": request.affinity } : {},
  })

// The Gateway passes `size` through to most image models, but Grok ignores it and renders 1024x1024; it only reads
// sizing from `providerOptions.xai`.
const imageSizing: OpenAIImageSizing = (request) => {
  if (!/^(spacexai|xai)\//.test(request.model.id)) return OpenAIImages.pixelSize(request)
  if (request.aspect === undefined && request.resolution === undefined) return undefined
  return { providerOptions: { xai: { aspect_ratio: request.aspect, resolution: XAIImages.resolution(request) } } }
}

export const vercelAIGateway = Provider.make({
  id: "vercel-ai-gateway",
  baseURL: "https://ai-gateway.vercel.sh/v1",
  auth: Provider.apiKey(["AI_GATEWAY_API_KEY", "VERCEL_OIDC_TOKEN"]),
  apis: {
    language: [
      api({
        name: "messages",
        id: "vercel-ai-gateway-messages",
        protocol: AnthropicMessages.protocol,
        api: "messages",
        path: "/messages",
        framing: AnthropicMessages.framing,
      }).with<NativeOptionsInput>({
        options: { http: { headers: { "anthropic-version": "2023-06-01" } } },
        // Recorded Gateway translations for non-Claude models return thinking with empty signatures.
        compatibility: (modelID) => ({ requireSignature: modelID.startsWith("anthropic/") }),
        cachePolicy: "gateway",
      }),
      api({
        name: "responses",
        id: "vercel-ai-gateway-responses",
        protocol: OpenResponses.protocol,
        api: "responses",
        path: "/responses",
        framing: Framing.sse,
      }).with<NativeOptionsInput>({ options: statelessResponses }),
      api({
        name: "chat-completions",
        id: "vercel-ai-gateway-chat",
        protocol: OpenAIChat.protocol,
        api: "chat",
        path: "/chat/completions",
        framing: OpenAIChat.framing,
      }).with<NativeOptionsInput>({ compatibility: { reasoningField: "reasoning" } }),
    ],
    image: OpenAIImages.variant({ sizing: imageSizing }),
    decision: OpenAIDecisions.api,
    embedding: OpenAIEmbeddings.api,
  },
})

export type Settings = Provider.SettingsOf<typeof vercelAIGateway>

/** Each family uses the API whose Gateway translation carries its reasoning state across turns. */
export const model: ProviderPackage.Model<Settings, NativeOptionsInput> = (modelID, settings) =>
  vercelAIGateway(settings).model(modelID, {
    api: /^(openai\/gpt-|spacexai\/grok-)/.test(modelID)
      ? "responses"
      : modelID.startsWith("meta/muse-")
        ? "chat-completions"
        : "messages",
  })

export * as VercelAIGateway from "./vercel-ai-gateway.js"
