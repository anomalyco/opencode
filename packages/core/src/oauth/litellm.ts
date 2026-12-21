import type { Credential } from "@opencode/schema/credential"
import { Option, Schema } from "effect"
import { gatewayURL } from "../util/gateway-url.js"

export const providerID = "litellm"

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

/** Whether a provider is LiteLLM itself or a named gateway configured with `litellm` as its canonical provider. */
export function isLiteLLMProvider(provider: { readonly id: string; readonly canonical?: string }) {
  return provider.id === providerID || provider.canonical === providerID
}

/**
 * A saved LiteLLM browser sign-in belongs to its proxy even if the configured provider is renamed or repointed.
 * Other providers' credentials and LiteLLM keys always pass; undecodable LiteLLM browser metadata fails closed.
 */
export function acceptsLiteLLMToken(
  credential: Credential.Value | undefined,
  url: unknown,
  provider: { readonly id: string; readonly canonical?: string },
) {
  if (!isLiteLLMProvider(provider)) return true
  if (credential?.type !== "oauth" || credential.methodID !== "browser") return true
  const sign = Option.getOrUndefined(decodeSignIn(credential.metadata))
  if (!sign) return false
  return gatewayURL(url, "/v1") === sign.baseURL
}
