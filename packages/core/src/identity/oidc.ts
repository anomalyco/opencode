export * as IdentityOidc from "./oidc.js"

import {
  exchangeAuthorization,
  OAuthError,
  OAuthErrorCode,
  refreshAuthorization,
  startAuthorization,
  type AuthorizationServerMetadata,
  type FetchLike,
  type OAuthTokens,
} from "@modelcontextprotocol/client"
import type { ConfigIdentity } from "@opencode/schema/config/identity"
import { Clock, Data, Deferred, Effect, Exit, Option, Schema } from "effect"
import { FetchHttpClient } from "effect/http"
import type { IncomingMessage, ServerResponse } from "node:http"
import { Credential } from "../credential.js"
import { Integration } from "../integration.js"
import { McpOAuth } from "../mcp/oauth.js"
import { OauthLoopback } from "../oauth/loopback.js"
import { OauthCallbackPage } from "../oauth/page.js"
import { OauthRedirect } from "../oauth/redirect.js"

// OpenID Connect sign-in for an identity: discovery from the issuer, authorization code with PKCE, the loopback
// callback or a pasted redirect, and refresh. It shares the OAuth pieces MCP sign-in uses.

/** The identity provider refused the refresh token or the client: only a new sign-in helps. */
export class RefreshRejected extends Data.TaggedError("IdentityOidc.RefreshRejected")<{ readonly message: string }> {}

const rejections = new Set<string>([
  OAuthErrorCode.InvalidGrant,
  OAuthErrorCode.InvalidClient,
  OAuthErrorCode.UnauthorizedClient,
])

const DEFAULT_SCOPE = "openid"

export const authorize = (input: {
  readonly id: string
  readonly identity: ConfigIdentity.Oidc
  readonly methodID: Integration.MethodID
}) =>
  Effect.gen(function* () {
    const identity = input.identity
    const name = identity.name
    const fetchFn = yield* fetchLike
    const metadata = yield* discover(identity, fetchFn)
    const redirect = identity.redirect_uri ? URL.parse(identity.redirect_uri) : undefined
    if (redirect === null)
      return yield* Effect.fail(new Error(`Invalid redirect_uri for ${name}: ${identity.redirect_uri}`))
    const path = redirect?.pathname ?? "/callback"
    const state = Buffer.from(crypto.getRandomValues(new Uint8Array(32))).toString("base64url")
    const code = yield* Deferred.make<{ code: string; iss: string | undefined; response?: ServerResponse }, Error>()

    const handler = (request: IncomingMessage, response: ServerResponse) => {
      const url = new URL(request.url ?? "/", "http://127.0.0.1")
      if (url.pathname !== path) return void response.writeHead(404).end("Not found")
      const params = url.searchParams
      // Browsers can reach the callback without OAuth parameters (prefetches, reloads); keep waiting for the redirect.
      if (params.get("state") === null && !params.get("code") && !params.get("error"))
        return void response
          .writeHead(400, { "Content-Type": "text/html" })
          .end(OauthCallbackPage.error("Missing authorization code", { provider: name }))
      const fail = (reason: string, cancelled = false) => {
        Deferred.doneUnsafe(code, Exit.fail(new Error(reason)))
        response
          .writeHead(400, { "Content-Type": "text/html" })
          .end(
            cancelled
              ? OauthCallbackPage.cancelled({ provider: name })
              : OauthCallbackPage.error(reason, { provider: name }),
          )
      }
      if (params.get("state") !== state) return fail("OAuth state mismatch")
      const error = params.get("error_description") ?? params.get("error")
      if (error) return fail(error, params.get("error") === "access_denied")
      const value = params.get("code")
      if (!value) return fail("Missing authorization code")
      // The page waits for the token exchange so the browser never reports success for a rejected code.
      if (!Deferred.doneUnsafe(code, Exit.succeed({ code: value, iss: params.get("iss") ?? undefined, response })))
        response.writeHead(409).end("OAuth callback already received")
    }

    const { port } = yield* OauthLoopback.listenLoopback({
      port: identity.callback_port ?? (Number(redirect?.port) || 0),
      handler,
      inUse: (port) => `Port ${port} for the ${name} sign-in callback is in use`,
    })
    const redirectUri = identity.redirect_uri ?? `http://127.0.0.1:${port}${path}`
    const clientInformation = client(identity)
    const started = yield* Effect.tryPromise({
      try: () =>
        startAuthorization(identity.issuer, {
          metadata,
          clientInformation,
          redirectUrl: redirectUri,
          scope: identity.scope ?? DEFAULT_SCOPE,
          state,
        }),
      catch: toError,
    })
    const url = started.authorizationUrl
    // Google issues a refresh token only when asked with its own access_type, not the offline_access scope.
    if (url.hostname === "accounts.google.com" && !url.searchParams.has("access_type"))
      url.searchParams.set("access_type", "offline")

    const callback = Deferred.await(code).pipe(
      Effect.flatMap((value) =>
        Effect.tryPromise({
          try: () =>
            exchangeAuthorization(identity.issuer, {
              metadata,
              clientInformation,
              authorizationCode: value.code,
              iss: value.iss,
              codeVerifier: started.codeVerifier,
              redirectUri,
              fetchFn,
            }),
          catch: toError,
        }).pipe(
          Effect.flatMap((tokens) => toCredential({ methodID: input.methodID, identity, tokens })),
          Effect.tap(() => OauthLoopback.answer(value.response, name)),
          Effect.tapError((error) => OauthLoopback.answer(value.response, name, error.message)),
          Effect.onInterrupt(() => Effect.sync(() => value.response?.destroy())),
        ),
      ),
      Effect.tap(() => Effect.logInfo("identity sign-in completed", { identity: input.id })),
      Effect.tapError((error) =>
        Effect.logWarning("identity sign-in failed", { identity: input.id, message: error.message }),
      ),
    )

    return {
      url: url.toString(),
      instructions: `Sign in to ${name} in your browser. This window will close automatically.`,
      mode: "auto" as const,
      callback,
      submit: OauthRedirect.submit({
        state,
        callback: code,
        received: (value, params) => ({ code: value, iss: params.get("iss") ?? undefined }),
      }),
    }
  })

