export * as ModelResolver from "./model-resolver.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { ai, type Model as AIModel, AIError, ProviderID } from "@opencode/ai/effect"
import { Context, Effect, Layer, Option, Schema, Struct } from "effect"
import { AISDK } from "./aisdk.js"
import { AISDKNative } from "./aisdk-native.js"
import { Credential } from "./credential.js"
import { Identity } from "./identity.js"
import { Integration } from "./integration.js"
import { Capabilities, Compatibility, ID, Info, Model, Ref, VariantID } from "./model.js"
import type { RuntimeInfo } from "./model.js"
import { Npm } from "@opencode/util/npm"
import { PluginHooks } from "./plugin/hooks.js"
import { isRecord } from "@opencode/util/record"
import { Provider } from "./provider.js"
import { acceptsLiteLLMToken, isLiteLLMProvider } from "./oauth/litellm.js"
import { foreignConnectionKeys, inheritedSettings, transcriptionEntrypoints } from "./model/inherit.js"
import { ProviderPackages } from "./provider-packages.js"

export class VariantUnavailableError extends Schema.TaggedError<VariantUnavailableError>()(
  "SessionRunnerModel.VariantUnavailableError",
  {
    providerID: Provider.ID,
    modelID: ID,
    variant: VariantID,
  },
) {
  override get message() {
    return `Variant unavailable for ${this.providerID}/${this.modelID}: ${this.variant}`
  }
}

export class UnsupportedPackageError extends Schema.TaggedError<UnsupportedPackageError>()(
  "SessionRunnerModel.UnsupportedPackageError",
  {
    providerID: Provider.ID,
    modelID: ID,
    package: Schema.String,
  },
) {
  override get message() {
    return `Unsupported package for ${this.providerID}/${this.modelID}: ${this.package}`
  }
}

export const InitializationPhase = Schema.Literals(["load", "init", "construct"])
export type InitializationPhase = typeof InitializationPhase.Type

/** Provider settings are missing, conflicting, or unsupported; the provider's own message tells the user what to fix. */
export class ModelConfigurationError extends Schema.TaggedError<ModelConfigurationError>()(
  "SessionRunnerModel.ModelConfigurationError",
  {
    providerID: Provider.ID,
    modelID: ID,
    package: Schema.String,
    detail: Schema.String,
  },
) {
  override get message() {
    return `Cannot initialize ${this.providerID}/${this.modelID}: ${this.detail}`
  }
}

/** A supported package failed unexpectedly while loading or constructing the model. */
export class ModelInitializationError extends Schema.TaggedError<ModelInitializationError>()(
  "SessionRunnerModel.ModelInitializationError",
  {
    providerID: Provider.ID,
    modelID: ID,
    package: Schema.String,
    phase: InitializationPhase,
    detail: Schema.String,
  },
) {
  override get message() {
    return `Cannot initialize ${this.providerID}/${this.modelID}: ${this.detail}`
  }
}

export class UnresolvedProviderVariablesError extends Schema.TaggedError<UnresolvedProviderVariablesError>()(
  "SessionRunnerModel.UnresolvedProviderVariablesError",
  {
    providerID: Provider.ID,
    modelID: ID,
    variables: Schema.Array(Schema.String),
  },
) {
  override get message() {
    return `Cannot initialize ${this.providerID}/${this.modelID}: ${this.variables.join(", ")} ${this.variables.length === 1 ? "is" : "are"} required to resolve the provider endpoint`
  }
}

export class UnsupportedCompactionError extends Schema.TaggedError<UnsupportedCompactionError>()(
  "SessionRunnerModel.UnsupportedCompactionError",
  {
    providerID: Provider.ID,
    modelID: ID,
    route: Schema.String,
  },
) {
  override get message() {
    return `Provider compaction is not supported by ${this.providerID}/${this.modelID} (${this.route})`
  }
}

export type Error =
  | VariantUnavailableError
  | UnsupportedPackageError
  | ModelConfigurationError
  | ModelInitializationError
  | UnresolvedProviderVariablesError
  | UnsupportedCompactionError
  | Integration.AuthorizationError

