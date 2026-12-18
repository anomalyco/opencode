export * as Provider from "./provider.js"

import { Effect, Schema } from "effect"
import { Integration } from "./integration.js"
import { ProviderCompatibility } from "./model-compatibility.js"
import { optional, statics } from "./schema.js"
import { ephemeral, inventory } from "./event.js"

export const ID = Schema.String.pipe(
  Schema.brand("Provider.ID"),
  Schema.annotate({ identifier: "Provider.ID" }),
  statics((schema) => ({
    opencode: schema.make("opencode"),
    anthropic: schema.make("anthropic"),
    openai: schema.make("openai"),
    google: schema.make("google"),
    googleVertex: schema.make("google-vertex"),
    githubCopilot: schema.make("github-copilot"),
    claudeAgent: schema.make("claude-agent"),
    amazonBedrock: schema.make("amazon-bedrock"),
    azure: schema.make("azure"),
    openrouter: schema.make("openrouter"),
    mistral: schema.make("mistral"),
    gitlab: schema.make("gitlab"),
  })),
)
export type ID = typeof ID.Type

const Updated = ephemeral({ type: "provider.updated", schema: {} })
export const Event = { Updated, Definitions: inventory(Updated) }

export const Package = Schema.String
export type Package = typeof Package.Type

export const Activation = Schema.Literals(["auto", "enabled", "disabled"])
export type Activation = typeof Activation.Type

export const Compaction = Schema.Union([
  Schema.Struct({ type: Schema.Literal("summary") }),
  Schema.Struct({ type: Schema.Literal("native") }),
])
  .pipe(Schema.toTaggedUnion("type"))
  .annotate({ identifier: "Provider.Compaction" })
export type Compaction = typeof Compaction.Type

/** "websocket" on a route without a WebSocket channel warns and falls back to HTTP. */
export const Transport = Schema.Literals(["http", "websocket"]).annotate({ identifier: "Provider.Transport" })
export type Transport = typeof Transport.Type

/** Prompt-cache lifetime such as "5m", "30m", "1h" or "24h", in models.dev's duration format. */
export const CacheTTL = Schema.TemplateLiteral([Schema.Number, Schema.Literals(["ms", "s", "m", "h", "d"])])
  .check(Schema.isPattern(/^\d+(ms|s|m|h|d)$/))
  .annotate({ identifier: "Provider.CacheTTL" })
export type CacheTTL = typeof CacheTTL.Type

/** Keep-alive requests for this provider's or model's sessions; overrides the top-level `warming`. */
export const CacheWarming = Schema.Union([
  Schema.Boolean,
  Schema.Struct({
    // Settings hold JSON, so durations stay strings here; the warming plugin parses them.
    interval: Schema.Union([Schema.Literal("auto"), Schema.String])
      .pipe(optional)
      .annotate({ description: 'Duration such as "4 minutes", or "auto" (default) for 90% of the model\'s cache.ttl' }),
    duration: Schema.String.pipe(optional).annotate({ description: 'Duration such as "30 minutes"' }),
  }),
]).annotate({ identifier: "Provider.CacheWarming" })
export type CacheWarming = typeof CacheWarming.Type

/** Prompt-cache settings. `ttl` is sent to the provider as given; each provider accepts its own set. */
export const Cache = Schema.Struct({
  ttl: CacheTTL.pipe(optional),
  warming: CacheWarming.pipe(optional),
}).annotate({ identifier: "Provider.Cache" })
export type Cache = typeof Cache.Type

/** HTTP request body compression; only endpoints known to decode it should enable it. */
export const Encoding = Schema.Literals(["zstd", "gzip", "none"]).annotate({ identifier: "Provider.Encoding" })
export type Encoding = typeof Encoding.Type

const Timeout = Schema.Union([Schema.Finite, Schema.Literal(false)]).pipe(optional)

/** Client certificate for gateways that require mutual TLS. Values are PEM text; use `{file:...}` to read a file. */
export const Tls = Schema.Struct({
  cert: Schema.String.annotate({ description: "PEM client certificate, usually `{file:/path/to/client.pem}`" }),
  key: Schema.String.annotate({ description: "PEM private key, usually `{file:/path/to/client.key}`" }),
  passphrase: Schema.String.pipe(optional).annotate({ description: "Passphrase for an encrypted private key" }),
}).annotate({ identifier: "Provider.Tls" })
export type Tls = typeof Tls.Type

