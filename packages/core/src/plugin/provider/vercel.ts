import { Clock, Effect, Option, Schema } from "effect"
import { HttpClient, HttpClientRequest, HttpClientResponse } from "effect/http"
import { define } from "@opencode/plugin/effect/plugin"
import { Credential } from "../../credential.js"
import { Flag } from "../../flag.js"
import { Integration } from "../../integration.js"
import { OauthLoopback } from "../../oauth/loopback.js"
import { Provider } from "../../provider.js"
import type { PluginInternal } from "../internal.js"
import { credentialSettings, metadataSettings } from "./credential-settings.js"

const integrationID = Integration.ID.make("vercel")
const providerID = Provider.ID.make("vercel")
const methodID = Integration.MethodID.make("gateway-oauth")
// https://vercel.com/docs/sign-in-with-vercel/authorization-server-api
const authorizeURL = "https://vercel.com/oauth/authorize"
const tokenURL = "https://api.vercel.com/login/oauth/token"
const introspectURL = "https://api.vercel.com/login/oauth/token/introspect"
const revokeURL = "https://api.vercel.com/login/oauth/token/revoke"
const teamHeader = "x-vercel-ai-gateway-team"
// FIXME: the client ID of OpenCode's Vercel OAuth app.
export const clientID = "FIXME"

const PositiveSeconds = Schema.Int.check(Schema.isGreaterThan(0))
const Token = Schema.Struct({
  access_token: Schema.NonEmptyString,
  refresh_token: Schema.NonEmptyString,
  expires_in: PositiveSeconds,
})
const OAuthError = Schema.Struct({ error: Schema.String })
const decodeMetadata = Schema.decodeUnknownOption(Schema.Struct({ teamName: Schema.String }))
const Introspection = Schema.Struct({
  team: Schema.optional(
    Schema.Struct({
      id: Schema.NonEmptyString,
      slug: Schema.NonEmptyString,
      // Present only when the token can read the team.
      name: Schema.optional(Schema.String),
    }),
  ),
})

export const VercelPlugin = define({
  id: "opencode.provider.vercel",
  effect: Effect.fn(function* (ctx) {
    if (!(yield* Flag.enabled("vercel_signin"))) return
    const http = yield* HttpClient.HttpClient
    yield* ctx.integration.transform((editor) => {
      editor.method.update({
        integrationID,
        method: { id: methodID, type: "oauth", label: "Sign in with Vercel" },
        authorize: () => authorize(http),
        label: (value) => Option.getOrUndefined(decodeMetadata(value.metadata))?.teamName,
        refresh: (value) =>
          token(http, { client_id: clientID, grant_type: "refresh_token", refresh_token: value.refresh }).pipe(
            Effect.flatMap((token) => credential(token, value.metadata)),
          ),
        revoke: (value) => revoke(http, value.refresh),
      })
      editor.method.update({ integrationID, method: { type: "key", label: "Use an existing API key" } })
    })

    // AI Gateway bills the team in this header. The model resolver does not pass credential metadata to packages.
    const login = yield* credentialSettings(ctx, integrationID, (value) =>
      value.type === "oauth" && value.methodID === methodID ? metadataSettings(value.metadata, ["teamID"]) : {},
    )
    yield* ctx.provider.transform((editor) => {
      const team = login.settings.teamID
      if (typeof team !== "string" || !editor.get(providerID)) return
      editor.update(providerID, (provider) => {
        provider.headers = { ...provider.headers, [teamHeader]: team }
      })
    })
  }),
} satisfies PluginInternal.InternalPlugin)

