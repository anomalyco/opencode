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
import { Credential } from "./credential.js"
import { KeyedMutex } from "./effect/keyed-mutex.js"
import { Flag } from "./flag.js"
import { Integration } from "./integration.js"

/** The OAuth method every `oidc` identity registers on its integration. */
export const METHOD = Integration.MethodID.make("oidc")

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
    return `Identity "${this.identity}" is not configured. Add it to "identities" in your config.`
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
  /** The identity configured under `id`, or undefined when there is none or the identities flag is off. */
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

/** Sends `token` as the bearer token, replacing any `Authorization` header in `headers`. */
export const bearer = (
  headers: Readonly<Record<string, string>> | undefined,
  token: string,
): Record<string, string> => ({
  ...Object.fromEntries(Object.entries(headers ?? {}).filter(([key]) => key.toLowerCase() !== "authorization")),
  Authorization: `Bearer ${token}`,
})

const layer = Layer.effect(
  Service,
  Effect.gen(function* () {
    const config = yield* Config.Service
    const flags = yield* Flag.Service
    const integrations = yield* Integration.Service
    const credentials = yield* Credential.Service
    const processes = yield* AppProcess.Service
    const fetch = yield* FetchHttpClient.Fetch
    const locks = KeyedMutex.makeUnsafe<string>()
    // A command's last token, kept while its command is unchanged and the token has not expired.
    const cache = new Map<string, { readonly command: string; readonly token: string; readonly expires: number }>()

    const get = Effect.fn("Identity.get")(function* (id: string) {
      if (!(yield* flags.enabled("identities"))) return undefined
      return configured(yield* config.entries())[id]
    })

    const oidc = Effect.fnUntraced(function* (
      id: string,
      identity: ConfigIdentity.Oidc,
    ): Effect.fn.Return<string, SignInRequiredError | TokenError> {
      const signIn = (reason?: string) => new SignInRequiredError({ identity: id, name: identity.name, reason })
      const connection = yield* integrations.connection.active(Integration.ID.make(id))
      const saved = connection?.type === "credential" ? yield* credentials.get(connection.id) : undefined
      if (!saved || saved.value.type !== "oauth") return yield* signIn()
      const due = (current: Credential.OAuth, now: number) => Credential.expiring(current, now, REFRESH_AHEAD)
      const value = due(saved.value, yield* Clock.currentTimeMillis)
        ? yield* Effect.gen(function* () {
            const { IdentityOidc } = yield* Effect.promise(() => import("./identity/oidc.js"))
            return yield* credentials
              .refresh(saved.id, {
                stale: due,
                refresh: (current) =>
                  IdentityOidc.refresh(identity, current).pipe(Effect.provideService(FetchHttpClient.Fetch, fetch)),
              })
              .pipe(
                Effect.catch(
                  (error): Effect.Effect<never, SignInRequiredError | TokenError> =>
                    Predicate.isTagged(error, "IdentityOidc.RefreshRejected")
                      ? Effect.logWarning("identity sign-in expired", { identity: id }).pipe(
                          Effect.andThen(credentials.remove(saved.id)),
                          Effect.andThen(Effect.fail(signIn("The sign-in expired"))),
                        )
                      : Effect.fail(
                          new TokenError({
                            identity: id,
                            name: identity.name,
                            detail: `renewing the token failed: ${error instanceof globalThis.Error ? error.message : String(error)}`,
                          }),
                        ),
                ),
              )
          })
        : saved.value
      if (!value) return yield* signIn()
      if (identity.token !== "id") return value.access
      const idToken = value.metadata?.idToken
      if (typeof idToken === "string" && idToken) return idToken
      return yield* signIn("The identity provider returned no ID token")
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
        .pipe(Effect.mapError((error) => fail(error.message)))
      if (result.exitCode !== 0)
        return yield* fail(
          result.stderr.toString("utf8").trim().slice(0, 500) || `the command exited ${result.exitCode}`,
        )
      const output = parseOutput(result.stdout.toString("utf8"))
      if (!output) return yield* fail("the command printed no token")
      const expires = output.expires ?? now + Duration.toMillis(COMMAND_TTL)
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
        if (!headers || !(yield* flags.enabled("identities"))) return headers && { ...headers }
        const ids = new Set(
          Object.values(headers).flatMap((value) => Array.from(value.matchAll(PLACEHOLDER), (m) => m[1])),
        )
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
  expires_at: Schema.optional(Schema.Union([Schema.Number, Schema.String])),
})
const decodeCommandOutput = Schema.decodeUnknownOption(Schema.fromJsonString(CommandOutput))

// A command prints a bare token, or JSON with `token` and an optional `expires_at` in ISO 8601 or Unix seconds.
function parseOutput(stdout: string) {
  const text = stdout.trim()
  if (!text.startsWith("{")) return text ? { token: text, expires: undefined } : undefined
  const output = Option.getOrUndefined(decodeCommandOutput(text))
  if (!output?.token) return undefined
  const at = output.expires_at
  const expires = typeof at === "number" ? at * 1000 : at === undefined ? undefined : Date.parse(at)
  return { token: output.token, expires: expires === undefined || Number.isNaN(expires) ? undefined : expires }
}

export const node = makeLocationNode({
  service: Service,
  layer,
  deps: [Config.node, Flag.node, Integration.node, Credential.node, AppProcess.node, httpFetch],
})
