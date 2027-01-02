export * as AISDK from "./aisdk.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { httpFetch } from "@opencode/util/effect/app-node-platform"
import { APICallError, UnsupportedFunctionalityError } from "@ai-sdk/provider"
import type {
  JSONSchema7,
  JSONValue,
  LanguageModelV2FinishReason,
  LanguageModelV2Usage,
  LanguageModelV3,
  LanguageModelV3CallOptions,
  LanguageModelV3FinishReason,
  LanguageModelV3FunctionTool,
  LanguageModelV3Message,
  LanguageModelV3Prompt,
  LanguageModelV3StreamPart,
  LanguageModelV3ToolChoice,
  LanguageModelV3Usage,
  SharedV3ProviderOptions,
} from "@ai-sdk/provider"
import { Api } from "@opencode/ai"
import {
  FinishReason,
  StreamEvent,
  AIError,
  HttpContext,
  type Model,
  Media,
  NativeMetadata,
  ToolResultValue,
  type ContentPart,
  type TextRequest,
  type ToolDefinition,
  type ToolMessage,
  type UsageInput,
} from "@opencode/ai/effect"
import { isRecord } from "@opencode/util/record"
import { Cause, Context, Effect, Layer, Option, Schema, Scope, Struct } from "effect"
import { FetchHttpClient } from "effect/http"
import { AsyncLocalStorage } from "node:async_hooks"
import type { ID, RuntimeInfo } from "./model.js"
import { AISDKNative } from "./aisdk-native.js"
import { AISDKProvider } from "./aisdk-provider.js"
import { foreignConnectionKeys } from "./model/inherit.js"
import { ClaudeInstructions } from "./plugin/provider/claude-agent/instructions.js"
import { ClaudeSystemPrompt } from "./plugin/provider/claude-agent/language-model/system-prompt.js"
import { Provider } from "./provider.js"
import { State } from "./state.js"
import { stringify } from "./tool/runtime.js"

type SDK = any
type UserContent = Extract<LanguageModelV3Message, { role: "user" }>["content"]
type AssistantContent = Extract<LanguageModelV3Message, { role: "assistant" }>["content"]
type ToolResultContent = Extract<AssistantContent[number], { type: "tool-result" }>

const decodeJsonRecord = Schema.decodeUnknownOption(Schema.fromJsonString(Schema.Record(Schema.String, Schema.Json)))
// The USD a provider charged, in the usage object it sent (`usage.raw`), as native protocols read it.
const decodeReportedCost = Schema.decodeUnknownOption(
  Schema.Struct({ cost: Schema.Finite.check(Schema.isGreaterThanOrEqualTo(0)) }),
)

export interface SDKEvent {
  readonly model: RuntimeInfo
  readonly package: string
  readonly options: Record<string, unknown>
  sdk?: SDK
}

export interface LanguageEvent {
  readonly model: RuntimeInfo
  readonly sdk: SDK
  readonly options: Record<string, unknown>
  language?: LanguageModelV3
}

/**
 * The API key an AI SDK package gets for a provider that sends an identity's token instead. The package puts it
 * wherever it sends its key (a header, a query parameter); the transport removes it there and sends the identity's
 * bearer token from the model's headers.
 */
export const IDENTITY_KEY = "opencode-identity-bearer"

// Removes the placeholder key from the request and sends the identity's `Authorization` header instead.
function identityBearer(input: Parameters<typeof fetch>[0], init: RequestInit, authorization: string | undefined) {
  const url = new URL(input instanceof Request ? input.url : String(input))
  for (const [key, value] of Array.from(url.searchParams))
    if (value.includes(IDENTITY_KEY)) url.searchParams.delete(key)
  const headers = new Headers(init.headers ?? (input instanceof Request ? input.headers : undefined))
  for (const [key, value] of Array.from(headers)) if (value.includes(IDENTITY_KEY)) headers.delete(key)
  if (authorization) headers.set("authorization", authorization)
  return {
    input: input instanceof Request ? new Request(url.toString(), input) : url.toString(),
    init: { ...init, headers },
  }
}

type LanguageEntry = {
  readonly language: LanguageModelV3
  readonly packageName: string
  readonly projected: ReturnType<typeof mapBodyToProviderOptions>
  readonly tls: ReturnType<typeof Provider.tls>
}

