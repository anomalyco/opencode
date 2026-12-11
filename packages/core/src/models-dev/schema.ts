import { Option, Schema } from "effect"
import { ConfigProvider } from "@opencode/schema/config/provider"
import { MaxTokensField, MediaInput } from "@opencode/schema/model-compatibility"
import { Money } from "@opencode/schema/money"
import { FreeformFormat } from "@opencode/schema/tool"
import { Model } from "../model.js"

// Only the fields opencode reads are decoded. Unknown keys are ignored, and a model that
// doesn't match is skipped rather than failing the whole catalog.
export const Price = Money.USDPerMillionTokens
export const CacheWrite = Schema.Union([Price, Schema.Record(Schema.String, Price)])
export const CachePrices = Schema.Struct({
  read: Schema.optional(Price),
  write: Schema.optional(CacheWrite),
  explicit: Schema.optional(Schema.Struct({ write: Schema.optional(CacheWrite) })),
})
export const When = Schema.Record(Schema.String, Schema.Unknown)

// A number scales every price below it; an object scales only the prices it names.
export type Factor = number | { readonly [key: string]: Factor }
export const Factor: Schema.Codec<Factor> = Schema.Union([
  Schema.Finite,
  Schema.Record(
    Schema.String,
    Schema.suspend((): Schema.Codec<Factor> => Factor),
  ),
])

export const SourceCost = Schema.Struct({
  text: Schema.optional(
    Schema.Struct({
      input: Schema.optional(
        Schema.Struct({
          unit: Schema.optional(Schema.String),
          price: Price,
          cache: Schema.optional(CachePrices),
          overrides: Schema.optional(
            Schema.Array(
              Schema.Struct({ when: When, price: Schema.optional(Price), cache: Schema.optional(CachePrices) }),
            ),
          ),
        }),
      ),
      output: Schema.optional(
        Schema.Struct({
          unit: Schema.optional(Schema.String),
          price: Price,
          overrides: Schema.optional(Schema.Array(Schema.Struct({ when: When, price: Schema.optional(Price) }))),
        }),
      ),
    }),
  ),
  multipliers: Schema.optional(Schema.Array(Schema.Struct({ when: When, factor: Factor }))),
})
export type SourceCost = typeof SourceCost.Type

// API entries and modes are lists models.dev keeps adding to, so each is decoded on its own and an
// entry this version doesn't understand is skipped instead of failing the model.
export const SourceApi = Schema.Struct({
  base_url: Schema.optional(Schema.String),
  capabilities: Schema.optional(
    Schema.Struct({
      // Format names this version doesn't know are skipped when the route is built.
      tools: Schema.optional(Schema.Struct({ freeform: Schema.optional(Schema.Array(Schema.String)) })),
      // Mid-conversation changes the API takes without breaking the prompt cache.
      effort_updates: Schema.optional(Schema.Boolean),
      system_updates: Schema.optional(Schema.Boolean),
    }),
  ),
  sdk: Schema.optional(
    Schema.Struct({ aisdk: Schema.optional(Schema.String), opencodeai: Schema.optional(Schema.String) }),
  ),
  compatibility: Schema.optional(
    Schema.Struct({
      reasoning_field: Schema.optional(Schema.String),
      max_tokens_field: Schema.optional(Schema.String),
      media_input: Schema.optional(Schema.String),
    }),
  ),
})
export type SourceApi = typeof SourceApi.Type

export const SourceMode = Schema.Struct({
  service_tier: Schema.optional(Schema.String),
  cost: Schema.optional(SourceCost),
  body: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)),
  headers: Schema.optional(Schema.Record(Schema.String, Schema.String)),
})
export type SourceMode = typeof SourceMode.Type

export const SourceModel = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
  name: Schema.String,
  family: Schema.optional(Schema.String),
  release_date: Schema.String,
  status: Schema.optional(Schema.String),
  modalities: Schema.Struct({ input: Schema.Array(Schema.String), output: Schema.Array(Schema.String) }),
  capabilities: Schema.Struct({
    tools: Schema.Struct({ supported: Schema.Boolean }),
    reasoning: ConfigProvider.Reasoning,
    temperature: Schema.optional(Schema.Boolean),
    // The faster and slower ways the provider serves the model, such as "priority" or "flex".
    service_tier: Schema.optional(Schema.Array(Schema.String)),
  }),
  limit: Schema.optional(
    Schema.Struct({
      context: Schema.optional(Schema.Finite),
      input: Schema.optional(Schema.Finite),
      output: Schema.optional(Schema.Finite),
    }),
  ),
  cost: Schema.optional(SourceCost),
  // Ordered: the first API is the model's default.
  api: Schema.Record(Schema.String, Schema.Unknown),
  recommended_api: Schema.optional(Schema.Unknown),
  experimental: Schema.optional(
    Schema.Struct({ modes: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)) }),
  ),
})
export type SourceModel = typeof SourceModel.Type

