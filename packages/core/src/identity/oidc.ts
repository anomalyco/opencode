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
import { Clock, Data, Deferred, Effect, Exit } from "effect"
import { FetchHttpClient } from "effect/http"
import type { IncomingMessage, ServerResponse } from "node:http"
import { Credential } from "../credential.js"
import { Identity } from "../identity.js"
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
const UNKNOWN_LIFETIME = 60 * 60 * 1000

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
    const redirect = yield* loopbackRedirect(identity)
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
      // A request without this sign-in's state didn't come from its redirect, so it can't end the sign-in either.
      if (params.get("state") !== state)
        return void response
          .writeHead(400, { "Content-Type": "text/html" })
          .end(OauthCallbackPage.error("This link belongs to a different sign-in", { provider: name }))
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
      const error = params.get("error_description") || params.get("error")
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
    if (redirect && Number(redirect.port) !== port)
      return yield* Effect.fail(new Error(`The ${name} sign-in callback listens on ${port}, not ${redirect.port}`))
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
          // Asking for offline_access must not force a consent screen: Entra and others reject it when consent exists (#58319).
          skipOfflineAccessConsentPrompt: true,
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
      // Some identity providers (Okta) show their own error page for a refused user and never redirect back.
      instructions: `Sign in to ${name} in your browser. This window will close automatically. If the browser shows an error instead, cancel here and contact your administrator.`,
      mode: "auto" as const,
      callback,
      submit: OauthRedirect.submit({
        state,
        callback: code,
        received: (value, params) => ({ code: value, iss: params.get("iss") ?? undefined }),
      }),
    }
  })

// The identity provider sends the browser, and the code, to the redirect URI: it must reach this sign-in's listener.
const loopbackRedirect = (identity: ConfigIdentity.Oidc) => {
  if (!identity.redirect_uri) return Effect.succeed(undefined)
  const url = URL.parse(identity.redirect_uri)
  const invalid = (reason: string) =>
    Effect.fail(new Error(`Invalid redirect_uri for ${identity.name}: ${identity.redirect_uri} ${reason}`))
  if (!url || url.protocol !== "http:") return invalid("isn't an http:// URL")
  if (url.hostname !== "127.0.0.1" && url.hostname !== "localhost") return invalid("isn't on 127.0.0.1 or localhost")
  if (!url.port) return invalid("names no port")
  if (identity.callback_port !== undefined && Number(url.port) !== identity.callback_port)
    return invalid(`doesn't use callback_port ${identity.callback_port}`)
  return Effect.succeed(url)
}

/**
 * Renews a credential with its refresh token. Fails with RefreshRejected when only a new sign-in helps, which includes
 * a refresh that leaves an identity that sends the ID token without a valid one.
 */
export const refresh = (identity: ConfigIdentity.Oidc, current: Credential.OAuth) =>
  Effect.gen(function* () {
    // Never sends a refresh token to an issuer or client other than the one that issued it.
    if (!Identity.owns(identity, current))
      return yield* Effect.fail(new Error(`The credential wasn't issued by ${identity.issuer} for this client`))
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
    const renewed = yield* toCredential({ methodID: current.methodID, identity, tokens, previous: current })
    if (identity.token === "id" && !renewed.metadata?.idToken)
      return yield* new RefreshRejected({ message: "the refresh returned no ID token and the previous one expired" })
    return renewed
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
    // A refresh may leave the ID token out; the previous one is kept only while it is still valid.
    const previousID = input.previous?.metadata?.idToken
    const reusable = typeof previousID === "string" && (Identity.expiry(previousID) ?? 0) > now ? previousID : undefined
    const idToken = input.tokens.id_token ?? reusable
    const refresh = input.tokens.refresh_token ?? input.previous?.refresh ?? ""
    // Without a lifetime, a JWT access token's own expiry applies. An opaque token is renewed hourly while there is a
    // refresh token to renew it with, and otherwise sent until the gateway refuses it.
    const access = input.tokens.expires_in
      ? now + input.tokens.expires_in * 1000
      : (Identity.expiry(input.tokens.access_token) ?? (refresh ? now + UNKNOWN_LIFETIME : 0))
    const id = input.identity.token === "id" && idToken ? (Identity.expiry(idToken) ?? 0) : 0
    return Credential.OAuth.make({
      type: "oauth",
      methodID: input.methodID,
      access: input.tokens.access_token,
      refresh,
      expires: access && id ? Math.min(access, id) : access || id,
      metadata: {
        // Binds the credential to this identity provider and client; see Identity.owns.
        issuer: input.identity.issuer,
        client_id: input.identity.client_id,
        ...(input.tokens.scope ? { scope: input.tokens.scope } : {}),
        ...(idToken ? { idToken } : {}),
      },
    })
  })

const toError = (error: unknown) => (error instanceof Error ? error : new Error(String(error)))
