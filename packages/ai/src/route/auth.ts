import { Config, Effect, Option } from "effect"
import { Headers } from "effect/http"
import { AIError, type HttpOptions } from "../schema/index.js"
import { Secret, type ApiKeyInput } from "../secret.js"

export class MissingCredentialError extends Error {
  readonly _tag = "MissingCredentialError"

  constructor(
    readonly source: string,
    message = `Missing auth credential: ${source}`,
  ) {
    super(message)
  }
}

export type CredentialError = MissingCredentialError | Config.ConfigError
export type AuthError = CredentialError | AIError

export interface AuthInput {
  readonly request: { readonly http?: HttpOptions }
  readonly method: "POST" | "GET" | "PUT" | "DELETE"
  readonly url: string
  readonly body: string
  readonly headers: Headers.Headers
}

export interface Credential {
  readonly load: Effect.Effect<Secret, CredentialError>
  readonly orElse: (that: Credential) => Credential
  readonly bearer: () => Definition
  readonly header: (name: string) => Definition
  readonly pipe: <A>(f: (self: Credential) => A) => A
}

export interface Definition {
  readonly apply: (input: AuthInput) => Effect.Effect<Headers.Headers, AuthError>
  readonly withKey?: (credential: Credential) => Definition
  readonly andThen: (that: Definition) => Definition
  readonly orElse: (that: Definition) => Definition
  readonly pipe: <A>(f: (self: Definition) => A) => A
}

const credential = (load: Effect.Effect<Secret, CredentialError>): Credential => {
  const self: Credential = {
    load,
    orElse: (that) => credential(load.pipe(Effect.catchTag("MissingCredentialError", () => that.load))),
    bearer: () => fromCredential(self, (secret) => ({ authorization: `Bearer ${secret}` })),
    header: (name) => fromCredential(self, (secret) => ({ [name]: secret })),
    pipe: (f) => f(self),
  }
  return self
}

// Tracks built-in definitions that never read `AuthInput.body` without widening `Definition`.
// Using a WeakSet fails closed: `Auth.custom`, external objects, and spread copies are treated as needing the body.
const bodyless = new WeakSet<Definition>()

const auth = (
  apply: Definition["apply"],
  override?: (credential: Credential) => Definition,
  ignoresBody = false,
): Definition => {
  const self: Definition = {
    apply,
    ...(override === undefined ? {} : { withKey: override }),
    andThen: (that) => {
      const rightKey = that.withKey
      return auth(
        (input) => apply(input).pipe(Effect.flatMap((headers) => that.apply({ ...input, headers }))),
        rightKey !== undefined
          ? (credential) => auth(apply, undefined, ignoresBody).andThen(rightKey(credential))
          : override !== undefined
            ? (credential) => override(credential).andThen(that)
            : undefined,
        ignoresBody && bodyless.has(that),
      )
    },
    orElse: (that) =>
      auth(
        (input) => apply(input).pipe(Effect.catchTag("MissingCredentialError", () => that.apply(input))),
        override ?? that.withKey,
        ignoresBody && bodyless.has(that),
      ),
    pipe: (f) => f(self),
  }
  if (ignoresBody) bodyless.add(self)
  return self
}

/** Whether `definition` may read `AuthInput.body` (for example, `Auth.custom` request signing). */
export const needsBody = (definition: Definition): boolean => !bodyless.has(definition)

const CREDENTIAL_HEADERS = new Set([
  "authorization",
  "proxy-authorization",
  "cookie",
  "x-api-key",
  "api-key",
  "x-goog-api-key",
  "x-amz-security-token",
])

// Validate with the runtime's Fetch `Headers` so we match its exact normalization (such as trimming
// leading/trailing HTTP whitespace) without letting Node's fetch echo a raw credential in a TypeError.
export const validateHeaders = (
  entries: ReadonlyArray<readonly [string, string]>,
  isCredential: (name: string) => boolean = () => true,
): Effect.Effect<void, AIError> =>
  Effect.forEach(
    entries,
    ([name, value]) =>
      Effect.try({
        try: () => new globalThis.Headers([[name, value]]),
        catch: () => {
          const message = `Invalid header value for "${name}"`
          return new AIError({
            reason: isCredential(name)
              ? new AIError.Authentication({ message })
              : new AIError.InvalidRequest({ message }),
          })
        },
      }),
    { discard: true },
  )

export const fromCredential = (source: Credential, render: (secret: string) => Headers.Input) =>
  auth(
    (input) =>
      source.load.pipe(
        Effect.map((secret) => {
          const caller = Headers.fromInput(input.request.http?.headers)
          const rendered = Headers.fromInput(render(Secret.value(secret)))
          const next = Object.fromEntries(Object.entries(rendered).filter(([key]) => !Headers.has(caller, key)))
          return Headers.setAll(input.headers, next)
        }),
      ),
    undefined,
    true,
  )

const secretEffect = (key: ApiKeyInput, source: string) => {
  const secret = typeof key === "string" ? Secret.make(key) : key
  if (Secret.value(secret) === "") return Effect.fail(new MissingCredentialError(source))
  // A key that went through JSON comes back as the "<redacted>" string, not a `Secret`.
  if (Secret.isPlaceholder(secret))
    return Effect.fail(
      new MissingCredentialError(source, 'The API key is the "<redacted>" placeholder a printed key leaves'),
    )
  return Effect.succeed(secret)
}