function authorize(http: HttpClient.HttpClient) {
  return Effect.gen(function* () {
    // The app registers http://127.0.0.1/oauth/callback without a port. Vercel matches loopback redirects on
    // everything but the port (RFC 8252 section 7.3), so the flow listens on an ephemeral port.
    const flow = yield* OauthLoopback.codeFlow({
      provider: "Vercel",
      path: "/oauth/callback",
      // A stray request (a stale tab, a prefetch) must not end the sign-in, so only a matching state settles it.
      ignoreStateMismatch: true,
    })
    return {
      mode: "auto" as const,
      url: `${authorizeURL}?${new URLSearchParams({
        response_type: "code",
        client_id: clientID,
        redirect_uri: flow.redirect,
        // AI Gateway → Use is configured on the app; offline_access requests refresh tokens.
        scope: "openid offline_access",
        code_challenge: flow.challenge,
        code_challenge_method: "S256",
        state: flow.state,
        // The consent page has the user choose exactly one team. The issued token is scoped to that team, and
        // introspection returns it. Vercel skips that page for returning users unless consent is requested.
        teamSelection: "single-team",
        prompt: "consent",
      })}`,
      instructions: "Sign in to Vercel in your browser and choose the team billed for AI Gateway usage.",
      callback: flow.callback((received) =>
        Effect.gen(function* () {
          const issued = yield* token(http, {
            client_id: clientID,
            grant_type: "authorization_code",
            code: received.code,
            redirect_uri: flow.redirect,
            code_verifier: flow.verifier,
          })
          const introspection = yield* post(http, introspectURL, { token: issued.access_token })
          if (!ok(introspection)) return yield* failure(introspection)
          const team = (yield* decode(introspection, Introspection)).team
          if (!team) {
            yield* revoke(http, issued.refresh_token)
            return yield* Effect.fail(
              new Error("Vercel did not scope this sign-in to a team. Sign in with Vercel again and choose a team."),
            )
          }
          return yield* credential(issued, { teamID: team.id, teamName: team.name ?? team.slug })
        }),
      ),
      submit: flow.submit,
    }
  })
}

// Exchanges an authorization code or a refresh token.
function token(http: HttpClient.HttpClient, params: Record<string, string>) {
  return Effect.gen(function* () {
    const response = yield* post(http, tokenURL, params)
    if (ok(response)) return yield* decode(response, Token)
    // Only the error code is read: an error body that isn't OAuth JSON still fails with the status below.
    const error = yield* HttpClientResponse.schemaBodyJson(OAuthError)(response).pipe(Effect.option)
    // invalid_grant on refresh means the session ended; on a code exchange it is an ordinary sign-in failure.
    if (params.grant_type === "refresh_token" && Option.getOrUndefined(error)?.error === "invalid_grant")
      return yield* Effect.fail(new Error("Vercel sign-in expired or was revoked. Sign in with Vercel again."))
    return yield* failure(response)
  })
}

// Revoking the refresh token also deactivates its access token. A public client: Vercel takes the client ID
// without a secret.
function revoke(http: HttpClient.HttpClient, refresh: string) {
  return post(http, revokeURL, { client_id: clientID, token: refresh }).pipe(
    Effect.flatMap((response) => (ok(response) ? Effect.void : failure(response))),
    // Sign-out waits on this, so give up quickly; an unrevoked token just expires unused.
    Effect.timeout("5 seconds"),
  )
}

function credential(token: typeof Token.Type, metadata: Credential.OAuth["metadata"]) {
  return Clock.currentTimeMillis.pipe(
    Effect.map((now) =>
      Credential.OAuth.make({
        type: "oauth",
        methodID,
        access: token.access_token,
        refresh: token.refresh_token,
        expires: now + token.expires_in * 1000,
        metadata,
      }),
    ),
  )
}

function post(http: HttpClient.HttpClient, url: string, params: Record<string, string>) {
  return http.execute(HttpClientRequest.post(url).pipe(HttpClientRequest.bodyUrlParams(params))).pipe(
    Effect.timeout("15 seconds"),
    Effect.mapError((cause) => new Error("Could not reach Vercel. Check your connection and retry.", { cause })),
  )
}

function ok(response: HttpClientResponse.HttpClientResponse) {
  return response.status >= 200 && response.status < 300
}

function failure(response: HttpClientResponse.HttpClientResponse) {
  if (response.status === 429 || response.status >= 500)
    return Effect.fail(new Error(`Vercel is unavailable (${response.status}). Try again in a moment.`))
  return Effect.fail(new Error(`Vercel sign-in failed (${response.status}). Sign in with Vercel again.`))
}

function decode<S extends Schema.Decoder<unknown>>(response: HttpClientResponse.HttpClientResponse, schema: S) {
  return HttpClientResponse.schemaBodyJson(schema)(response).pipe(
    // Schema errors include the rejected input, which can contain access or refresh tokens.
    Effect.mapError(() => new Error("Vercel returned an invalid OAuth response. Try again in a moment.")),
  )
}