/** Renews a credential with its refresh token. Fails with RefreshRejected when only a new sign-in helps. */
export const refresh = (identity: ConfigIdentity.Oidc, current: Credential.OAuth) =>
  Effect.gen(function* () {
    if (!current.refresh) return yield* new RefreshRejected({ message: "no refresh token" })
    const fetchFn = yield* fetchLike
    const metadata = yield* discover(identity, fetchFn)
    const tokens = yield* Effect.tryPromise({
      try: () =>
        refreshAuthorization(identity.issuer, {
          metadata,
          clientInformation: client(identity),
          refreshToken: current.refresh,
          // Some identity providers (Microsoft Entra ID) refuse a refresh that names no scope.
          scope: identity.scope ?? DEFAULT_SCOPE,
          fetchFn,
        }),
      catch: (error) =>
        error instanceof OAuthError && rejections.has(error.code)
          ? new RefreshRejected({ message: error.message })
          : toError(error),
    })
    return yield* toCredential({ methodID: current.methodID, identity, tokens, previous: current })
  })

const fetchLike = Effect.gen(function* () {
  const fetch = yield* FetchHttpClient.Fetch
  const fetchFn: FetchLike = (url, init) => fetch(url, init)
  return fetchFn
})

const discover = (identity: ConfigIdentity.Oidc, fetchFn: FetchLike) =>
  Effect.tryPromise({ try: () => McpOAuth.discoverMetadata(identity.issuer, fetchFn), catch: toError }).pipe(
    Effect.flatMap((metadata: AuthorizationServerMetadata | undefined) =>
      metadata
        ? Effect.succeed(metadata)
        : Effect.fail(new Error(`No OpenID configuration found for ${identity.name} at ${identity.issuer}`)),
    ),
  )

const client = (identity: ConfigIdentity.Oidc) => ({
  client_id: identity.client_id,
  ...(identity.client_secret ? { client_secret: identity.client_secret } : {}),
})

const toCredential = (input: {
  readonly methodID: Integration.MethodID
  readonly identity: ConfigIdentity.Oidc
  readonly tokens: OAuthTokens
  readonly previous?: Credential.OAuth
}) =>
  Effect.map(Clock.currentTimeMillis, (now) => {
    // A refresh may leave the ID token out; the previous one stays until it expires.
    const previousID = input.previous?.metadata?.idToken
    const idToken = input.tokens.id_token ?? (typeof previousID === "string" ? previousID : undefined)
    const access = input.tokens.expires_in ? now + input.tokens.expires_in * 1000 : 0
    const id = input.identity.token === "id" && idToken ? (expiry(idToken) ?? 0) : 0
    return Credential.OAuth.make({
      type: "oauth",
      methodID: input.methodID,
      access: input.tokens.access_token,
      refresh: input.tokens.refresh_token ?? input.previous?.refresh ?? "",
      // The token sent is renewed before it expires; 0 means the identity provider gave no lifetime.
      expires: access && id ? Math.min(access, id) : access || id,
      metadata: {
        issuer: input.identity.issuer,
        ...(input.tokens.scope ? { scope: input.tokens.scope } : {}),
        ...(idToken ? { idToken } : {}),
      },
    })
  })

const decodeClaims = Schema.decodeUnknownOption(
  Schema.fromJsonString(Schema.Struct({ exp: Schema.optional(Schema.Number) })),
)

// The `exp` claim of a JWT, in milliseconds. The token is not verified: it came from the token endpoint directly.
const expiry = (jwt: string) => {
  const exp = Option.getOrUndefined(
    decodeClaims(Buffer.from(jwt.split(".")[1] ?? "", "base64url").toString("utf8")),
  )?.exp
  return exp === undefined ? undefined : exp * 1000
}

const toError = (error: unknown) => (error instanceof Error ? error : new Error(String(error)))