// The SDK keeps this `fetch`; each request goes out through the current call's, which applies its timeouts, TLS and
// middleware. `outbound` sends what the SDK requests outside a call.
function prepareOptions(
  model: RuntimeInfo,
  packageName: string,
  projected: LanguageEntry["projected"],
  outbound: Api.Fetch,
  bearer?: () => string | undefined,
) {
  const settings = model.settings ?? {}
  const options: Record<string, unknown> = {
    name: model.canonical ?? model.providerID,
    ...Struct.omit(Provider.nativeSettings(settings), foreignConnectionKeys(model, Provider.aisdk(packageName))),
    headers: model.headers,
    body: projected.body,
  }

  options.fetch = (input: Parameters<typeof fetch>[0], init?: RequestInit) => {
    const opts = { ...(init ?? {}) }
    if (typeof opts.body === "string" && model.body !== undefined) {
      const decoded = Option.getOrUndefined(decodeJsonRecord(opts.body))
      if (decoded) {
        opts.body = JSON.stringify(Provider.mergeOverlay(decoded, model.body))
      }
    }
    const target = settings.apiKey === IDENTITY_KEY ? identityBearer(input, opts, bearer?.()) : { input, init: opts }
    return (callFetch.getStore() ?? outbound)(target.input, target.init)
  }

  return options
}

const isFetch = (value: unknown): value is typeof globalThis.fetch => typeof value === "function"

// The SDK's fetch is baked into the cached language model, so each call's `fetch` rides along in async context.
const callFetch = new AsyncLocalStorage<Api.Fetch>()

export class InitError extends Schema.TaggedError<InitError>()("AISDK.InitError", {
  providerID: Provider.ID,
  cause: Schema.Defect(),
}) {}

function initError(providerID: Provider.ID) {
  return Effect.catchCause((cause) => Effect.fail(new InitError({ providerID, cause: Cause.squash(cause) })))
}

export interface Interface {
  readonly hook: {
    readonly sdk: (
      callback: (event: SDKEvent) => Effect.Effect<void> | void,
    ) => Effect.Effect<State.Registration, never, Scope.Scope>
    readonly language: (
      callback: (event: LanguageEvent) => Effect.Effect<void> | void,
    ) => Effect.Effect<State.Registration, never, Scope.Scope>
  }
  readonly runSDK: (event: SDKEvent) => Effect.Effect<SDKEvent>
  readonly runLanguage: (event: LanguageEvent) => Effect.Effect<LanguageEvent>
  readonly language: (model: RuntimeInfo) => Effect.Effect<LanguageModelV3, InitError>
  readonly model: (model: RuntimeInfo) => Effect.Effect<Model, InitError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/AISDK") {}

export const locationLayer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const outbound = yield* FetchHttpClient.Fetch
    let sdkHooks: ((event: SDKEvent) => Effect.Effect<void> | void)[] = []
    let languageHooks: ((event: LanguageEvent) => Effect.Effect<void> | void)[] = []
    const languages = new Map<string, LanguageEntry>()
    // The current identity bearer token of each cached model that sends one.
    const bearers = new Map<string, string>()
    const sdks = new Map<string, SDK>()
    let generation = 0
    const invalidate = () => {
      generation++
      sdks.clear()
      languages.clear()
    }
    const functionIDs = new WeakMap<object, number>()
    let nextFunctionID = 0
    const cacheKey = (input: unknown) =>
      JSON.stringify(input, (_key, value: unknown) => {
        if (typeof value !== "function") return value
        const existing = functionIDs.get(value)
        if (existing !== undefined) return `function:${existing}`
        const id = nextFunctionID++
        functionIDs.set(value, id)
        return `function:${id}`
      }) ?? ""

    const register = <Event>(
      hooks: () => ((event: Event) => Effect.Effect<void> | void)[],
      update: (hooks: ((event: Event) => Effect.Effect<void> | void)[]) => void,
    ) =>
      Effect.fn("AISDK.hook")(function* (callback: (event: Event) => Effect.Effect<void> | void) {
        const scope = yield* Scope.Scope
        let active = true
        update([...hooks(), callback])
        invalidate()
        const dispose = Effect.sync(() => {
          if (!active) return
          active = false
          update(hooks().filter((item) => item !== callback))
          invalidate()
        })
        yield* Scope.addFinalizer(scope, dispose)
        return { dispose }
      })

    const run = Effect.fnUntraced(function* <Event>(
      hooks: readonly ((event: Event) => Effect.Effect<void> | void)[],
      event: Event,
    ) {
      for (const hook of hooks) {
        const result = hook(event)
        if (Effect.isEffect(result)) yield* result
      }
      return event
    })