export interface Resolved {
  /** Route-level model for provider requests; its id is the provider API model id, which may differ from the catalog id. */
  readonly model: AIModel
  /** Selected catalog identity. Durable records and displays must use this, never the API model id. */
  readonly ref: Ref
  /** Catalog model family, when the provider supplies one. */
  readonly family?: Info["family"]
  /** The stored credential the route authenticates with. Unset for an environment key or an identity token. */
  readonly credentialID?: Credential.ID
  /** Catalog capabilities used to shape requests before provider lowering. */
  readonly capabilities: Capabilities
  /** Catalog pricing in dollars per million tokens. */
  readonly cost: Info["cost"]
  /** Catalog token limits used by Core for context management. */
  readonly limit: Info["limit"]
  /** Model policy overrides the provider policy; omitted means summary compaction. */
  readonly compaction?: Provider.Compaction
  /** Prompt-cache settings from the provider, model and variant; omitted keeps the provider defaults. */
  readonly cache?: Provider.Cache
  /** Provider transport policy; omitted means HTTP. */
  readonly transport?: Provider.Transport
  /** Milliseconds without streamed data before a WebSocket exchange fails; `false` disables the limit. */
  readonly chunkTimeout?: number | false
  /** An AI SDK provider's own `fetch`, which each request on the model sends through as its `http.fetch`. */
  readonly fetch?: typeof globalThis.fetch
}

export type MediaError =
  | VariantUnavailableError
  | UnsupportedPackageError
  | ModelConfigurationError
  | ModelInitializationError
  | UnresolvedProviderVariablesError
  | Integration.AuthorizationError

