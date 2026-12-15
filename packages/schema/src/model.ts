export * as Model from "./model.js"

import { Schema, Struct } from "effect"
import { optional, statics } from "./schema.js"
import { Provider } from "./provider.js"
import { Compatibility, MaxTokensField, MediaInput, ReasoningField } from "./model-compatibility.js"
import { Money } from "./money.js"
import { FreeformFormat } from "./tool.js"
import { ephemeral, inventory } from "./event.js"

export const ID = Schema.String.pipe(Schema.brand("Model.ID"))
export type ID = typeof ID.Type

const Updated = ephemeral({ type: "model.updated", schema: {} })
export const Event = { Updated, Definitions: inventory(Updated) }

export const VariantID = Schema.String.pipe(Schema.brand("Model.VariantID"))
export type VariantID = typeof VariantID.Type

export const Ref = Schema.Struct({
  id: ID,
  providerID: Provider.ID,
  variant: VariantID.pipe(optional),
})
  .annotate({ identifier: "Model.Ref" })
  .pipe(
    statics((schema) => ({
      parse: (input: string) => {
        const providerEnd = input.indexOf("/")
        if (providerEnd <= 0) throw new Error(`Invalid model reference: ${input}`)
        const providerID = input.slice(0, providerEnd)
        const variantStart = input.indexOf("#", providerEnd + 1)
        const id = input.slice(providerEnd + 1, variantStart === -1 ? undefined : variantStart)
        const variant = variantStart === -1 ? undefined : input.slice(variantStart + 1)
        if (!id || providerID.includes("#") || (variant !== undefined && (!variant || variant.includes("#"))))
          throw new Error(`Invalid model reference: ${input}`)
        return schema.make({
          providerID: Provider.ID.make(providerID),
          id: ID.make(id),
          ...(variant ? { variant: VariantID.make(variant) } : {}),
        })
      },
    })),
  )
export interface Ref extends Schema.Schema.Type<typeof Ref> {}

export { Compatibility, MaxTokensField, MediaInput, ReasoningField }

export const Family = Schema.String.pipe(Schema.brand("Model.Family"))
export type Family = typeof Family.Type

/**
 * What a model produces, from models.dev. Open-ended: new types keep being added. Only chat models are offered for
 * sessions; an unset type means chat. Realtime models that answer in speech are offered as voice models.
 */
export type Type =
  | "chat"
  | "decision"
  | "image"
  | "video"
  | "realtime"
  | "embedding"
  | "transcription"
  | "speech"
  | (string & {})
export const Type: Schema.Codec<Type> = Schema.Union([
  Schema.Literals(["chat", "decision", "image", "video", "realtime", "embedding", "transcription", "speech"]),
  Schema.String,
]).annotate({ identifier: "Model.Type" })

export const Settings = Schema.StructWithRest(
  Schema.Struct(Struct.pick(Provider.Settings.schema.fields, ["compaction", "cache", "encoding"])),
  // Provider packages may define arbitrary model-level options beyond OpenCode's shared compaction policy.
  [Schema.Record(Schema.String, Schema.Any)],
).annotate({ identifier: "Model.Settings" })
export type Settings = typeof Settings.Type

// Variants switch request settings. The prompt cache belongs to the model, so a variant can't change it.
const VariantSettings = Schema.StructWithRest(
  Schema.Struct(Struct.omit(Settings.schema.fields, ["cache"])),
  Settings.records,
).annotate({ identifier: "Model.VariantSettings" })

export const Overlays = {
  settings: Settings.pipe(optional),
  headers: Schema.Record(Schema.String, Schema.String).pipe(optional),
  body: Schema.Record(Schema.String, Schema.Any).pipe(optional),
}

export interface Capabilities extends Schema.Schema.Type<typeof Capabilities> {}
export const Capabilities = Schema.Struct({
  tools: Schema.Boolean,
  /** Freeform tool input formats advertised by the selected API. Absent or empty means JSON tools only. */
  freeform: Schema.Array(FreeformFormat).pipe(optional),
  input: Schema.Array(Schema.String),
  output: Schema.Array(Schema.String),
  /** Whether the model accepts a sampling temperature. Unknown when unset. */
  temperature: Schema.Boolean.pipe(optional),
})
  .annotate({ identifier: "Model.Capabilities" })
  .pipe(
    statics(() => ({
      default: () => ({ tools: true, input: ["text", "image"], output: ["text"] }) satisfies Capabilities,
    })),
  )

export interface Cost extends Schema.Schema.Type<typeof Cost> {}
export const Cost = Schema.Struct({
  tier: Schema.Struct({
    type: Schema.tag("context"),
    size: Schema.Int,
  }).pipe(optional),
  input: Money.USDPerMillionTokens,
  output: Money.USDPerMillionTokens,
  cache: Schema.Struct({
    read: Money.USDPerMillionTokens,
    write: Money.USDPerMillionTokens,
  }),
}).annotate({ identifier: "Model.Cost" })

/** How a realtime model authenticates its WebSocket session: mint an ephemeral token, send no key, or pass the configured key directly. */
export const RealtimeAuth = Schema.Literals(["ephemeral", "none", "direct"]).annotate({
  identifier: "Model.RealtimeAuth",
})
export type RealtimeAuth = typeof RealtimeAuth.Type