    const runSDK = (event: SDKEvent) => run(sdkHooks, event)
    const runLanguage = (event: LanguageEvent) => run(languageHooks, event)

    const resolveLanguage = Effect.fn("AISDK.language")(function* (requested: RuntimeInfo) {
      // An identity's token renews often. One model serves all of them, and its transport sends the latest.
      const authorization =
        requested.settings?.apiKey === IDENTITY_KEY
          ? Object.entries(requested.headers ?? {}).find(([name]) => name.toLowerCase() === "authorization")
          : undefined
      const model = authorization
        ? {
            ...requested,
            headers: Object.fromEntries(
              Object.entries(requested.headers ?? {}).filter((entry) => entry !== authorization),
            ),
          }
        : requested
      const key = cacheKey({
        providerID: model.providerID,
        canonical: model.canonical,
        id: model.id,
        modelID: model.modelID,
        package: model.package,
        settings: model.settings,
        headers: model.headers,
        body: model.body,
        limit: model.limit,
      })
      if (authorization) bearers.set(key, authorization[1])
      const existing = languages.get(key)
      if (existing) return existing
      if (!Provider.isAISDK(model.package))
        return yield* new InitError({
          providerID: model.providerID,
          cause: new Error(`Unsupported package ${model.package}`),
        })

      const packageName = Provider.packageName(model.package)
      const projected = mapBodyToProviderOptions(model, packageName)
      const tls = Provider.tls(model.settings ?? {})
      const options = prepareOptions(model, packageName, projected, outbound, () => bearers.get(key))
      const sdkKey = cacheKey({
        providerID: model.providerID,
        canonical: model.canonical,
        package: packageName,
        settings: model.settings,
        headers: model.headers,
        body: model.body,
      })
      const current = generation
      const sdk =
        sdks.get(sdkKey) ??
        (yield* runSDK({ model, package: packageName, options }).pipe(initError(model.providerID))).sdk
      if (!sdk)
        return yield* new InitError({
          providerID: model.providerID,
          cause: new Error("No AISDK provider plugin returned an SDK"),
        })
      if (generation === current) sdks.set(sdkKey, sdk)
      const result = yield* runLanguage({ model, sdk, options }).pipe(initError(model.providerID))
      const language = yield* Effect.sync(() => result.language ?? sdk.languageModel(model.modelID ?? model.id)).pipe(
        initError(model.providerID),
      )
      const entry: LanguageEntry = { language, packageName, projected, tls }
      if (generation === current) languages.set(key, entry)
      return entry
    })

    return Service.of({
      hook: {
        sdk: register(
          () => sdkHooks,
          (next) => (sdkHooks = next),
        ),
        language: register(
          () => languageHooks,
          (next) => (languageHooks = next),
        ),
      },
      runSDK,
      runLanguage,
      language: (requested) => resolveLanguage(requested).pipe(Effect.map((entry) => entry.language)),
      model: Effect.fn("AISDK.model")(function* (model) {
        return modelFromLanguage(model, yield* resolveLanguage(model))
      }),
    })
  }),
)

function modelFromLanguage(info: RuntimeInfo, entry: LanguageEntry) {
  const providerID = info.canonical ?? info.providerID
  const optionKey = providerOptionKey(entry.packageName, providerID)
  const modelID = info.modelID ?? info.id
  const timeouts = Provider.timeouts(info.settings ?? {}, info.family)
  const api = Api.make({
    name: "ai-sdk",
    kind: "language",
    async *stream(request, context) {
      const options = await Promise.try(() => callOptions(request, entry.packageName, modelID, optionKey)).catch(
        invalid,
      )
      const send = (options: LanguageModelV3CallOptions) =>
        Promise.try(() => callFetch.run(context.fetch, () => entry.language.doStream(options)))
      const sendReadable = (options: LanguageModelV3CallOptions): ReturnType<typeof send> =>
        send(options).catch((error) => {
          const readable = withoutRefusedMedia(options, error)
          if (!readable) throw error
          return sendReadable(readable)
        })
      const result = await sendReadable(options).catch(failure)
      const state: StreamState = { toolNames: {}, open: {} }
      for await (const part of result.stream) yield* streamPartEvents(state, part)
    },
  }).with({
    baseURL: "https://ai-sdk.local",
    metadataKey: optionKey,
    options: {
      http: {
        headers: info.headers,
        body: entry.projected.body === undefined ? undefined : { ...entry.projected.body },
        timeout: { total: timeouts.timeout, headers: timeouts.headerTimeout, chunk: timeouts.chunkTimeout },
        tls: entry.tls,
      },
      native: entry.projected.settings,
    },
  })
  return AISDKProvider.make(providerID, api).model(modelID, {
    compatibility: info.compatibility,
    capabilities:
      info.capabilities.temperature === undefined ? undefined : { temperature: info.capabilities.temperature },
  })
}