export const optional = (key: ApiKeyInput | undefined, source = "optional value") =>
  credential(key === undefined ? Effect.fail(new MissingCredentialError(source)) : secretEffect(key, source))

export const config = (name: string) =>
  credential(
    Effect.gen(function* () {
      const value = yield* Config.option(Config.String(name))
      if (Option.isSome(value) && value.value !== "") return Secret.make(value.value)
      return yield* Effect.fail(new MissingCredentialError(name, `${name} is not set`))
    }),
  )

export const effect = (load: Effect.Effect<Secret, CredentialError>) => credential(load)

export const none = auth((input) => Effect.succeed(input.headers), undefined, true)

export const remove = (name: string) =>
  auth((input) => Effect.succeed(Headers.remove(input.headers, name)), undefined, true)

export const custom = (apply: (input: AuthInput) => Effect.Effect<Headers.Headers, AIError>) => auth(apply)

export const withKey = (definition: Definition, override: (credential: Credential) => Definition): Definition =>
  auth(definition.apply, override, bodyless.has(definition))

const credentialInput = (source: ApiKeyInput | Credential) =>
  typeof source === "string" || source instanceof Secret ? optional(source, "value") : source

export function bearer(source: ApiKeyInput | Credential): Definition
export function bearer(source: ApiKeyInput | Credential) {
  return credentialInput(source).bearer()
}

export function header(name: string): (source: ApiKeyInput | Credential) => Definition
export function header(name: string, source: ApiKeyInput | Credential): Definition
export function header(name: string, source?: ApiKeyInput | Credential) {
  if (source === undefined) {
    return (next: ApiKeyInput | Credential) => credentialInput(next).header(name)
  }
  return credentialInput(source).header(name)
}

/**
 * API key authentication as plain data: the key the caller passes, else the first of `env` that is set, sent as
 * `<header>: <prefix><key>`. Read when a request is sent, never when a provider is made. With `authToken`, a bearer
 * `authToken` setting replaces the key; settings may not give both.
 */
export interface ApiKey {
  readonly type: "api-key"
  readonly env: ReadonlyArray<string>
  readonly header: string
  readonly prefix: string
  readonly authToken?: boolean
}

/** `Authorization: Bearer` unless `header` or `prefix` say otherwise; another header gets no prefix by default. */
export const apiKey = (
  env: string | ReadonlyArray<string>,
  options: { readonly header?: string; readonly prefix?: string; readonly authToken?: boolean } = {},
): ApiKey => {
  const header = options.header ?? "authorization"
  return {
    type: "api-key",
    env: typeof env === "string" ? [env] : env,
    header,
    prefix: options.prefix ?? (header.toLowerCase() === "authorization" ? "Bearer " : ""),
    ...(options.authToken === undefined ? {} : { authToken: options.authToken }),
  }
}

/** A provider's authentication: API key data, or a definition for anything else (signing, OAuth, ...). */
export type Authentication = ApiKey | Definition

export const isApiKey = (auth: Authentication): auth is ApiKey => "type" in auth && auth.type === "api-key"

/** Loads an API key: an explicit `key`, else the first set variable in `env`. */
export const apiKeyCredential = (env: ReadonlyArray<string>, key?: ApiKeyInput): Credential =>
  env.reduce((loaded, name) => loaded.orElse(config(name)), optional(key, "apiKey"))

/** Renders a loaded `credential` with `format`'s header and prefix. */
export const fromApiKey = (format: ApiKey, credential: Credential): Definition =>
  fromCredential(credential, (secret) => ({ [format.header]: `${format.prefix}${secret}` }))

/**
 * The definition for `auth` with the caller's key: `false` sends no credential, an explicit key wins over the
 * environment.
 */
export const fromAuthentication = (auth: Authentication | undefined, key?: ApiKeyInput | false): Definition => {
  if (auth === undefined) return none
  if (!isApiKey(auth)) return auth
  const render = (credential: Credential) => fromApiKey(auth, credential)
  if (key === false) return withKey(none, render)
  return withKey(render(apiKeyCredential(auth.env, key)), render)
}

export const toAIError = (error: AuthError): AIError => {
  if (error instanceof AIError) return error
  const message =
    error instanceof MissingCredentialError ? error.message : `Failed to resolve auth config: ${error.message}`
  return new AIError({ reason: new AIError.Authentication({ message, cause: error }) })
}

export const toEffect =
  (input: Definition) =>
  (authInput: AuthInput): Effect.Effect<Headers.Headers, AIError> =>
    validateHeaders(Object.entries(authInput.headers), (name) => CREDENTIAL_HEADERS.has(name)).pipe(
      Effect.andThen(() => input.apply(authInput).pipe(Effect.mapError(toAIError))),
      Effect.tap((headers) =>
        validateHeaders(Object.entries(headers).filter(([name, value]) => authInput.headers[name] !== value)),
      ),
    )

export * as Auth from "./auth.js"
