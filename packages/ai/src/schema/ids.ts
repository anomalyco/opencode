import { Schema } from "effect"
import { withStatics } from "@opencode/schema/schema"

/** Stable string identifier for a protocol implementation. */
export const ProtocolID = Schema.String
export type ProtocolID = string

/** Stable string identifier for the runnable route. */
export const RouteID = Schema.String
export type RouteID = string

declare const ModelIDSymbol: unique symbol
export type ModelID = string & { readonly [ModelIDSymbol]: "AI.ModelID" }
export const ModelID: Schema.Codec<ModelID, string> & { readonly make: (value: string) => ModelID } = withStatics(
  Schema.String as unknown as Schema.Codec<ModelID, string>,
  { make: (value: string) => Schema.decodeUnknownSync(Schema.String)(value) as ModelID },
)

declare const ProviderIDSymbol: unique symbol
export type ProviderID = string & { readonly [ProviderIDSymbol]: "AI.ProviderID" }
export const ProviderID: Schema.Codec<ProviderID, string> & { readonly make: (value: string) => ProviderID } =
  withStatics(Schema.String as unknown as Schema.Codec<ProviderID, string>, {
    make: (value: string) => Schema.decodeUnknownSync(Schema.String)(value) as ProviderID,
  })

export const ResponseID = Schema.String
export type ResponseID = string

export const ContentBlockID = Schema.String
export type ContentBlockID = string

export const ToolCallID = Schema.String
export type ToolCallID = string