// Each AI SDK package encodes audio and video itself, and some throw on types others send. The stored media would fail
// every later turn, so the types the package refused become a notice. Undefined when no audio or video is left to replace.
function withoutRefusedMedia(
  options: LanguageModelV3CallOptions,
  error: unknown,
): LanguageModelV3CallOptions | undefined {
  if (!UnsupportedFunctionalityError.isInstance(error)) return
  const types = new Set(
    options.prompt.flatMap((message) =>
      message.role === "user"
        ? message.content.flatMap((part) =>
            part.type === "file" && /^(audio|video)\//.test(part.mediaType) ? [part.mediaType] : [],
          )
        : [],
    ),
  )
  if (types.size === 0) return
  const exact = [...types].filter((type) => error.functionality.includes(type))
  // Some errors name only the kind, e.g. "video understanding" from @ai-sdk/openai.
  const named = exact.length
    ? exact
    : [...types].filter((type) => error.functionality.includes(type.slice(0, type.indexOf("/"))))
  const refused = named.length ? new Set(named) : types
  return {
    ...options,
    prompt: options.prompt.map((message) =>
      message.role === "user"
        ? {
            ...message,
            content: message.content.map((part) =>
              part.type === "file" && refused.has(part.mediaType)
                ? {
                    type: "text" as const,
                    text: `ERROR: Cannot read ${part.filename ? `"${part.filename}"` : part.mediaType.slice(0, part.mediaType.indexOf("/"))} (the ai-sdk API does not support ${part.mediaType} input). Inform the user.`,
                  }
                : part,
            ),
          }
        : message,
    ),
  }
}

function invalid(cause: unknown): never {
  if (cause instanceof AIError) throw cause
  throw new AIError({ reason: new AIError.InvalidRequest({ message: "Invalid AI SDK request", cause }) })
}

/**
 * The provider's own `fetch` from its settings, for each request to send through. A client certificate is presented by
 * the client's own HTTP, so it wins. Bun's own timeout would end a long response before the request's timeouts do.
 */
export function requestFetch(settings: Provider.Settings): typeof globalThis.fetch | undefined {
  const custom = settings.fetch
  if (Provider.tls(settings) !== undefined || !isFetch(custom)) return undefined
  return Object.assign(
    (input: Parameters<typeof fetch>[0], init?: BunFetchRequestInit) => custom(input, { ...init, timeout: false }),
    { preconnect: custom.preconnect },
  )
}

// The AI SDK reports a failed response as an `APICallError`; the package classifies the response it describes. A
// successful response the SDK couldn't process isn't a failed one, so it fails by the SDK's message.
function failure(error: unknown): never {
  if (!APICallError.isInstance(error) || error.statusCode === undefined) throw error
  if (error.statusCode < 400)
    throw new AIError({
      reason: new AIError.Provider({
        message: error.message,
        problem: "unknown",
        body: error.responseBody,
        http: new HttpContext({
          url: error.url,
          status: error.statusCode,
          headers: Object.fromEntries(
            Object.entries(error.responseHeaders ?? {}).map(([name, value]) => [name.toLowerCase(), value]),
          ),
        }),
        cause: error,
      }),
    })
  throw Object.defineProperty(
    new Response(error.responseBody ?? (error.data === undefined ? null : JSON.stringify(error.data)), {
      status: error.statusCode,
      headers: error.responseHeaders,
    }),
    "url",
    { value: error.url },
  )
}

function gatewayProviderOptions(modelID: ID, settings: Readonly<Record<string, JSONValue>>) {
  const gateway = isRecord(settings.gateway) ? { ...settings.gateway } : undefined
  const model = Object.fromEntries(Object.entries(settings).filter(([key]) => key !== "gateway"))
  if (Object.keys(model).length === 0) return gateway === undefined ? undefined : { gateway }

  const separator = modelID.indexOf("/")
  const prefix = separator > 0 ? modelID.slice(0, separator) : undefined
  if (prefix)
    return { ...(gateway === undefined ? {} : { gateway }), [prefix === "amazon" ? "bedrock" : prefix]: model }
  if (gateway !== undefined) return { gateway: { ...gateway, ...model } }
  return { gateway: model }
}

