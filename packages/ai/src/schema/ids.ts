import { Schema } from "effect"
import { withStatics } from "@opencode/schema/schema"

/** Stable string identifier for a protocol implementation. */
export const ProtocolID = Schema.String
export type ProtocolID = string

/** Stable string identifier for the runnable route. */
export const RouteID = Schema.String
export type RouteID = string

type BrandedStringSchema<B extends string> = Schema.Codec<B, string> & {
  readonly "~type.make.in": B
  readonly "~type.make": B
  readonly Iso: B
  readonly make: (value: string) => B
}

export type ModelID = string & { readonly "~brand": "AI.ModelID" }
export const ModelID: BrandedStringSchema<ModelID> = withStatics(
  Schema.String as unknown as Schema.Codec<ModelID, string> & {
    readonly "~type.make.in": ModelID
    readonly "~type.make": ModelID
    readonly Iso: ModelID
  },
  { make: (value: string) => Schema.decodeUnknownSync(Schema.String)(value) as ModelID },
)

export type ProviderID = string & { readonly "~brand": "AI.ProviderID" }
export const ProviderID: BrandedStringSchema<ProviderID> = withStatics(
  Schema.String as unknown as Schema.Codec<ProviderID, string> & {
    readonly "~type.make.in": ProviderID
    readonly "~type.make": ProviderID
    readonly Iso: ProviderID
  },
  { make: (value: string) => Schema.decodeUnknownSync(Schema.String)(value) as ProviderID },
)

export const ResponseID = Schema.String
export type ResponseID = string

export const ContentBlockID = Schema.String
export type ContentBlockID = string

export const ToolCallID = Schema.String
export type ToolCallID = string
