import type { Auth } from "./route/auth.js"
import type { Secret } from "./secret.js"

// Package-private: a custom source keeps its signing, OAuth or bearer handler behind this key, out of public types.
const HANDLER = Symbol("opencode.ai.auth")

/**
 * Where a provider's credential comes from, as plain data. A provider makes one when it is called and every model it
 * builds shares it; the API decides how a key is sent. Environment variables are read when a request is sent.
 * `custom` is a handler the provider owns: Bedrock SigV4, Vertex access tokens and OAuth, bearer tokens.
 */
export type AuthSource =
  | { readonly type: "env"; readonly vars: ReadonlyArray<string> }
  | { readonly type: "key"; readonly key: Secret }
  | { readonly type: "none" }
  | { readonly type: "custom" }

/** A source whose handler signs or authorizes each request itself. */
export const custom = (handler: Auth.Definition): AuthSource => {
  const source = { type: "custom" as const, [HANDLER]: handler }
  return source
}

/** The handler behind a custom source. */
export const handlerOf = (source: AuthSource): Auth.Definition | undefined =>
  isCustom(source) ? source[HANDLER] : undefined

const isCustom = (source: object): source is { readonly [HANDLER]: Auth.Definition } => HANDLER in source

/** What an API's own auth implies without a key: its environment variables, or its handler. */
export const sourceOf = (auth: Auth.Authentication | undefined): AuthSource => {
  if (auth === undefined) return { type: "none" }
  return "type" in auth ? { type: "env", vars: auth.env } : custom(auth)
}
