export * as CopilotRequestProvenance from "./request-provenance.js"

import { Credential } from "@opencode/schema/credential"
import { Context, Option, Schema } from "effect"

const Attribution = Schema.Struct({ credentialID: Credential.ID, endpointID: Schema.String })
export type Attribution = typeof Attribution.Type
const decode = Schema.decodeUnknownOption(Attribution)
export const fromStorage = (value: unknown) => Option.getOrUndefined(decode(value))

export const trustedHttpHooks = new WeakSet<Function>()
export const NoRedirect = Context.Reference<boolean>("@opencode/CopilotResponses/NoRedirect", {
  defaultValue: () => false,
})

export const source = new WeakMap<object, Attribution>()
