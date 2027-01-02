export * as Provider from "./provider.js"

import { Effect, Schema } from "effect"
import { Percent } from "./config/compaction.js"
import { Integration } from "./integration.js"
import { ProviderCompatibility } from "./model-compatibility.js"
import { optional, PositiveInt, statics } from "./schema.js"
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
    // WHY (pQp): optional trigger threshold in input tokens for automatic compaction. PositiveInt
    // admits only a positive safe integer, so 0, negatives, fractions, numeric strings, percentages,
    // booleans, null and unsafe integers fail with the field path instead of silently becoming a
    // provider option through the rest record. nativeSettings strips every key named here before a
    // request reaches the provider, so the value stays local control information and is never sent
    // to the inference API.
    compactionThreshold: PositiveInt.pipe(optional).annotate({
      description:
        "Input tokens at which automatic compaction triggers; the model value replaces the provider value. Never sent to the provider.",
    }),
    // WHY (pQp): besides the absolute token trigger, a model can name its own share of the window,
    // so one model can compact earlier than the context-size classes suggest. Percent is the same
    // 1%..99% pattern as compaction.buffer, so "0%", "100%" or a bare number fail with the field
    // path. nativeSettings strips it like every key OpenCode reads itself.
    compactionThresholdPercent: Percent.pipe(optional).annotate({
      description:
        'Share of the model window at which automatic compaction triggers, such as "80%"; the absolute compactionThreshold wins over it, and it wins over the context-size classes. Never sent to the provider.',
    }),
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