function providerOptionKey(packageName: string | undefined, providerID: Provider.ID) {
  if (packageName === "@ai-sdk/google") return "google"
  if (packageName === "@ai-sdk/google-vertex") return "vertex"
  if (packageName === "@ai-sdk/google-vertex/anthropic") return "anthropic"
  if (packageName === "@ai-sdk/amazon-bedrock") return "bedrock"
  if (packageName === "@ai-sdk/amazon-bedrock/mantle") return "openai"
  if (packageName === "@ai-sdk/azure") return "azure"
  if (packageName !== undefined && AISDKNative.SAP_AI_CORE_PACKAGES.includes(packageName)) return "sap-ai"
  if (packageName === "@ai-sdk/openai-compatible") return providerID.split(".")[0]
  if (packageName === "@openrouter/ai-sdk-provider") return "openrouter"
  if (packageName === "ai-gateway-provider") return "openaiCompatible"
  if (packageName?.startsWith("@ai-sdk/")) return packageName.slice("@ai-sdk/".length)
  return providerID
}

function requestSettings(model: RuntimeInfo, packageName: string) {
  if (model.settings === undefined) return undefined
  // These configure the SDK provider when it is created, not each request.
  const result = Struct.omit(Provider.nativeSettings(model.settings), [
    ...Provider.CREDENTIAL_KEYS,
    "baseURL",
    "fetch",
    "queryParams",
    ...foreignConnectionKeys(model, Provider.aisdk(packageName)),
  ])
  return Object.keys(result).length === 0 ? undefined : result
}

function mapBodyToProviderOptions(model: RuntimeInfo, packageName: string) {
  const settings = requestSettings(model, packageName)
  const pro = Schema.is(Schema.Struct({ mode: Schema.Literal("pro") }))(model.body?.reasoning)
  const forceReasoning =
    ["@ai-sdk/openai", "@ai-sdk/azure", "@ai-sdk/amazon-bedrock/mantle"].includes(packageName) &&
    (pro || settings?.reasoningEffort !== undefined || settings?.reasoningSummary !== undefined)
  const normalized = forceReasoning ? Provider.mergeOverlay(settings, { forceReasoning: true }) : settings
  if (!pro) return { settings: normalized, body: model.body }
  const body = { ...model.body }
  delete body.reasoning
  return {
    settings: Provider.mergeOverlay(normalized, { reasoningMode: "pro" }),
    body: Object.keys(body).length === 0 ? undefined : body,
  }
}

function callOptions(
  request: TextRequest,
  packageName: string | undefined,
  modelID: ID,
  optionKey: string,
): LanguageModelV3CallOptions {
  return {
    prompt: prompt(request),
    maxOutputTokens: request.maxTokens,
    temperature: request.temperature,
    stopSequences: request.stop === undefined ? undefined : [...request.stop],
    topP: request.topP,
    topK: request.topK,
    presencePenalty: request.presencePenalty,
    frequencyPenalty: request.frequencyPenalty,
    seed: request.seed,
    tools: request.tools.flatMap((entry) => (entry.type === "tool" ? [tool(entry)] : [])),
    toolChoice: toolChoice(request.toolChoice),
    headers: request.http?.headers,
    providerOptions: requestProviderOptions(request, packageName, modelID, optionKey),
  }
}

function prompt(request: TextRequest): LanguageModelV3Prompt {
  const system = request.system
    .map((part) => part.text)
    .filter(Boolean)
    .join("\n\n")
  const pending: UserContent = []
  const messages = request.messages.flatMap((input, index) => {
    if (input.role !== "tool") return message(input)
    const lowered = toolMessage(input)
    pending.push(...lowered.media)
    if (request.messages[index + 1]?.role === "tool" || pending.length === 0) return lowered.messages
    const media = [...pending]
    pending.length = 0
    return [
      ...lowered.messages,
      {
        role: "user" as const,
        content: [{ type: "text" as const, text: "Attached media from tool result:" }, ...media],
      },
    ]
  })
  if (!system.length) return messages
  return [{ role: "system", content: system }, ...messages]
}

function message(input: Exclude<TextRequest["messages"][number], ToolMessage>): LanguageModelV3Message[] {
  switch (input.role) {
    case "system":
      // The adapter hands chronological system updates over as `<system-update>` user text.
      return []
    case "user":
      return [{ role: "user", content: input.content.flatMap(userPart) }]
    case "assistant":
      return [{ role: "assistant", content: input.content.flatMap(assistantPart) }]
  }
}