export const SourceProvider = Schema.Struct({
  id: Schema.String,
  name: Schema.String,
  env: Schema.Array(Schema.String),
  models: Schema.Record(Schema.String, Schema.Unknown),
})
export type SourceProvider = typeof SourceProvider.Type

// The model types opencode keeps. Only chat models are offered for sessions; the others are listed by type, realtime
// ones that answer in speech also as voice models.
export const TYPES = ["chat", "decision", "image", "video", "realtime", "embedding", "transcription"] as const
export type ModelType = (typeof TYPES)[number]
const TYPE_SET: ReadonlySet<string> = new Set(TYPES)
export const isModelType = (value: string): value is ModelType => TYPE_SET.has(value)

// Temporary stopgap until the official v2 models.dev API, which returns these by default: the ChatGPT subscription
// sign-ins (Codex, Sign in with ChatGPT) serve a subset of OpenAI's models. models.dev lists each as a provider it hides
// unless asked for. They never become providers here: their model IDs are attached to `openai`, for that sign-in's
// plugin to read (see plugin/provider/openai-subscription-models.ts).
export const OPENAI_SUBSCRIPTIONS = ["openai-codex", "openai-chatgpt"] as const
export const Subscription = Schema.Struct({
  models: Schema.Record(
    Schema.String,
    Schema.Struct({
      id: Schema.String,
      experimental: Schema.optional(
        Schema.Struct({ modes: Schema.optional(Schema.Record(Schema.String, Schema.Unknown)) }),
      ),
    }),
  ),
})

export const ContextCondition = Schema.Struct({ gt: Schema.optional(Schema.Finite), gte: Schema.optional(Schema.Finite) })
// ISO dates (YYYY-MM-DD), which compare as strings.
export const DateCondition = Schema.Struct({
  lt: Schema.optional(Schema.String),
  lte: Schema.optional(Schema.String),
  gt: Schema.optional(Schema.String),
  gte: Schema.optional(Schema.String),
})
export type DateRange = typeof DateCondition.Type

export const DateCostSchema = Schema.Struct({
  providerID: Schema.String,
  modelID: Schema.String,
  cases: Schema.Array(
    Schema.Struct({
      date: Schema.optional(DateCondition),
      cost: Schema.Array(Model.Cost),
      promotion: Schema.optional(Model.Promotion),
    }),
  ),
})
export type DateCost = typeof DateCostSchema.Type

export const Catalog = Schema.Record(Schema.String, Schema.Unknown)
export const CatalogJson = Schema.fromJsonString(Catalog)
export const decodeCatalog = (text: string) => Schema.decodeUnknownEffect(CatalogJson)(text)

export const decodeModel = Schema.decodeUnknownResult(SourceModel)
export const decodeApi = Schema.decodeUnknownOption(SourceApi)
export const decodeMode = Schema.decodeUnknownOption(SourceMode)
export const decodeProvider = Schema.decodeUnknownOption(SourceProvider)
export const decodeSubscription = Schema.decodeUnknownOption(Subscription)
export const decodeContext = Schema.decodeUnknownOption(ContextCondition)
export const decodeServiceTier = Schema.decodeUnknownOption(Schema.Struct({ equals: Schema.optional(Schema.String) }))
export const decodeDate = Schema.decodeUnknownOption(DateCondition)
export const decodeMaxTokensField = Schema.decodeUnknownOption(MaxTokensField)
export const decodeMediaInput = Schema.decodeUnknownOption(MediaInput)
export const knownFreeformFormat = Schema.is(FreeformFormat)
export const decodeStatus = Schema.decodeUnknownOption(Schema.Literals(["alpha", "beta", "deprecated"]))

export function entries<A>(record: Record<string, unknown> | undefined, decode: (input: unknown) => Option.Option<A>) {
  return Object.entries(record ?? {}).flatMap(([key, value]) =>
    Option.match(decode(value), { onNone: () => [], onSome: (entry) => [[key, entry] as const] }),
  )
}