export * as Identity from "./identity.js"

import { makeLocationNode } from "@opencode/util/effect/app-node"
import { httpFetch } from "@opencode/util/effect/app-node-platform"
import { AppProcess } from "@opencode/util/process"
import type { Entry } from "@opencode/schema/config"
import { ConfigIdentity } from "@opencode/schema/config/identity"
import { Clock, Context, Duration, Effect, Layer, Option, Predicate, Schema } from "effect"
import { FetchHttpClient } from "effect/http"
import { ChildProcess } from "effect/process"
import { Config } from "./config.js"
import { ConfigIntegration } from "./config/integration.js"
import { Credential } from "./credential.js"
import { KeyedMutex } from "./effect/keyed-mutex.js"
import { Integration } from "./integration.js"

/** The method ID an `oidc` identity's credentials carry; see owns. */
export const METHOD = Integration.MethodID.make("oidc")

/**
 * The integration that holds an identity's credentials. It has a namespace of its own, so an identity named like a
 * provider or MCP integration (`openai`, `litellm`) never reads or replaces that integration's credentials.
 */
export const integrationID = (id: string) => Integration.ID.make(`identity:${id}`)

// Renew this close to expiry, like MCP OAuth, so short-lived tokens (Keycloak's default is 5 minutes) are not
// renewed on every request.
const REFRESH_AHEAD = Duration.seconds(30)
// How long a command's token without `expires_at` is used before the command runs again.
const COMMAND_TTL = Duration.minutes(5)
const COMMAND_TIMEOUT = Duration.seconds(60)
const PLACEHOLDER = /\{identity:([^}]+)\}/g

export class NotFoundError extends Schema.TaggedError<NotFoundError>()("Identity.NotFound", {
  identity: Schema.String,
}) {
  override get message() {
    return `Identity "${this.identity}" isn't defined. Add it to "identities" in your config.`
  }
}

export class SignInRequiredError extends Schema.TaggedError<SignInRequiredError>()("Identity.SignInRequired", {
  identity: Schema.String,
  name: Schema.String,
  reason: Schema.optional(Schema.String),
}) {
  override get message() {
    return `${this.reason ? `${this.reason}. ` : ""}Sign in to ${this.name} in /connect.`
  }
}

export class TokenError extends Schema.TaggedError<TokenError>()("Identity.Token", {
  identity: Schema.String,
  name: Schema.String,
  detail: Schema.String,
}) {
  override get message() {
    return `Could not get a token for ${this.name}: ${this.detail}`
  }
}

export type Error = NotFoundError | SignInRequiredError | TokenError

export interface Interface {
  /** The identity configured under `id`, or undefined when there is none. */
  readonly get: (id: string) => Effect.Effect<ConfigIdentity.Info | undefined>
  /** A current token for one identity, renewed when it is about to expire. */
  readonly token: (id: string) => Effect.Effect<string, Error>
  /** Replaces each `{identity:<id>}` in header values with that identity's current token. */
  readonly headers: (
    headers: Readonly<Record<string, string>> | undefined,
  ) => Effect.Effect<Record<string, string> | undefined, Error>
}

export class Service extends Context.Service<Service, Interface>()("@opencode/Identity") {}

/** Identities from every config document, a later document replacing an earlier one's identity of the same ID. */
export const configured = (entries: readonly Entry[]): Record<string, ConfigIdentity.Info> =>
  Object.assign({}, ...entries.flatMap((entry) => (entry.type === "document" ? [entry.info.identities ?? {}] : [])))

/** The identities header values reference as `{identity:<id>}`. */
export const referenced = (headers: Readonly<Record<string, string>> | undefined) =>
  new Set(Object.values(headers ?? {}).flatMap((value) => Array.from(value.matchAll(PLACEHOLDER), (m) => m[1])))

/** Sends `token` as the bearer token, replacing any `Authorization` header in `headers`. */
export const bearer = (
  headers: Readonly<Record<string, string>> | undefined,
  token: string,
): Record<string, string> => ({
  ...Object.fromEntries(Object.entries(headers ?? {}).filter(([key]) => key.toLowerCase() !== "authorization")),
  Authorization: `Bearer ${token}`,
})

