import type { Credential } from "@opencode/schema/credential"
import { Option, Schema } from "effect"
import { gatewayURL } from "../plugin/provider/gateway.js"

// What renewing and revoking a sign-in need, kept on its credential.
const SignIn = Schema.Struct({
  baseURL: Schema.String,
  clientID: Schema.String,
  tokenEndpoint: Schema.String,
  revocationEndpoint: Schema.String,
  resource: Schema.String,
  userID: Schema.optional(Schema.String),
  teamID: Schema.optional(Schema.String),
  teamName: Schema.optional(Schema.String),
})
export type SignIn = typeof SignIn.Type
export const decodeSignIn = Schema.decodeUnknownOption(SignIn)

/** A saved LiteLLM browser sign-in belongs to its proxy even if the configured provider is renamed or repointed. */
export function acceptsLiteLLMToken(credential: Credential.Value | undefined, url: unknown) {
  if (credential?.type !== "oauth" || credential.methodID !== "browser") return true
  const sign = Option.getOrUndefined(decodeSignIn(credential.metadata))
  return !sign || gatewayURL(url, "/v1") === sign.baseURL
}