function toolMessage(input: ToolMessage) {
  const media: UserContent = []
  const content = input.content.flatMap((part) => {
    if (part.type !== "tool-result" || part.result.type !== "content") return toolResultPart(part)
    const value = part.result.value.filter((item) => {
      if (item.type !== "file") return true
      if (!/^(image|audio|video)\//.test(item.mime) && item.mime !== "application/pdf") return true
      media.push({
        type: "file",
        mediaType: item.mime,
        data: fileData(Media.fromToolFile(item)),
        filename: item.name,
      })
      return false
    })
    return toolResultPart({
      ...part,
      result:
        value.length === 0
          ? { type: "text", value: "Media attached in the following user message." }
          : { ...part.result, value },
    })
  })
  return {
    messages: content.length ? ([{ role: "tool", content }] satisfies LanguageModelV3Message[]) : [],
    media,
  }
}

function userPart(part: ContentPart): UserContent {
  if (part.type === "text") return [{ type: "text", text: part.text }]
  if (part.type === "media")
    return [{ type: "file", mediaType: part.media.mediaType, data: fileData(part.media), filename: part.filename }]
  return []
}

function assistantPart(part: ContentPart): AssistantContent {
  switch (part.type) {
    case "compaction":
      throw new AIError({
        reason: new AIError.Unsupported({
          operation: "compaction-replay",
          provider: part.provider,
          message: "AI SDK routes cannot replay native provider compaction state",
        }),
      })
    case "text":
      return [{ type: "text", text: part.text, providerOptions: metadataProviderOptions(part.native) }]
    case "media":
      return [{ type: "file", mediaType: part.media.mediaType, data: fileData(part.media), filename: part.filename }]
    case "reasoning":
      return [{ type: "reasoning", text: part.text, providerOptions: metadataProviderOptions(part.native) }]
    case "tool-call":
      return [
        {
          type: "tool-call",
          toolCallId: part.id,
          toolName: part.name,
          input: part.input,
          providerExecuted: part.providerExecuted,
          providerOptions: metadataProviderOptions(part.native),
        },
      ]
    case "tool-result":
      return toolResultPart(part)
    case "effort":
      throw new AIError({
        reason: new AIError.InvalidRequest({
          message:
            "AI SDK assistant messages only support text, media, reasoning, tool-call, and tool-result content for now",
        }),
      })
  }
}

function fileData(media: Media.Asset) {
  const source = media.source
  if (source.type === "bytes" || source.type === "base64") return source.data
  if (source.type === "url") return new URL(source.url)
  throw new AIError({
    reason: new AIError.Unsupported({
      operation: "media-ref",
      provider: source.provider,
      message: "AI SDK routes cannot forward provider media references",
    }),
  })
}

function toolResultPart(part: ContentPart): ToolResultContent[] {
  if (part.type !== "tool-result") return []
  return [
    {
      type: "tool-result",
      toolCallId: part.id,
      toolName: part.name,
      output: toolOutput(part.result),
      providerOptions: metadataProviderOptions(part.native),
    },
  ]
}

function toolOutput(result: ToolResultValue) {
  switch (result.type) {
    case "text":
    case "error":
      return { type: "text" as const, value: stringify(result.value) }
    case "content":
      return {
        type: "content" as const,
        value: result.value.map((item) => {
          if (item.type === "text") return { type: "text" as const, text: item.text }
          const data = /^data:[^;,]+(?:;[^,]*)*;base64,(.*)$/s.exec(item.uri)?.[1]
          const image = item.mime.toLowerCase().startsWith("image/")
          if (data !== undefined)
            return image
              ? { type: "image-data" as const, data, mediaType: item.mime }
              : { type: "file-data" as const, data, mediaType: item.mime, filename: item.name }
          return image ? { type: "image-url" as const, url: item.uri } : { type: "file-url" as const, url: item.uri }
        }),
      }
    case "json":
      return { type: "json" as const, value: jsonValue(result.value) }
  }
}

function tool(input: ToolDefinition): LanguageModelV3FunctionTool {
  return {
    type: "function",
    name: input.name,
    description: input.description,
    inputSchema: input.inputSchema as JSONSchema7,
  }
}

function toolChoice(input: TextRequest["toolChoice"]): LanguageModelV3ToolChoice | undefined {
  if (!input) return undefined
  if (input.type === "tool") return { type: "tool", toolName: input.name }
  return { type: input.type }
}

function requestProviderOptions(
  request: TextRequest,
  packageName: string | undefined,
  modelID: ID,
  optionKey: string,
): SharedV3ProviderOptions | undefined {
  const options = request.native ? jsonObject(request.native) : undefined
  if (packageName === "@opencode/claude-agent") {
    // Capture after all session hooks run, before prompt() flattens request.system and drops part metadata.
    return {
      [optionKey]: {
        ...options,
        [ClaudeSystemPrompt.INSTRUCTIONS_OPTION]: ClaudeInstructions.fromSystem(request.system),
      },
    }
  }
  if (!options) return undefined
  if (packageName === "@ai-sdk/gateway") return gatewayProviderOptions(modelID, options)
  if (packageName === "@ai-sdk/azure") return { openai: options, azure: options }
  return { [optionKey]: options }
}

function metadataProviderOptions(input: NativeMetadata | undefined): SharedV3ProviderOptions | undefined {
  if (!input) return undefined
  return Object.fromEntries(Object.entries(input).map(([key, value]) => [key, jsonObject(value)]))
}

type Fragment = "text" | "reasoning"

type StreamState = {
  toolNames: Record<string, string>
  open: Partial<Record<Fragment, string>>
}

function streamPartEvents(state: StreamState, event: LanguageModelV3StreamPart): ReadonlyArray<StreamEvent> {
  switch (event.type) {
    case "stream-start":
    case "response-metadata":
    case "raw":
    case "file":
    case "source":
    case "tool-approval-request":
      return []
    case "text-start":
      return openFragment(state, "text", event.id, nativeMetadata(event.providerMetadata))
    case "text-delta":
      return [
        ...openFragment(state, "text", event.id),
        StreamEvent.textDelta({
          id: event.id,
          text: event.delta,
          native: nativeMetadata(event.providerMetadata),
        }),
      ]
    case "text-end":
      return closeFragment(state, "text", event.id, nativeMetadata(event.providerMetadata))
    case "reasoning-start":
      return openFragment(state, "reasoning", event.id, nativeMetadata(event.providerMetadata))
    case "reasoning-delta":
      return [
        ...openFragment(state, "reasoning", event.id),
        StreamEvent.reasoningDelta({
          id: event.id,
          text: event.delta,
          native: nativeMetadata(event.providerMetadata),
        }),
      ]
    case "reasoning-end":
      return closeFragment(state, "reasoning", event.id, nativeMetadata(event.providerMetadata))
    case "tool-input-start":
      state.toolNames[event.id] = event.toolName
      return [
        StreamEvent.toolInputStart({
          id: event.id,
          name: event.toolName,
          providerExecuted: event.providerExecuted,
          native: nativeMetadata(event.providerMetadata),
        }),
      ]
    case "tool-input-delta":
      return [
        StreamEvent.toolInputDelta({ id: event.id, name: state.toolNames[event.id] ?? "unknown", text: event.delta }),
      ]
    case "tool-input-end":
      return [
        StreamEvent.toolInputEnd({
          id: event.id,
          name: state.toolNames[event.id] ?? "unknown",
          native: nativeMetadata(event.providerMetadata),
        }),
      ]
    case "tool-call": {
      state.toolNames[event.toolCallId] = event.toolName
      const call = StreamEvent.toolCallText({
        id: event.toolCallId,
        name: event.toolName,
        input: event.input,
        providerExecuted: event.providerExecuted,
        native: nativeMetadata(event.providerMetadata),
      })
      if (call.type === "tool-call" || !event.providerExecuted) return [call]
      throw new AIError({
        reason: new AIError.InvalidOutput({
          route: "aisdk",
          message: `Invalid JSON input for aisdk tool call ${event.toolName}`,
          body: event.input,
        }),
      })
    }
    case "tool-result":
      delete state.toolNames[event.toolCallId]
      return [
        StreamEvent.toolResult({
          id: event.toolCallId,
          name: event.toolName,
          result: ToolResultValue.make(
            event.result,
            event.isError ? "error" : typeof event.result === "string" ? "text" : "json",
          ),
          providerExecuted: true,
          native: nativeMetadata(event.providerMetadata),
        }),
      ]
    case "finish": {
      const finish = finishDetails(event.finishReason)
      return [
        StreamEvent.finish({
          reason: finish.reason,
          raw: finish.raw,
          usage: usage(event.usage),
          native: nativeMetadata(event.providerMetadata),
        }),
      ]
    }
    case "error":
      return failure(event.error)
  }
}

// Session persists one open text and one open reasoning fragment at a time, while AI SDK providers may overlap,
// repeat, or omit fragment boundaries. Like the native protocol lifecycles, a start or delta for another fragment
// closes the open one, repeated starts are ignored, and ends for fragments that are not open are dropped.
function openFragment(state: StreamState, kind: Fragment, id: string, native?: NativeMetadata) {
  const open = state.open[kind]
  if (open === id) return []
  state.open[kind] = id
  const start = kind === "text" ? StreamEvent.textStart({ id, native }) : StreamEvent.reasoningStart({ id, native })
  if (open === undefined) return [start]
  return [fragmentEnd(kind, open), start]
}

function closeFragment(state: StreamState, kind: Fragment, id: string, native?: NativeMetadata) {
  if (state.open[kind] !== id) return []
  state.open[kind] = undefined
  return [fragmentEnd(kind, id, native)]
}

function fragmentEnd(kind: Fragment, id: string, native?: NativeMetadata) {
  return kind === "text" ? StreamEvent.textEnd({ id, native }) : StreamEvent.reasoningEnd({ id, native })
}

function usage(input: LanguageModelV3Usage | LanguageModelV2Usage | undefined): UsageInput | undefined {
  if (!input) return undefined
  if (isV3Usage(input)) {
    const output = {
      inputTokens: input.inputTokens.total,
      nonCachedInputTokens: input.inputTokens.noCache,
      cacheReadInputTokens: input.inputTokens.cacheRead,
      cacheWriteInputTokens: input.inputTokens.cacheWrite,
      outputTokens: input.outputTokens.total,
      reasoningTokens: input.outputTokens.reasoning,
      totalTokens:
        input.inputTokens.total === undefined || input.outputTokens.total === undefined
          ? undefined
          : input.inputTokens.total + input.outputTokens.total,
      cost: Option.getOrUndefined(
        Option.map(decodeReportedCost(input.raw), (raw) => ({ usd: raw.cost, source: "provider" as const })),
      ),
    }
    return Object.values(output).some((value) => value !== undefined) ? output : undefined
  }
  const inputTokens = input.inputTokens
  const cacheReadInputTokens = input.cachedInputTokens
  const nonCachedInputTokens =
    inputTokens === undefined
      ? undefined
      : cacheReadInputTokens === undefined
        ? inputTokens
        : Math.max(0, inputTokens - cacheReadInputTokens)
  const outputTokens = input.outputTokens
  const output = {
    inputTokens,
    nonCachedInputTokens,
    cacheReadInputTokens,
    cacheWriteInputTokens: undefined,
    outputTokens,
    reasoningTokens: input.reasoningTokens,
    totalTokens:
      input.totalTokens ??
      (inputTokens === undefined || outputTokens === undefined ? undefined : inputTokens + outputTokens),
  }
  return Object.values(output).some((value) => value !== undefined) ? output : undefined
}

function isV3Usage(input: LanguageModelV3Usage | LanguageModelV2Usage): input is LanguageModelV3Usage {
  return isRecord(input.inputTokens) && isRecord(input.outputTokens)
}

function finishDetails(value: LanguageModelV3FinishReason | LanguageModelV2FinishReason | undefined): {
  readonly reason: FinishReason
  readonly raw: string | undefined
} {
  if (typeof value === "string") return { reason: normalizeFinishReason(value), raw: undefined }
  return { reason: normalizeFinishReason(value?.unified), raw: value?.raw }
}

function normalizeFinishReason(value: unknown): FinishReason {
  return Schema.is(FinishReason)(value) ? value : "unknown"
}

function nativeMetadata(value: unknown) {
  return Schema.is(NativeMetadata)(value) ? value : undefined
}

function jsonObject(input: Record<string, unknown>) {
  return Object.fromEntries(Object.entries(input).map(([key, value]) => [key, jsonValue(value)]))
}

function jsonValue(input: unknown): JSONValue {
  try {
    const encoded = JSON.stringify(input)
    return encoded === undefined
      ? null
      : (Schema.decodeUnknownSync(Schema.fromJsonString(Schema.Json))(encoded) as JSONValue)
  } catch {
    return stringify(input)
  }
}

export const node = makeLocationNode({ service: Service, layer: locationLayer, deps: [httpFetch] })
