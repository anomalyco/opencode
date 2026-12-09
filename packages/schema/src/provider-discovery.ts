export * as ProviderDiscovery from "./provider-discovery.js"

import { Schema } from "effect"

/** The request formats a custom provider can speak, and so how its model list is read. */
export const Api = Schema.Literals(["openai", "anthropic"]).annotate({ identifier: "ProviderDiscovery.Api" })
export type Api = typeof Api.Type

export const Input = Schema.Struct({
  api: Api,
  baseURL: Schema.NonEmptyString,
  key: Schema.optional(Schema.String),
}).annotate({ identifier: "ProviderDiscovery.Input" })
export type Input = typeof Input.Type

export const Model = Schema.Struct({
  id: Schema.String,
  name: Schema.optional(Schema.String),
}).annotate({ identifier: "ProviderDiscovery.Model" })
export type Model = typeof Model.Type