export interface Interface {
  readonly resolve: (requested?: Ref) => Effect.Effect<Resolved | undefined, Error>
  /** The model used when nothing is selected: the configured default, or the first available text model. */
  readonly fallback: () => Effect.Effect<Info | undefined>
  readonly resolveModel: (model: Info, variant?: VariantID) => Effect.Effect<Resolved, Error>
  /** An enabled image model by ref, or undefined when no image model has that ref. */
  readonly resolveImage: (ref: Ref) => Effect.Effect<AIModel<"image"> | undefined, MediaError>
  /** An enabled video model by ref, or undefined when no video model has that ref. */
  readonly resolveVideo: (ref: Ref) => Effect.Effect<AIModel<"video"> | undefined, MediaError>
  /** An enabled decision model by ref, or undefined when no decision model has that ref. */
  readonly resolveDecision: (ref: Ref) => Effect.Effect<AIModel<"decision"> | undefined, MediaError>
  /** An enabled transcription model by ref, or undefined when no transcription model has that ref. */
  readonly resolveTranscription: (ref: Ref) => Effect.Effect<AIModel<"transcription"> | undefined, MediaError>
  /** An enabled speech model by ref, or undefined when no speech model has that ref. */
  readonly resolveSpeech: (ref: Ref) => Effect.Effect<AIModel<"speech"> | undefined, MediaError>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ModelResolver") {}

// Variant resolution adds request-local overlays without changing the committed model snapshot.
export const withVariant = (
  model: Info,
  variantID: VariantID | undefined,
): Effect.Effect<Info, VariantUnavailableError> => {
  const id = variantID === "default" ? undefined : variantID
  const variant = model.variants?.find((item) => item.id === id)
  if (!variant && id !== undefined)
    return Effect.fail(
      new VariantUnavailableError({
        providerID: model.providerID,
        modelID: model.id,
        variant: id,
      }),
    )
  return Effect.succeed(
    variant
      ? {
          ...model,
          // Config accepts unknown variant keys, so drop `cache` here too; a variant can't change the prompt cache.
          settings: Provider.mergeOverlay(
            model.settings,
            Provider.modelSettings(variant.settings && Struct.omit(variant.settings, ["cache"])),
          ),
          headers: Provider.mergeHeaders(model.headers, variant.headers),
          body: Provider.mergeOverlay(model.body, variant.body),
        }
      : model,
  )
}

export interface Dependencies {
  readonly loadPackage?: (specifier: string) => Effect.Effect<Provider.Package, Provider.LoadError>
  readonly loadAISDK?: (model: RuntimeInfo) => Effect.Effect<AIModel, AISDK.InitError>
}

export const fromCatalogModel = (
  model: RuntimeInfo,
  credential?: Credential.Value,
  dependencies?: Dependencies,
): Effect.Effect<
  AIModel,
  | UnsupportedPackageError
  | ModelConfigurationError
  | ModelInitializationError
  | UnresolvedProviderVariablesError
  | UnsupportedCompactionError
> =>
  resolveCatalogModel(model, credential, dependencies).pipe(
    Effect.flatMap((resolved) => validateProviderVariables(model, resolved)),
    Effect.flatMap((resolved) => {
      // Reject provider compaction policies up front so the misconfiguration surfaces before any step runs.
      if (
        model.settings?.compaction?.type !== "native" ||
        ai.canCompact(resolved, { mechanism: "trigger" }) ||
        ai.canCompact(resolved)
      )
        return Effect.succeed(resolved)
      return Effect.fail(
        new UnsupportedCompactionError({ providerID: model.providerID, modelID: model.id, route: resolved.api.name }),
      )
    }),
  )

const resolveCatalogModel = Effect.fn("ModelResolver.resolveCatalogModel")(function* (
  model: RuntimeInfo,
  credential?: Credential.Value,
  dependencies?: Dependencies,
) {
  if (Provider.isAISDK(model.package)) {
    const resolved = prepareRuntimeModel(model)
    const loadAISDK = dependencies?.loadAISDK
    if (!loadAISDK) return yield* unsupported(resolved)
    const settings = yield* prepareProviderSettings(
      resolved,
      Provider.mergeOverlay(
        resolved.settings,
        nativeCredentialSettings(resolved, resolved.package ?? "", credential),
      ) ?? {},
    )
    return yield* loadAISDK({ ...resolved, settings }).pipe(
      Effect.mapError((error) => initialization(resolved, "init", error.cause)),
    )
  }
  const { resolved, configured, module, settings } = yield* loadCatalogPackage(model, credential, dependencies)
  const built = yield* constructPackageModel(resolved, module, settings)
  if (built.kind !== "language") return yield* unsupported(resolved)
  const apiPath = typeof configured.path === "string" && configured.path.length > 0 ? configured.path : undefined
  return yield* Effect.try({
    try: () => {
      const transport = packageTransport(resolved, configured)
      const base = resolved.compatibility
        ? capabilities(built.capabilities, resolved.compatibility)
        : built.capabilities
      // An API from `Api.make` reads `native` itself, so its options keep the names they were given.
      const typed = built.api.nativeKeys
      return {
        ...built,
        ...(apiPath === undefined ? {} : { api: built.api.with({ path: apiPath }) }),
        provider: ProviderID.make(resolved.canonical ?? resolved.providerID),
        // The catalog's freeform formats decide whether the AI package sends a tool as raw text, and with which grammar.
        capabilities: {
          ...base,
          tools: { ...base?.tools, freeform: model.capabilities.freeform ?? [] },
          ...(model.capabilities.temperature === undefined ? {} : { temperature: model.capabilities.temperature }),
        },
        compatibility: resolved.compatibility
          ? Object.assign({}, built.compatibility, Struct.omit(resolved.compatibility, CAPABILITY_KEYS))
          : built.compatibility,
        // Timeouts and body encoding are transport policy, so they land on the model's options instead of package settings.
        options: {
          ...built.options,
          native:
            typed === undefined || built.options?.native === undefined
              ? built.options?.native
              : AISDKNative.nativeOptions(built.options.native, typed),
          http: {
            ...built.options?.http,
            timeout: transport.timeout,
            encoding: defaultEncoding(resolved, configured, built.api.baseURL),
            tls: transport.tls,
          },
        },
      }
    },
    catch: (cause) => constructionError(resolved, cause),
  })
})

// Config `compatibility` keys the AI package reads as model capabilities.
const CAPABILITY_KEYS = [
  "supportsPromptCacheKey",
  "streamUsage",
  "supportsEffortUpdates",
  "supportsSystemUpdates",
  "supportsToolUpdates",
  "supportsThinkingBlockBinding",
  "cacheFormat",
] as const

const capabilities = (base: AIModel["capabilities"], compatibility: Compatibility) => {
  // A cache format declares the endpoint takes inline markers: Anthropic's on tools, system and messages, Alibaba's
  // without tools. It wins over the API's own placement.
  const explicit =
    compatibility.cacheFormat === undefined
      ? {}
      : { explicit: { targets: compatibility.cacheFormat === "alibaba" ? QWEN_TARGETS : ANTHROPIC_TARGETS } }
  const affinity =
    "supportsPromptCacheKey" in compatibility && base?.cache !== false
      ? { affinity: compatibility.supportsPromptCacheKey }
      : {}
  const reasoning = {
    ...("supportsEffortUpdates" in compatibility ? { updates: compatibility.supportsEffortUpdates } : {}),
    ...("supportsThinkingBlockBinding" in compatibility
      ? { blockBinding: compatibility.supportsThinkingBlockBinding }
      : {}),
  }
  return {
    ...base,
    ...(compatibility.cacheFormat !== undefined || "affinity" in affinity
      ? { cache: { ...(base?.cache === false ? {} : base?.cache), ...affinity, ...explicit } }
      : {}),
    ...("streamUsage" in compatibility ? { streamUsage: compatibility.streamUsage } : {}),
    ...(Object.keys(reasoning).length > 0 ? { reasoning: { ...base?.reasoning, ...reasoning } } : {}),
    ...("supportsSystemUpdates" in compatibility ? { systemUpdates: compatibility.supportsSystemUpdates } : {}),
    ...("supportsToolUpdates" in compatibility
      ? { tools: { ...base?.tools, updates: compatibility.supportsToolUpdates } }
      : {}),
  }
}

const ANTHROPIC_TARGETS = ["tools", "system", "messages"] as const
const QWEN_TARGETS = ["system", "messages"] as const

const gzipProviders = new Set<string>([Provider.ID.opencode, "opencode-go"])

const isOpencodeHost = (value: string | undefined) => {
  if (!value || !URL.canParse(value)) return false
  const url = new URL(value)
  if (url.protocol !== "https:") return false
  const host = url.hostname.toLowerCase()
  return host === "opencode.ai" || host.endsWith(".opencode.ai")
}

const defaultEncoding = (
  resolved: RuntimeInfo,
  configured: Readonly<Record<string, unknown>>,
  baseURL: string | undefined,
) => {
  const explicit = Provider.encoding(configured)
  if (explicit !== undefined) return explicit
  if (["1", "true"].includes(globalThis.process?.env?.OPENCODE_DISABLE_GZIP?.toLowerCase() ?? "")) return undefined
  return gzipProviders.has(resolved.canonical ?? resolved.providerID) && isOpencodeHost(baseURL)
    ? ("gzip" as const)
    : undefined
}

/** Settings and package loading shared by every model type: credentials, variables, canonical provider, overlays. */
const loadCatalogPackage = Effect.fn("ModelResolver.loadCatalogPackage")(function* (
  model: RuntimeInfo,
  credential?: Credential.Value,
  dependencies?: Dependencies,
) {
  const resolved = prepareRuntimeModel(model)
  const configured = resolved.settings ?? {}
  const specifier = Provider.packageName(resolved.package)
  if (!specifier || Provider.isAISDK(specifier)) return yield* unsupported(resolved)
  const mapped = yield* prepareProviderSettings(resolved, Provider.nativeSettings(configured))
  const module = yield* (dependencies?.loadPackage ?? Provider.loadPackage)(specifier).pipe(
    Effect.mapError((error) => initialization(resolved, "load", error.cause)),
  )
  const settings = {
    ...Struct.omit(mapped, [
      "path",
      ...AISDKNative.sdkSettings,
      ...foreignConnectionKeys(resolved, specifier),
      ...(credential ? Provider.CREDENTIAL_KEYS : []),
    ]),
    ...(resolved.canonical === undefined ? {} : { provider: resolved.canonical }),
    ...nativeCredentialSettings(resolved, specifier, credential),
    headers: resolved.headers,
    // `extraBody` is the AI SDK spelling of `body`; a key in both takes the `body` value.
    body: isRecord(mapped.extraBody) ? Provider.mergeOverlay(mapped.extraBody, resolved.body) : resolved.body,
  }
  // The AI SDK's `includeUsage: false` turns off `stream_options` for hosts that reject it; `compatibility` wins.
  const compatibility =
    configured.includeUsage === false ? { streamUsage: false, ...resolved.compatibility } : resolved.compatibility
  return { resolved: { ...resolved, compatibility }, configured, module, settings }
})

type MediaModel = AIModel<"image" | "video" | "decision" | "transcription" | "speech">
type PackageModel = ReturnType<Provider.Package["model"]>

const isPackageModel = (value: unknown): value is PackageModel => isRecord(value) && typeof value.kind === "string"

const constructPackageModel = Effect.fnUntraced(function* (
  resolved: RuntimeInfo,
  module: Provider.Package,
  settings: Readonly<Record<string, unknown>>,
) {
  const built = yield* Effect.try({
    try: () => module.model(resolved.modelID ?? resolved.id, settings),
    catch: (cause) => constructionError(resolved, cause),
  })
  if (!isPackageModel(built))
    return yield* constructionError(
      resolved,
      new TypeError(`Provider package ${resolved.package ?? "unknown"} model() did not return a model`),
    )
  return built
})

const packageTransport = (resolved: RuntimeInfo, configured: Readonly<Record<string, unknown>>) => {
  const timeouts = Provider.timeouts(configured, resolved.family)
  return {
    timeout: { total: timeouts.timeout, headers: timeouts.headerTimeout, chunk: timeouts.chunkTimeout },
    tls: Provider.tls(configured),
  }
}

/**
 * Builds an image, video, decision, transcription or speech model from its catalog package. The entrypoint
 * (`providers/<P>/images`) exports the same `model(modelID, settings)` as chat; a package that returns another kind of
 * model cannot serve this type.
 */
const fromCatalogMedia = Effect.fn("ModelResolver.fromCatalogMedia")(function* <Runtime extends MediaModel>(
  model: RuntimeInfo,
  is: (model: PackageModel) => model is Runtime,
  credential?: Credential.Value,
  dependencies?: Dependencies,
) {
  const { resolved, configured, module, settings } = yield* loadCatalogPackage(model, credential, dependencies)
  const runtime = yield* constructPackageModel(resolved, module, settings)
  // Catalog and config compatibility tell a decision route how its host takes media, as chat does above.
  const mediaInput = resolved.compatibility?.mediaInput
  const adapted =
    runtime.kind === "decision" && mediaInput !== undefined
      ? { ...runtime, compatibility: { ...runtime.compatibility, mediaInput } }
      : runtime
  if (!is(adapted)) return yield* unsupported(resolved)
  const apiPath = typeof configured.path === "string" && configured.path.length > 0 ? configured.path : undefined
  const transport = packageTransport(resolved, configured)
  return {
    ...adapted,
    ...(apiPath === undefined ? {} : { api: adapted.api.with({ path: apiPath }) }),
    options: {
      ...adapted.options,
      http: {
        ...adapted.options?.http,
        timeout: transport.timeout,
        tls: transport.tls,
      },
    },
  }
})

const byKind =
  <K extends MediaModel["kind"]>(kind: K) =>
  (model: PackageModel): model is Extract<MediaModel, { readonly kind: K }> =>
    model.kind === kind

const constructionError = (model: RuntimeInfo, cause: unknown) =>
  cause instanceof AIError && cause.reason._tag === "ProviderConfiguration"
    ? new ModelConfigurationError({
        providerID: model.providerID,
        modelID: model.id,
        package: model.package ?? "unknown",
        detail: cause.message,
      })
    : initialization(model, "construct", cause)

function prepareRuntimeModel(model: RuntimeInfo) {
  if (model.settings?.apiKey !== "") return model
  return { ...model, settings: Struct.omit(model.settings, ["apiKey"]) }
}

function validateProviderVariables(
  model: RuntimeInfo,
  resolved: AIModel,
): Effect.Effect<AIModel, UnresolvedProviderVariablesError> {
  const baseURL = resolved.api.baseURL
  if (typeof baseURL !== "string") return Effect.succeed(resolved)
  const failure = unresolvedProviderVariables(model, baseURL)
  return failure ? Effect.fail(failure) : Effect.succeed(resolved)
}

function prepareProviderSettings(
  model: RuntimeInfo,
  settings: Readonly<Record<string, unknown>>,
): Effect.Effect<Readonly<Record<string, unknown>>, UnresolvedProviderVariablesError> {
  const baseURL = settings.baseURL
  if (typeof baseURL !== "string") return Effect.succeed(settings)
  return prepareProviderURL(model, baseURL, settings).pipe(
    Effect.map((prepared) => (prepared === baseURL ? settings : { ...settings, baseURL: prepared })),
  )
}

function prepareProviderURL(
  model: RuntimeInfo,
  baseURL: string,
  settings: Readonly<Record<string, unknown>>,
): Effect.Effect<string, UnresolvedProviderVariablesError> {
  if (!baseURL.includes("${")) return Effect.succeed(baseURL)
  // Catalog Bedrock URLs are model settings while `region` is a provider setting, so they only meet here.
  const prepared = baseURL.replace(
    /\$\{([^}]+)\}/g,
    (placeholder, name: string) =>
      (name === "AWS_REGION" && typeof settings.region === "string" ? settings.region : process.env[name]) ??
      placeholder,
  )
  const failure = unresolvedProviderVariables(model, prepared)
  return failure ? Effect.fail(failure) : Effect.succeed(prepared)
}