/**
 * What a request to a provider that names `identity` sends: `filled`, its `headers` with each `{identity:<id>}`
 * filled in, and the identity's `token` as the bearer token unless one of those headers already carries it. Chat and
 * gateway discovery both send these, so a gateway lists models with the same credentials chat uses.
 */
export const requestHeaders = (input: {
  readonly identity: string
  readonly token: string
  readonly headers: Readonly<Record<string, string>> | undefined
  readonly filled: Record<string, string> | undefined
}) => (referenced(input.headers).has(input.identity) ? input.filled : bearer(input.filled, input.token))

/**
 * Whether a credential is a sign-in for this identity: made by its OAuth method for the same issuer and client. A
 * credential another definition of the same ID left behind is never sent, nor its refresh token used.
 */
export const owns = (identity: ConfigIdentity.Oidc, credential: Credential.OAuth) =>
  credential.methodID === METHOD &&
  typeof credential.metadata?.issuer === "string" &&
  credential.metadata.issuer.replace(/\/+$/, "") === identity.issuer.replace(/\/+$/, "") &&
  credential.metadata.client_id === identity.client_id

/** Marks a credential whose refresh was refused so /connect asks to sign in again while keeping its refresh token to retry. */
export const invalidated = (credential: Credential.OAuth): Credential.OAuth => ({
  ...credential,
  metadata: { ...credential.metadata, rejected: true },
})

const decodeClaims = Schema.decodeUnknownOption(
  Schema.fromJsonString(
    Schema.Struct({
      exp: Schema.optional(Schema.Number),
      email: Schema.optional(Schema.String),
      preferred_username: Schema.optional(Schema.String),
      name: Schema.optional(Schema.String),
    }),
  ),
)
const claims = (jwt: string) =>
  Option.getOrUndefined(decodeClaims(Buffer.from(jwt.split(".")[1] ?? "", "base64url").toString("utf8")))

/** The `exp` claim of a JWT in milliseconds, or undefined for a token that isn't a JWT or has none. Not verified. */
export const expiry = (jwt: string) => {
  const exp = claims(jwt)?.exp
  return exp === undefined ? undefined : exp * 1000
}

/**
 * The sign-in a provider or MCP server that uses an `oidc` identity offers, as "Sign in with <name>". However many
 * integrations offer it, the credential is stored once for the identity, so they connect and sign out together.
 */
export const signIn = (input: {
  readonly integrationID: Integration.ID
  readonly id: string
  readonly identity: ConfigIdentity.Oidc
  readonly fetch: typeof globalThis.fetch
  /** Whether the integration reports that it needs a sign-in while nobody is signed in to the identity. */
  readonly required?: boolean
}): Integration.OAuthImplementation => {
  const identity = input.identity
  const oidc = Effect.promise(() => import("./identity/oidc.js"))
  return {
    integrationID: input.integrationID,
    method: {
      id: Integration.MethodID.make(`identity:${input.id}`),
      type: "oauth",
      label: `Sign in with ${identity.name}`,
    },
    identity: {
      integrationID: integrationID(input.id),
      name: identity.name,
      ...(input.required ? { required: { status: "needs_auth", message: `Sign in with ${identity.name}` } } : {}),
      // A sign-in that can't be used shows as needing a new one, which replaces it.
      status: (credential) => {
        if (credential.type !== "oauth" || !owns(identity, credential))
          return { status: "needs_auth", message: "The saved sign-in is for a different identity provider" }
        if (credential.metadata?.rejected === true) return { status: "needs_auth", message: "The sign-in expired" }
        if (identity.token === "id" && typeof credential.metadata?.idToken !== "string")
          return { status: "needs_auth", message: "The identity provider returned no ID token" }
        return undefined
      },
    },
    authorize: () =>
      oidc.pipe(
        Effect.flatMap(({ IdentityOidc }) => IdentityOidc.authorize({ id: input.id, identity, methodID: METHOD })),
        Effect.provideService(FetchHttpClient.Fetch, input.fetch),
      ),
    // Refuses a credential issued for another issuer or client under this ID.
    refresh: (credential) =>
      oidc.pipe(
        Effect.flatMap(({ IdentityOidc }) => IdentityOidc.refresh(identity, credential)),
        Effect.provideService(FetchHttpClient.Fetch, input.fetch),
      ),
    label: (credential) => {
      const idToken = credential.metadata?.idToken
      const person = typeof idToken === "string" ? claims(idToken) : undefined
      const who = person?.email ?? person?.preferred_username ?? person?.name
      return who ? `${who} · ${identity.name}` : identity.name
    },
  }
}

