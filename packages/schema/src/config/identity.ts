export * as ConfigIdentity from "./identity.js"

import { Schema } from "effect"
import { optional } from "../schema.js"

export const Token = Schema.Literals(["access", "id"]).annotate({
  identifier: "Config.Identity.Token",
  description:
    'Which token to send: "access" (default), the access token, or "id", the OpenID Connect ID token, for gateways that validate ID tokens.',
})
export type Token = typeof Token.Type

export class Oidc extends Schema.Class<Oidc>("Config.Identity.Oidc")({
  type: Schema.Literal("oidc"),
  name: Schema.String.annotate({
    description: 'Name of the sign-in, such as Acme SSO. Providers offer it as "Sign in with <name>" in /connect.',
  }),
  issuer: Schema.String.annotate({
    description: "OpenID Connect issuer URL. Its endpoints are discovered from /.well-known/openid-configuration.",
  }),
  client_id: Schema.String.annotate({ description: "Client ID registered with the identity provider." }),
  client_secret: Schema.String.pipe(optional).annotate({
    description: "Client secret, for identity providers that require one. A public client with PKCE is preferred.",
  }),
  scope: Schema.String.pipe(optional).annotate({
    description:
      'Scope to request. Defaults to "openid". Include offline_access (or the provider\'s equivalent) to renew tokens without signing in again.',
  }),
  token: Token.pipe(optional),
  callback_port: Schema.Int.check(Schema.isBetween({ minimum: 1, maximum: 65535 }))
    .pipe(optional)
    .annotate({
      description: "Port for the sign-in callback on 127.0.0.1, for identity providers that register a fixed redirect.",
    }),
  redirect_uri: Schema.String.pipe(optional).annotate({
    description: "Redirect URI registered with the identity provider. Defaults to http://127.0.0.1:<port>/callback.",
  }),
}) {}

export class Command extends Schema.Class<Command>("Config.Identity.Command")({
  type: Schema.Literal("command"),
  name: Schema.String.annotate({ description: "Name shown in messages, such as Acme SSO." }),
  command: Schema.String.pipe(Schema.Array).annotate({
    description:
      'Program and arguments that print a token: either the bare token, or JSON with "token" and an optional "expires_at" (ISO 8601 or Unix seconds). Runs on the machine running the opencode server.',
  }),
}) {}

export const Info = Schema.Union([Oidc, Command]).pipe(Schema.toTaggedUnion("type"))
export type Info = typeof Info.Type