function unresolvedProviderVariables(model: RuntimeInfo, baseURL: string) {
  const variables = new Set(Array.from(baseURL.matchAll(/\$\{([^}]+)\}/g), (match) => match[1]))
  if (variables.size === 0) return
  return new UnresolvedProviderVariablesError({
    providerID: model.providerID,
    modelID: model.id,
    variables: Array.from(variables),
  })
}

const nativeCredentialSettings = (model: RuntimeInfo, specifier: string, credential: Credential.Value | undefined) => {
  if (!credential) return {}
  if (credential.type === "key") return { apiKey: credential.key }
  if (credential.type === "oauth") return tokenSettings(specifier, credential.access)
  // The Bedrock plugin projects the saved profile into settings; SigV4 keeps an ambient bearer token from taking over.
  if (ProviderPackages.get(specifier)?.auth === "sigv4") return { auth: "sigv4" }
  // The Azure plugin's request hooks replace this with an Entra ID token from the Azure CLI; it only gets the
  // request past the package's own credential check.
  if (model.providerID === Provider.ID.azure) return tokenSettings(specifier, "azure-cli")
  return {}
}

const tokenSettings = (specifier: string, token: string) => ({
  [ProviderPackages.oauthTokenKey(specifier)]: token,
})

const unsupported = (model: RuntimeInfo) =>
  new UnsupportedPackageError({
    providerID: model.providerID,
    modelID: model.id,
    package: model.package ?? "unknown",
  })