/** How a realtime model is reached: its voice protocol (`openai-realtime`, `openai-live`, `xai-realtime`, `gemini-live`), transports, and WebSocket auth mode. */
export interface Realtime extends Schema.Schema.Type<typeof Realtime> {}
export const Realtime = Schema.Struct({
  protocol: Schema.String,
  transports: Schema.Array(Schema.Literals(["webrtc", "websocket"])).pipe(optional),
  auth: RealtimeAuth.pipe(optional),
}).annotate({ identifier: "Model.Realtime" })

export interface Variant extends Schema.Schema.Type<typeof Variant> {}
export const Variant = Schema.Struct({
  id: VariantID,
  ...Overlays,
  settings: VariantSettings.pipe(optional),
}).annotate({ identifier: "Model.Variant" })

/** Time windows when a model may be used, from the model's `availability` config. */
export interface Availability extends Schema.Schema.Type<typeof Availability> {}
export const Availability = Schema.Struct({
  /** `block` treats the windows as times the model may NOT be used; `allow` as the only times it may. */
  mode: Schema.Literals(["block", "allow"]).pipe(optional),
  windows: Schema.Array(
    Schema.Struct({
      /** Days the window starts on, `mon` to `sun`; every day when omitted. Overnight tails belong to the preceding day. */
      days: Schema.Literals(["mon", "tue", "wed", "thu", "fri", "sat", "sun"]).pipe(Schema.Array, optional),
      /** Inclusive start, HH:mm in the window's timezone. */
      start: Schema.String.check(Schema.isPattern(/^(?:[01]\d|2[0-3]):[0-5]\d$/u)),
      /** Exclusive end, HH:mm; earlier than `start` wraps past midnight. Equal endpoints cover the whole local calendar day. */
      end: Schema.String.check(Schema.isPattern(/^(?:[01]\d|2[0-3]):[0-5]\d$/u)),
    }),
  ),
  /** IANA timezone for window times; `UTC` when omitted. Invalid names fail model selection with a config error. */
  timezone: Schema.String.pipe(optional),
  /** Model used instead while a window blocks this one, as `provider/model` or `provider/model#variant`. */
  fallback: Schema.String.pipe(optional),
}).annotate({ identifier: "Model.Availability" })

/**
 * Set on a model that is another model served faster or slower, such as "gpt-5.5-fast" for "gpt-5.5". Clients offer
 * it as a speed of that model instead of listing it.
 */
export interface Speed extends Schema.Schema.Type<typeof Speed> {}
export const Speed = Schema.Struct({
  /** The same provider's model at its standard speed. */
  base: ID,
  /** The speed's name, such as "fast" or "flex". */
  id: Schema.String,
  /** Whether it is faster than the standard speed. A slower speed trades latency for a lower price. */
  faster: Schema.Boolean,
}).annotate({ identifier: "Model.Speed" })

/**
 * Set on a model priced below its regular price for a while, as models.dev lists it ("half price until March"). Clients
 * show it as an offer.
 */
export interface Promotion extends Schema.Schema.Type<typeof Promotion> {}
export const Promotion = Schema.Struct({
  /** The price now as a share of the regular price: 0.5 is half price, 0 is free. */
  factor: Schema.Finite,
  /** The first UTC day (YYYY-MM-DD) at the regular price again. */
  until: Schema.String,
}).annotate({ identifier: "Model.Promotion" })

export interface Info extends Schema.Schema.Type<typeof Info> {}
export const Info = Schema.Struct({
  id: ID,
  modelID: ID,
  providerID: Provider.ID,
  canonical: Provider.ID.pipe(optional),
  type: Type.pipe(optional),
  family: Family.pipe(optional),
  name: Schema.String,
  compatibility: Compatibility.pipe(optional),
  package: Provider.Package.pipe(optional),
  realtime: Realtime.pipe(optional),
  ...Overlays,
  capabilities: Capabilities,
  variants: Schema.Array(Variant),
  /** Experimental: may change without compatibility guarantees. */
  experimental: Schema.Struct({ speed: Speed.pipe(optional), promotion: Promotion.pipe(optional) }).pipe(optional),
  time: Schema.Struct({
    released: Schema.Finite,
  }),
  cost: Schema.Array(Cost),
  status: Schema.Literals(["alpha", "beta", "deprecated", "active"]),
  enabled: Schema.Boolean,
  availability: Availability.pipe(optional),
  limit: Schema.Struct({
    context: Schema.Int,
    input: Schema.Int.pipe(optional),
    output: Schema.Int,
  }),
})
  .annotate({ identifier: "Model.Info" })
  .pipe(
    statics(() => ({
      default: (providerID: Provider.ID, id: ID) =>
        ({
          id,
          modelID: id,
          providerID,
          name: id,
          capabilities: Capabilities.default(),
          variants: [],
          time: { released: 0 },
          cost: [],
          status: "active",
          enabled: true,
          limit: { context: 200_000, output: 32_000 },
        }) satisfies Info,
    })),
  )