// The named fields are the settings OpenCode reads itself; every other key is a provider option for the provider package.
export const Settings = Schema.StructWithRest(
  Schema.Struct({
    timeout: Timeout,
    headerTimeout: Timeout,
    chunkTimeout: Timeout,
    compaction: Compaction.pipe(optional),
    cache: Cache.pipe(optional),
    transport: Transport.pipe(optional),
    encoding: Encoding.pipe(optional),
    tls: Tls.pipe(optional),
  }),
  [Schema.Record(Schema.String, Schema.Any)],
).annotate({ identifier: "Provider.Settings" })
export type Settings = typeof Settings.Type

export const Overlays = {
  settings: Settings.pipe(optional),
  headers: Schema.Record(Schema.String, Schema.String).pipe(optional),
  body: Schema.Record(Schema.String, Schema.Any).pipe(optional),
}

export interface Request extends Schema.Schema.Type<typeof Request> {}
export const Request = Schema.Struct({
  settings: Settings.pipe(Schema.withConstructorDefault(Effect.succeed({}))),
  headers: Schema.Record(Schema.String, Schema.String),
  body: Schema.Record(Schema.String, Schema.Any),
}).annotate({ identifier: "Provider.Request" })

export interface Info extends Schema.Schema.Type<typeof Info> {}
export const Info = Schema.Struct({
  id: ID,
  canonical: ID.pipe(optional),
  integrationID: Integration.ID.pipe(optional),
  name: Schema.String,
  activation: Activation,
  package: Package,
  /** Inherited by every model of this provider; model compatibility overrides individual fields. */
  compatibility: ProviderCompatibility.pipe(optional),
  ...Overlays,
  experimental: Schema.Struct({
    identity: Schema.String.pipe(optional).annotate({
      description:
        "Experimental: may change without compatibility guarantees. The configured identity whose token this provider sends, independent of integrationID.",
    }),
  }).pipe(optional),
})
  .annotate({ identifier: "Provider.Info" })
  .pipe(
    statics(() => ({
      empty: (id: ID): Info => ({ id, name: id, activation: "auto", package: "" }),
    })),
  )

// Only bundled adapters, so creating a custom provider can't make the server load arbitrary code.
export const CustomPackage = Schema.Literals([
  "@opencode/ai/providers/openai-compatible",
  "@opencode/ai/providers/anthropic-compatible",
]).annotate({ identifier: "Provider.CustomPackage" })
export type CustomPackage = typeof CustomPackage.Type

export const CustomDiscoveryFormat = Schema.Literals(["openai", "openrouter", "litellm"]).annotate({
  identifier: "Provider.CustomDiscoveryFormat",
})
export type CustomDiscoveryFormat = typeof CustomDiscoveryFormat.Type

export interface CustomDiscovery extends Schema.Schema.Type<typeof CustomDiscovery> {}
export const CustomDiscovery = Schema.Struct({
  format: CustomDiscoveryFormat,
  path: Schema.String.check(Schema.isPattern(/^\/(?![/\\])[^\\\s]*$/u)).pipe(optional),
}).annotate({ identifier: "Provider.CustomDiscovery" })

export interface CustomModel extends Schema.Schema.Type<typeof CustomModel> {}
export const CustomModel = Schema.Struct({
  id: Schema.NonEmptyString,
  name: Schema.String.pipe(optional),
  context: Schema.Int.check(Schema.isGreaterThan(0)).pipe(optional),
  output: Schema.Int.check(Schema.isGreaterThan(0)).pipe(optional),
  tools: Schema.Boolean.pipe(optional),
  images: Schema.Boolean.pipe(optional),
  reasoning: Schema.Boolean.pipe(optional),
}).annotate({ identifier: "Provider.CustomModel" })

/** A provider added from a client: written to the global config, with its API key stored as a credential. */
export interface Custom extends Schema.Schema.Type<typeof Custom> {}
export const Custom = Schema.Struct({
  id: Schema.String.check(Schema.isPattern(/^[a-z0-9][a-z0-9-_]*$/u)),
  name: Schema.NonEmptyString,
  package: CustomPackage,
  baseURL: Schema.String.check(Schema.isPattern(/^https?:\/\/[^\s]+$/u)),
  apiKey: Schema.String.pipe(optional),
  headers: Schema.Record(Schema.String, Schema.String).pipe(optional),
  discovery: CustomDiscovery.pipe(optional),
  models: Schema.Array(CustomModel).pipe(optional),
}).annotate({ identifier: "Provider.Custom" })