const initialization = (model: RuntimeInfo, phase: InitializationPhase, cause: unknown) =>
  new ModelInitializationError({
    providerID: model.providerID,
    modelID: model.id,
    package: model.package ?? "unknown",
    phase,
    detail: causeMessage(cause) ?? `${phase} failed for ${model.package ?? "unknown"}`,
  })

// Unexpected throws still carry the most useful diagnosis in their message; a stack or an unknown value does not.
const causeMessage = (cause: unknown): string | undefined => {
  if (typeof cause === "string") return cause.trim() || undefined
  if (!(cause instanceof globalThis.Error)) return undefined
  const message = cause.message.trim()
  if (message) return message
  return causeMessage(cause.cause)
}

export const resolveModel = (
  model: Info,
  variant: VariantID | undefined,
  credential?: Credential.Value,
  dependencies?: Dependencies,
): Effect.Effect<
  AIModel,
  | VariantUnavailableError
  | UnsupportedPackageError
  | ModelConfigurationError
  | ModelInitializationError
  | UnresolvedProviderVariablesError
  | UnsupportedCompactionError
> => withVariant(model, variant).pipe(Effect.flatMap((model) => fromCatalogModel(model, credential, dependencies)))

export const hasPackage = (model: Info) => Boolean(model.package)

/** Resolves catalog selections into runtime models for the current Location. */
export const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const providers = yield* Provider.Service
    const models = yield* Model.Service
    const integrations = yield* Integration.Service
    const identities = yield* Identity.Service
    const npm = yield* Npm.Service
    const aisdk = yield* AISDK.Service
    const hooks = Option.getOrUndefined(yield* Effect.serviceOption(PluginHooks.Service))
    const dependencies: Dependencies = {
      loadPackage: (specifier) => Provider.loadPackage(specifier, npm),
      loadAISDK: (model) => aisdk.model(model),
    }
    const prepare = Effect.fn("ModelResolver.prepare")(function* (selected: Info, variant?: VariantID) {
      const provider = yield* providers.get(selected.providerID)
      // Read on every resolve, not when config loads, so each request carries the identity's current token.
      const authorized = <A>(effect: Effect.Effect<A, Identity.Error>) =>
        effect.pipe(Effect.mapError((cause) => new Integration.AuthorizationError({ cause })))
      // Only an identity the provider names explicitly is used; one it doesn't define fails rather than falling back.
      const named = provider?.experimental?.identity
      const token = named === undefined ? undefined : yield* authorized(identities.token(named))
      const integrationID = provider?.integrationID ?? Integration.ID.make(selected.providerID)
      const connection = token === undefined ? yield* integrations.connection.active(integrationID) : undefined
      const credential = connection ? yield* integrations.connection.resolve(connection) : undefined
      // Reject orphaned OAuth credentials (such as legacy auth.json entries migrated under `google`) when the
      // integration declares no OAuth method and no plugin hook intercepts requests for this provider.
      if (connection?.type === "credential" && credential?.type === "oauth") {
        const integration = yield* integrations.get(integrationID)
        const handlesOAuth =
          !integration ||
          integration.methods.length === 0 ||
          integration.methods.some((method) => method.type === "oauth") ||
          (hooks !== undefined &&
            ((yield* hooks.has("session", "http.request", selected.providerID)) ||
              (yield* hooks.has("aisdk", "language", selected.providerID))))
        if (!handlesOAuth) {
          return yield* new Integration.AuthorizationError({
            cause: new Error(orphanedOAuthMessage(integration, connection.id)),
          })
        }
      }
      const selectedVariant = yield* withVariant(selected, variant)
      const headers = yield* authorized(identities.headers(selectedVariant.headers))
      const defaults = inheritedSettings(provider, selectedVariant.package)
      const settings = Provider.mergeOverlay(defaults, Provider.modelSettings(selectedVariant.settings))
      // A foreign endpoint can still use the provider's AWS region in its URL.
      if (
        typeof provider?.settings?.region === "string" &&
        typeof settings?.baseURL === "string" &&
        settings.region === undefined
      )
        settings.baseURL = yield* prepareProviderURL(selectedVariant, settings.baseURL, provider.settings)
      const runtimeInfo: RuntimeInfo =
        named === undefined || token === undefined
          ? { ...selectedVariant, headers, settings }
          : {
              ...selectedVariant,
              headers: Identity.requestHeaders({
                identity: named,
                token,
                headers: selectedVariant.headers,
                filled: headers,
              }),
              // The identity's token replaces any configured key. AI SDK packages require a key, so they get a
              // placeholder that their transport removes before the request leaves; see AISDK.IDENTITY_KEY.
              settings: {
                ...(settings && Struct.omit(settings, Provider.CREDENTIAL_KEYS)),
                apiKey: Provider.isAISDK(selectedVariant.package) ? AISDK.IDENTITY_KEY : false,
              },
            }
      const providerScope = {
        id: selectedVariant.providerID,
        canonical: selectedVariant.canonical ?? provider?.canonical,
      }
      if (isLiteLLMProvider(providerScope) && credential?.type === "oauth" && credential.methodID === "browser") {
        // Resolve template placeholders before comparing the proxy URL with the one saved on the sign-in.
        const resolved = yield* prepareProviderSettings(runtimeInfo, runtimeInfo.settings ?? {})
        if (!acceptsLiteLLMToken(credential, resolved.baseURL, providerScope))
          return yield* new Integration.AuthorizationError({
            cause: new Error(`Sign in to ${selected.providerID} for its configured LiteLLM proxy.`),
          })
      }
      return {
        provider,
        credential,
        credentialID: connection?.type === "credential" ? connection.id : undefined,
        runtimeInfo,
      }
    })
    const load = Effect.fn("ModelResolver.resolveModel")(function* (selected: Info, variant?: VariantID) {
      const { provider, credential, credentialID, runtimeInfo } = yield* prepare(selected, variant)
      // AI SDK packages read their own environment, so they keep their settings.
      const model = yield* fromCatalogModel(
        Provider.isAISDK(runtimeInfo.package) ? runtimeInfo : withKeylessAuth(provider, credential, runtimeInfo),
        credential,
        dependencies,
      )
      return {
        model,
        ref: Ref.make({
          id: selected.id,
          providerID: selected.providerID,
          ...(variant === undefined ? {} : { variant }),
        }),
        ...(selected.family === undefined ? {} : { family: selected.family }),
        credentialID,
        capabilities: selected.capabilities,
        cost: selected.cost,
        limit: selected.limit,
        compaction: runtimeInfo.settings?.compaction,
        cache: runtimeInfo.settings?.cache,
        // The WebSocket transport can't present a client certificate, so `tls` keeps the model on HTTP.
        transport: Provider.tls(provider?.settings ?? {}) ? "http" : provider?.settings?.transport,
        chunkTimeout: Provider.timeout(provider?.settings?.chunkTimeout),
        fetch: Provider.isAISDK(runtimeInfo.package) ? AISDK.requestFetch(runtimeInfo.settings ?? {}) : undefined,
      }
    })
    const loadMedia = Effect.fnUntraced(function* <K extends MediaModel["kind"]>(ref: Ref, kind: K) {
      const found = (yield* models.available([kind])).find(
        (model) => model.providerID === ref.providerID && model.id === ref.id,
      )
      if (!found) return undefined
      const entrypoint = kind === "transcription" ? transcriptionEntrypoints.get(found.package ?? "") : undefined
      const info = entrypoint ? { ...found, package: entrypoint } : found
      // `@opencode/ai` exports no protocol modules, so a protocol without an entrypoint can't be loaded.
      if (info.package?.startsWith("@opencode/ai/protocols/")) return yield* unsupported(info)
      const { provider, credential, runtimeInfo } = yield* prepare(info, ref.variant)
      return yield* fromCatalogMedia(
        withKeylessAuth(provider, credential, runtimeInfo),
        byKind(kind),
        credential,
        dependencies,
      )
    })
    const fallback = Effect.fn("ModelResolver.fallback")(function* () {
      const model = yield* models.default()
      if (model && hasPackage(model)) return model
      return (yield* models.available()).find((model) => hasPackage(model) && Model.supportsText(model))
    })
    return Service.of({
      resolve: Effect.fn("ModelResolver.resolve")(function* (requested) {
        const selected = requested ? yield* models.get(requested.providerID, requested.id) : yield* fallback()
        if (!selected) return undefined
        return yield* load(selected, requested?.variant)
      }),
      fallback,
      resolveModel: load,
      resolveImage: Effect.fn("ModelResolver.resolveImage")(function* (ref) {
        return yield* loadMedia(ref, "image")
      }),
      resolveVideo: Effect.fn("ModelResolver.resolveVideo")(function* (ref) {
        return yield* loadMedia(ref, "video")
      }),
      resolveDecision: Effect.fn("ModelResolver.resolveDecision")(function* (ref) {
        return yield* loadMedia(ref, "decision")
      }),
      resolveTranscription: Effect.fn("ModelResolver.resolveTranscription")(function* (ref) {
        return yield* loadMedia(ref, "transcription")
      }),
      resolveSpeech: Effect.fn("ModelResolver.resolveSpeech")(function* (ref) {
        return yield* loadMedia(ref, "speech")
      }),
    })
  }),
)