/** The providers config names an identity for, with the name config gives each; later documents win. */
export const providers = (entries: readonly Entry[]) =>
  new Map(
    entries.flatMap((entry) =>
      entry.type === "document" && !(entry instanceof ConfigIntegration.Document)
        ? Object.entries(entry.info.providers ?? {}).flatMap(([id, provider]) =>
            provider.identity ? [[id, { identity: provider.identity, name: provider.name }] as const] : [],
          )
        : [],
    ),
  )

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const config = yield* Config.Service
    const credentials = yield* Credential.Service
    const processes = yield* AppProcess.Service
    const fetch = yield* FetchHttpClient.Fetch
    const locks = KeyedMutex.makeUnsafe<string>()
    // A command's last token, kept while its command is unchanged and the token has not expired.
    const cache = new Map<string, { readonly command: string; readonly token: string; readonly expires: number }>()

    const get = Effect.fn("Identity.get")(function* (id: string) {
      return configured(yield* config.entries())[id]
    })

    const oidc = Effect.fnUntraced(function* (
      id: string,
      identity: ConfigIdentity.Oidc,
    ): Effect.fn.Return<string, SignInRequiredError | TokenError> {
      const signIn = (reason?: string) => new SignInRequiredError({ identity: id, name: identity.name, reason })
      const saved = (yield* credentials.list(integrationID(id))).at(-1)
      if (!saved || saved.value.type !== "oauth") return yield* signIn()
      if (!owns(identity, saved.value)) return yield* signIn("The saved sign-in is for a different identity provider")
      // An ID token can expire before the credential does, as one saved while the identity sent the access token does.
      const due = (current: Credential.OAuth, now: number) => {
        const idToken = current.metadata?.idToken
        return (
          Credential.expiring(current, now, REFRESH_AHEAD) ||
          (identity.token === "id" &&
            typeof idToken === "string" &&
            (expiry(idToken) ?? 0) <= now + Duration.toMillis(REFRESH_AHEAD))
        )
      }
      const value = due(saved.value, yield* Clock.currentTimeMillis)
        ? yield* Effect.gen(function* () {
            const { IdentityOidc } = yield* Effect.promise(() => import("./identity/oidc.js"))
            return yield* credentials
              .refresh(saved.id, {
                stale: (current, now) =>
                  owns(identity, current) &&
                  (current.metadata?.rejected !== true || Boolean(current.refresh)) &&
                  due(current, now),
                // Runs under the credential's refresh lock, so a rejected refresh leaves a credential another
                // process renewed meanwhile untouched.
                refresh: (current) =>
                  IdentityOidc.refresh(identity, current).pipe(
                    Effect.catch((error) =>
                      Predicate.isTagged(error, "IdentityOidc.RefreshRejected")
                        ? Effect.logWarning("identity sign-in expired", { identity: id }).pipe(
                            Effect.andThen(
                              current.metadata?.rejected === true
                                ? Effect.fail(signIn("The sign-in expired"))
                                : Effect.succeed(invalidated(current)),
                            ),
                          )
                        : Effect.fail(error),
                    ),
                    Effect.provideService(FetchHttpClient.Fetch, fetch),
                  ),
              })
              .pipe(
                Effect.mapError((error) =>
                  error instanceof SignInRequiredError
                    ? error
                    : Predicate.isTagged(error, "IdentityOidc.RefreshRejected")
                      ? signIn("The sign-in expired")
                      : new TokenError({
                          identity: id,
                          name: identity.name,
                          detail: `renewing the token failed: ${error instanceof globalThis.Error ? error.message : String(error)}`,
                        }),
                ),
              )
          })
        : saved.value
      if (!value || !owns(identity, value)) return yield* signIn()
      if (value.metadata?.rejected === true) return yield* signIn("The sign-in expired")
      if (identity.token !== "id") return value.access
      const idToken = value.metadata?.idToken
      if (typeof idToken !== "string" || !idToken) return yield* signIn("The identity provider returned no ID token")
      if ((expiry(idToken) ?? 0) <= (yield* Clock.currentTimeMillis)) return yield* signIn("The ID token expired")
      return idToken
    })

    const command = Effect.fnUntraced(function* (
      id: string,
      identity: ConfigIdentity.Command,
    ): Effect.fn.Return<string, TokenError> {
      const key = JSON.stringify(identity.command)
      const now = yield* Clock.currentTimeMillis
      const cached = cache.get(id)
      if (cached && cached.command === key && cached.expires > now + Duration.toMillis(REFRESH_AHEAD))
        return cached.token
      const fail = (detail: string) => new TokenError({ identity: id, name: identity.name, detail })
      const [program, ...args] = identity.command
      if (!program) return yield* fail("the command is empty")
      const result = yield* processes
        .run(ChildProcess.make(program, args, { extendEnv: true, stdin: "ignore" }), {
          timeout: COMMAND_TIMEOUT,
          maxOutputBytes: 1024 * 1024,
        })
        .pipe(Effect.mapError(() => fail("the command failed to start or did not finish within 60 seconds")))
      // Its output can hold secrets, so only the status is reported.
      if (result.exitCode !== 0) return yield* fail(`the command exited with status ${result.exitCode}`)
      if (result.stdoutTruncated) return yield* fail("the command printed more than 1 MiB")
      const output = parseOutput(result.stdout.toString("utf8"))
      if (!output) return yield* fail("the command printed no token")
      if (Number.isNaN(output.expires))
        return yield* fail("the command printed an expires_at that is neither ISO 8601 nor Unix seconds")
      const ran = yield* Clock.currentTimeMillis
      if (output.expires !== undefined && output.expires <= ran)
        return yield* fail("the command printed a token that has already expired")
      const expires = output.expires ?? ran + Duration.toMillis(COMMAND_TTL)
      cache.set(id, { command: key, token: output.token, expires })
      return output.token
    })

    const token = Effect.fn("Identity.token")(function* (id: string): Effect.fn.Return<string, Error> {
      const identity = yield* get(id)
      if (!identity) return yield* new NotFoundError({ identity: id })
      if (identity.type === "command") return yield* command(id, identity).pipe(locks.withLock(id))
      return yield* oidc(id, identity)
    })

    return Service.of({
      get,
      token,
      headers: Effect.fn("Identity.headers")(function* (headers): Effect.fn.Return<
        Record<string, string> | undefined,
        Error
      > {
        if (!headers) return headers
        const ids = referenced(headers)
        if (ids.size === 0) return { ...headers }
        const tokens = new Map(
          yield* Effect.forEach(ids, (id) => token(id).pipe(Effect.map((value) => [id, value] as const))),
        )
        return Object.fromEntries(
          Object.entries(headers).map(([key, value]) => [
            key,
            value.replace(PLACEHOLDER, (_, id: string) => tokens.get(id) ?? ""),
          ]),
        )
      }),
    })
  }),
)

const CommandOutput = Schema.Struct({
  token: Schema.String,
  expires_at: Schema.optional(Schema.Unknown),
})
const decodeCommandOutput = Schema.decodeUnknownOption(Schema.fromJsonString(CommandOutput))

// A command prints a bare token, or JSON with `token` and an optional `expires_at` in ISO 8601 or Unix seconds. An
// `expires_at` that is neither comes back as NaN.
function parseOutput(stdout: string) {
  const text = stdout.trim()
  if (!text.startsWith("{")) return text ? { token: text, expires: undefined } : undefined
  const output = Option.getOrUndefined(decodeCommandOutput(text))
  if (!output?.token) return undefined
  const at = output.expires_at
  if (at === undefined) return { token: output.token, expires: undefined }
  if (typeof at === "number") return { token: output.token, expires: Number.isFinite(at) ? at * 1000 : NaN }
  return { token: output.token, expires: typeof at === "string" ? Date.parse(at) : NaN }
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Config.node, Credential.node, AppProcess.node, httpFetch],
})
