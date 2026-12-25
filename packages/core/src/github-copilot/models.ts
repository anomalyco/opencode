export * as CopilotModels from "./models.js"

import { Money } from "@opencode/schema/money"
import { Effect, Option, Schema } from "effect"
import { Headers, HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { Model } from "../model.js"
import { Provider } from "../provider.js"
import { Variant } from "../variant.js"

export const apiVersion = "2026-08-01"

const decodeDecision = Schema.decodeUnknownOption(
  Schema.Struct({
    id: Schema.NonEmptyString,
    name: Schema.NonEmptyString,
    supported_endpoints: Schema.Array(Schema.String),
    policy: Schema.optional(Schema.Struct({ state: Schema.String })),
    capabilities: Schema.Struct({
      type: Schema.Literal("decisions"),
      family: Schema.NonEmptyString,
      limits: Schema.optional(
        Schema.Struct({
          max_context_window_tokens: Schema.optional(Schema.Int),
          max_prompt_tokens: Schema.optional(Schema.Int),
        }),
      ),
    }),
  }),
)

const RemoteModel = Schema.Struct({
  model_picker_enabled: Schema.Boolean,
  is_chat_fallback: Schema.optional(Schema.Boolean),
  auto: Schema.optional(Schema.Boolean),
  id: Schema.String,
  name: Schema.String,
  version: Schema.String,
  supported_endpoints: Schema.optional(Schema.Array(Schema.String)),
  policy: Schema.optional(Schema.Struct({ state: Schema.optional(Schema.String) })),
  billing: Schema.optional(
    Schema.Struct({
      auto_discount: Schema.optional(Schema.Number),
      token_prices: Schema.optional(
        Schema.Struct({
          batch_size: Schema.Number,
          default: Schema.Struct({
            // API version 2026-08-01 renamed cache_price to cache_read_price.
            cache_price: Schema.optional(Schema.Number),
            cache_read_price: Schema.optional(Schema.Number),
            input_price: Schema.Number,
            output_price: Schema.Number,
          }),
        }),
      ),
    }),
  ),
  capabilities: Schema.Struct({
    type: Schema.optional(Schema.String),
    family: Schema.String,
    limits: Schema.optional(
      Schema.Struct({
        max_context_window_tokens: Schema.optional(Schema.Number),
        max_output_tokens: Schema.optional(Schema.Number),
        max_prompt_tokens: Schema.optional(Schema.Number),
        vision: Schema.optional(
          Schema.Struct({
            max_prompt_image_size: Schema.Number,
            max_prompt_images: Schema.Number,
            supported_media_types: Schema.Array(Schema.String),
          }),
        ),
      }),
    ),
    supports: Schema.Struct({
      adaptive_thinking: Schema.optional(Schema.Boolean),
      max_thinking_budget: Schema.optional(Schema.Number),
      min_thinking_budget: Schema.optional(Schema.Number),
      reasoning_effort: Schema.optional(Schema.Array(Schema.String)),
      streaming: Schema.optional(Schema.Boolean),
      structured_outputs: Schema.optional(Schema.Boolean),
      tool_calls: Schema.optional(Schema.Boolean),
      vision: Schema.optional(Schema.Boolean),
    }),
  }),
})

const Response = Schema.Struct({ data: Schema.Array(Schema.Unknown) })
const decodeModel = Schema.decodeUnknownOption(RemoteModel)
const Metadata = Schema.Struct({
  auto: Schema.optional(Schema.Struct({ tiers: Schema.Array(Schema.Unknown) })),
})
const decodeTier = Schema.decodeUnknownOption(
  Schema.Struct({ id: Schema.String, type: Schema.String, status: Schema.Struct({ enabled: Schema.Boolean }) }),
)

/** The tiers Copilot offered before `/meta` listed them per account. */
export const standardTiers = ["efficiency", "balance", "intelligence"]

export const loadTiers = Effect.fn("CopilotModels.loadTiers")(function* (
  http: HttpClient.HttpClient,
  baseURL: string,
  headers: Headers.Input,
) {
  const response = yield* http.execute(
    HttpClientRequest.get(`${baseURL}/meta`).pipe(HttpClientRequest.setHeaders(headers)),
  )
  // Older deployments have no discovery endpoint, so offer the standard tiers. /auto accepts unknown tiers and routes
  // them untiered, so this list is what limits the choices.
  if (response.status === 404 || response.status === 405) return standardTiers
  const metadata = yield* HttpClientResponse.filterStatusOk(response).pipe(
    Effect.flatMap(HttpClientResponse.schemaBodyJson(Metadata)),
  )
  // Skip tiers this client can't read rather than losing the whole list, as for /models.
  return (
    metadata.auto?.tiers.flatMap((value) => {
      const tier = Option.getOrUndefined(decodeTier(value))
      return tier?.type === "auto" && tier.status.enabled ? [tier.id] : []
    }) ?? []
  )
})

type RemoteModel = typeof RemoteModel.Type
type UsableChatModel = RemoteModel & {
  capabilities: RemoteModel["capabilities"] & {
    limits: NonNullable<RemoteModel["capabilities"]["limits"]> & {
      max_output_tokens: number
      max_prompt_tokens: number
    }
    supports: RemoteModel["capabilities"]["supports"] & { tool_calls: boolean }
  }
}
type UsableImageModel = RemoteModel & {
  supported_endpoints: ReadonlyArray<string>
  capabilities: RemoteModel["capabilities"] & {
    type: "image"
  }
}
type UsableModel = UsableChatModel | UsableImageModel

export function isChat(model: UsableModel): model is UsableChatModel {
  return model.capabilities.type !== "image"
}

export function get(
  http: HttpClient.HttpClient,
  baseURL: string,
  headers: Headers.Input,
  existing: readonly Model.Info[],
) {
  return load(http, baseURL, headers).pipe(Effect.map((remote) => derive(baseURL, remote, existing)))
}

export interface Snapshot {
  readonly catalog: ReadonlyMap<string, UsableModel>
  readonly decisions: readonly Model.Info[]
}

export const load = Effect.fn("CopilotModels.load")(function* (
  http: HttpClient.HttpClient,
  baseURL: string,
  headers: Headers.Input,
) {
  const response = yield* HttpClient.filterStatusOk(http)
    .execute(HttpClientRequest.get(`${baseURL}/models`).pipe(HttpClientRequest.setHeaders(headers)))
    .pipe(Effect.flatMap(HttpClientResponse.schemaBodyJson(Response)), Effect.timeout("5 seconds"))
  const catalog = new Map<string, UsableModel>()
  const decisions: Model.Info[] = []
  for (const raw of response.data) {
    const decision = Option.getOrUndefined(decodeDecision(raw))
    if (decision) {
      if (decision.policy && decision.policy.state !== "enabled") continue
      const pkg = decision.supported_endpoints.includes("/v1/decisions")
        ? "@opencode/ai/providers/openai/decisions"
        : decision.supported_endpoints.includes("/v1/systemone")
          ? "@opencode/ai/providers/openai-compatible/decisions"
          : undefined
      if (!pkg) continue
      const limits = decision.capabilities.limits
      // model_picker_enabled controls the chat picker. Decisions are listed only by type.
      decisions.push(
        Model.Info.make({
          ...Model.Info.default(Provider.ID.githubCopilot, Model.ID.make(decision.id)),
          type: "decision",
          name: decision.name,
          family: Model.Family.make(decision.capabilities.family),
          package: pkg,
          settings: { baseURL: `${baseURL}/v1` },
          headers: { "X-GitHub-Api-Version": apiVersion },
          capabilities: { tools: false, input: ["text"], output: ["decision"] },
          limit: {
            context:
              limits?.max_context_window_tokens ??
              limits?.max_prompt_tokens ??
              (decision.id === "microsoft-decision-1-1" ? 32768 : 0),
            input: limits?.max_prompt_tokens,
            output: 0,
          },
        }),
      )
      continue
    }
    const model = Option.getOrUndefined(decodeModel(raw))
    if (model && usable(model)) catalog.set(model.id, model)
  }
  return { catalog, decisions }
})

/** Combine remote facts with source templates, never a previously transformed model result. */
export function derive(baseURL: string, remote: Snapshot, existing: readonly Model.Info[]) {
  const result = new Map(existing.map((model) => [model.id, model]))

  // Keep aliases and local metadata, but only when their advertised API model
  // still exists. A partial or malformed item cannot create a broken model.
  for (const [id, model] of result) {
    const current = remote.catalog.get(model.modelID)
    if (!current) {
      result.delete(id)
      continue
    }
    result.set(id, build(id, current, baseURL, model))
  }

  for (const [id, model] of remote.catalog) {
    const key = Model.ID.make(id)
    if (result.has(key)) continue
    result.set(key, build(key, model, baseURL))
  }

  for (const model of remote.decisions) result.set(model.id, model)
  return result
}

/** Copilot's Auto model. Copilot's router picks the model that serves each Session from the account's Auto pool. */
export const auto = Model.ID.make("auto")

export function autoModel(baseURL: string, remote: Snapshot, tiers: readonly string[] = []) {
  const pool = Array.from(remote.catalog.values())
    .filter(isChat)
    .filter((model) => model.auto === true || model.billing?.auto_discount !== undefined)
  if (pool.length === 0) return
  const route = routeFor(auto, "chat", baseURL)
  const limits = pool.map((model) => model.capabilities.limits)
  return Model.Info.make({
    ...Model.Info.default(Provider.ID.githubCopilot, auto),
    name: "Auto",
    package: route.package,
    settings: { baseURL: route.baseURL },
    variants: tiers.map((tier) => ({ id: Model.VariantID.make(tier) })),
    capabilities: { tools: true, input: ["text", "image"], output: ["text"] },
    // Any pool model may serve a Session, so show the smallest window.
    limit: {
      context: Math.min(...limits.map((limit) => limit.max_context_window_tokens ?? limit.max_prompt_tokens)),
      input: Math.min(...limits.map((limit) => limit.max_prompt_tokens)),
      output: Math.min(...limits.map((limit) => limit.max_output_tokens)),
    },
  })
}

function usableImage(model: RemoteModel): model is UsableImageModel {
  return (
    model.policy?.state !== "disabled" &&
    model.capabilities.type === "image" &&
    model.supported_endpoints !== undefined &&
    model.supported_endpoints.includes("/v1/images/generations")
  )
}

function usableChat(model: RemoteModel): model is UsableChatModel {
  return (
    model.policy?.state !== "disabled" &&
    model.capabilities.type !== "image" &&
    model.capabilities.type !== "decisions" &&
    !model.supported_endpoints?.some((path) => path === "/v1/decisions" || path === "/v1/systemone") &&
    model.capabilities.limits?.max_output_tokens !== undefined &&
    model.capabilities.limits.max_prompt_tokens !== undefined &&
    model.capabilities.supports.tool_calls !== undefined
  )
}

function usable(model: RemoteModel): model is UsableModel {
  return usableImage(model) || usableChat(model)
}

function build(id: Model.ID, remote: UsableModel, baseURL: string, previous?: Model.Info) {
  const prices = remote.billing?.token_prices
  // Copilot reports AIC per billing batch; OpenCode stores USD per million tokens.
  const usdPerMillion = prices && prices.batch_size > 0 ? 10_000 / prices.batch_size : 0
  const version = remote.version.startsWith(`${remote.id}-`)
    ? remote.version.slice(remote.id.length + 1)
    : remote.version
  const released = previous?.time.released || Date.parse(version)
  const base = {
    ...Model.Info.default(Provider.ID.githubCopilot, id),
    id,
    modelID: Model.ID.make(remote.id),
    providerID: Provider.ID.githubCopilot,
    family: previous?.family ?? Model.Family.make(remote.capabilities.family),
    name: previous?.name ?? remote.name,
    headers: previous?.headers,
    body: previous?.body,
    compatibility: previous?.compatibility,
    time: { released: Number.isFinite(released) ? released : 0 },
    cost: [
      {
        input: Money.USDPerMillionTokens.make((prices?.default.input_price ?? 0) * usdPerMillion),
        output: Money.USDPerMillionTokens.make((prices?.default.output_price ?? 0) * usdPerMillion),
        cache: {
          read: Money.USDPerMillionTokens.make(
            (prices?.default.cache_read_price ?? prices?.default.cache_price ?? 0) * usdPerMillion,
          ),
          write: Money.USDPerMillionTokens.zero,
        },
      },
    ],
    status: "active" as const,
  }

  if (!isChat(remote)) {
    const route = routeFor(remote.id, "images", baseURL)
    const prompt = remote.capabilities.limits?.max_prompt_tokens
    return Model.Info.make({
      ...base,
      type: "image",
      package: route.package,
      settings: Provider.mergeOverlay(previous?.settings, { baseURL: route.baseURL }),
      capabilities: {
        tools: false,
        input: remote.supported_endpoints.includes("/v1/images/edits") ? ["text", "image"] : ["text"],
        output: ["image"],
      },
      variants: [],
      // Copilot sets model_picker_enabled: false on image models to keep them out of the chat picker;
      // Model.Service isolates non-chat models by type and filters them by enabled.
      enabled: true,
      limit: {
        context: remote.capabilities.limits?.max_context_window_tokens ?? prompt ?? 0,
        ...(prompt !== undefined ? { input: prompt } : {}),
        output: remote.capabilities.limits?.max_output_tokens ?? 0,
      },
    })
  }

  const route = routeFor(remote.id, endpoint(remote.supported_endpoints), baseURL)
  const image =
    (remote.capabilities.supports.vision ?? false) ||
    (remote.capabilities.limits.vision?.supported_media_types ?? []).some((item) => item.startsWith("image/"))
  // Copilot's /chat/completions accepts only text and image_url parts, even for models whose /models entry lists
  // application/pdf, so only the Messages and Responses routes take PDFs.
  const pdf =
    route.endpoint !== "chat" &&
    (remote.capabilities.supports.vision ?? false) &&
    (remote.capabilities.limits.vision?.supported_media_types.includes("application/pdf") ?? false)
  const input = ["text"]
  if (image) input.push("image")
  if (pdf) input.push("pdf")

  const resolved = [...variants(remote, route.endpoint === "messages")]
  if (
    route.endpoint === "responses" &&
    previous?.variants.some((variant) => variant.id === "persistent") &&
    !resolved.some((variant) => variant.id === "persistent")
  ) {
    resolved.push(Variant.persistent())
  }

  return Model.Info.make({
    ...base,
    package: route.package,
    settings: Provider.mergeOverlay(previous?.settings, { baseURL: route.baseURL }),
    capabilities: {
      tools: remote.capabilities.supports.tool_calls,
      input,
      output: ["text"],
    },
    variants: resolved,
    enabled: remote.model_picker_enabled,
    limit: {
      context: remote.capabilities.limits.max_context_window_tokens ?? remote.capabilities.limits.max_prompt_tokens,
      input: remote.capabilities.limits.max_prompt_tokens,
      output: remote.capabilities.limits.max_output_tokens,
    },
  })
}

type Endpoint = "messages" | "responses" | "chat" | "images"

const PACKAGES = {
  messages: "@opencode/ai/providers/anthropic",
  responses: "@opencode/ai/providers/openai-compatible-responses",
  chat: "@opencode/ai/providers/openai-compatible",
  images: "@opencode/ai/providers/openai-compatible/images",
} as const satisfies Record<Endpoint, string>

/** The native package and base URL for the Copilot API that serves a model. */
export function routeFor(modelID: string, advertised: Endpoint | undefined, root: string) {
  const selected = advertised ?? fallbackEndpoint(modelID)
  return {
    endpoint: selected,
    package: PACKAGES[selected],
    // Copilot serves Anthropic Messages and OpenAI Images under /v1, and its other OpenAI APIs at the root.
    baseURL: selected === "messages" || selected === "images" ? `${root}/v1` : root,
  }
}

function endpoint(supported: ReadonlyArray<string> | undefined): Endpoint | undefined {
  if (supported?.includes("/v1/messages")) return "messages"
  if (supported?.includes("/responses")) return "responses"
  if (supported?.includes("/chat/completions")) return "chat"
}

// Without advertised endpoints, Copilot serves GPT-5 and later (except GPT-5 mini), Grok and MAI Code
// only on /responses, and Gemini and the rest on /chat/completions.
function fallbackEndpoint(modelID: string): Endpoint {
  const gpt = /^gpt-(\d+)/.exec(modelID)
  if (gpt !== null && Number(gpt[1]) >= 5 && !modelID.startsWith("gpt-5-mini")) return "responses"
  if (modelID.startsWith("grok-") || modelID.startsWith("mai-code-")) return "responses"
  return "chat"
}

function variants(remote: UsableChatModel, messages: boolean): Model.Info["variants"] {
  const efforts = remote.capabilities.supports.reasoning_effort ?? []
  if (!messages && efforts.length) {
    return efforts.map((effort) => ({
      ...(effort === "disabled" ? Variant.persistent() : { id: Model.VariantID.make(effort) }),
      settings: {
        reasoningEffort: effort,
        reasoningSummary: "auto",
        include: ["reasoning.encrypted_content"],
      },
    }))
  }
  if (efforts.length && remote.capabilities.supports.adaptive_thinking) {
    return efforts.map((effort) => ({
      id: Model.VariantID.make(effort),
      settings: {
        thinking: {
          type: "adaptive",
          display: "summarized",
        },
        effort,
      },
    }))
  }
  const max = remote.capabilities.supports.max_thinking_budget
  if (max === undefined) return []
  // Only Messages takes a thinking budget. Chat and Responses models keep the variants so a saved selection still
  // resolves, but they send nothing.
  const budget = (tokens: number) => (messages ? { thinking: { type: "enabled", budgetTokens: tokens } } : {})
  return [
    { id: Model.VariantID.make("max"), settings: budget(max - 1) },
    { id: Model.VariantID.make("high"), settings: budget(Math.floor(max / 2)) },
  ]
}