function hasConfiguredAuth(model: RuntimeInfo) {
  return Provider.CREDENTIAL_KEYS.some((key) => {
    const value = model.settings?.[key]
    return typeof value === "string" && value !== ""
  })
}

// An enabled provider without a key is a keyless host: the package gets `apiKey: false` and builds no auth.
function withKeylessAuth(
  provider: Provider.Info | undefined,
  credential: Credential.Value | undefined,
  model: RuntimeInfo,
) {
  const keyless =
    provider?.activation === "enabled" &&
    credential === undefined &&
    !hasConfiguredAuth(model) &&
    ProviderPackages.usesAPIKeyAuth(model.package)
  return keyless ? { ...model, settings: { ...model.settings, apiKey: false } } : model
}

function orphanedOAuthMessage(integration: Integration.Info, credentialID: Credential.ID) {
  const remove = `opencode auth logout ${integration.id} ${credentialID}`
  if (integration.id === Integration.ID.make("google")) {
    return `${integration.name} does not support OAuth credentials. Remove the stale credential with \`${remove}\`, then add a Gemini API key or sign in with Google AI Ultra plan (google-ai-plan).`
  }
  return `${integration.name} does not support OAuth credentials. Remove the stale credential with \`${remove}\` and reconnect.`
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Provider.node, Model.node, Integration.node, Identity.node, Npm.node, AISDK.node, PluginHooks.node],
})
