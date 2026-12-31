import { Config, Effect, Option } from "effect"
import { Headers } from "effect/http"
import { Auth, type AuthInput } from "../../route/auth.js"
import { AIError } from "../../schema/index.js"
import type { ApiKeyInput } from "../../secret.js"
import { ProviderShared } from "../shared.js"

/**
 * AWS credentials for SigV4 signing. Bedrock also supports Bearer API key auth,
 * which provider facades configure as route auth instead of SigV4.
 */
export interface Credentials {
  readonly region: string
  readonly accessKeyId: string
  readonly secretAccessKey: string
  readonly sessionToken?: string
}

/** Static credentials or an effect resolved before every request. */
export type CredentialSource = Credentials | Effect.Effect<Credentials, AIError>

export interface DefaultChainOptions {
  readonly region: string
  /** Shared config profile passed to the AWS default chain. */
  readonly profile?: string
}

/**
 * Resolve credentials through the AWS default provider chain: environment
 * variables, shared config and SSO caches, web identity tokens, process
 * credentials, and container or instance metadata. A fresh chain runs on every
 * request so credentials rotated on disk without an expiration (for example
 * shared-config keys rewritten by a corporate SSO tool) are always re-read;
 * the SDK's own memoization would otherwise pin them for the process lifetime.
 */
export const defaultChain = (options: DefaultChainOptions): Effect.Effect<Credentials, AIError> =>
  Effect.tryPromise({
    try: async () => {
      const { fromNodeProviderChain } = await import("@aws-sdk/credential-providers")
      // ignoreCache re-reads shared config and SSO token files, so `aws sso login` takes effect without a restart.
      const identity = await fromNodeProviderChain({ ignoreCache: true, profile: options.profile })()
      return {
        region: options.region,
        accessKeyId: identity.accessKeyId,
        secretAccessKey: identity.secretAccessKey,
        ...(identity.sessionToken === undefined ? {} : { sessionToken: identity.sessionToken }),
      }
    },
    catch: (error) =>
      new AIError({
        reason: new AIError.Authentication({
          message: `AWS default credential chain failed: ${ProviderShared.errorText(error)}`,
          cause: error,
        }),
      }),
  })

const signRequest = (input: {
  readonly url: string
  readonly body: string
  readonly headers: Headers.Headers
  readonly credentials: Credentials
  readonly service: string
  readonly name: string
}) =>
  Effect.tryPromise({
    try: async () => {
      const { AwsV4Signer } = await import("aws4fetch")
      const signed = await new AwsV4Signer({
        url: input.url,
        method: "POST",
        headers: Object.entries(input.headers),
        body: input.body,
        region: input.credentials.region,
        accessKeyId: input.credentials.accessKeyId,
        secretAccessKey: input.credentials.secretAccessKey,
        sessionToken: input.credentials.sessionToken,
        service: input.service,
      }).sign()
      return Object.fromEntries(signed.headers.entries())
    },
    catch: (error) =>
      ProviderShared.invalidRequest(
        `${input.name} SigV4 signing failed: ${error instanceof Error ? error.message : String(error)}`,
      ),
  })

/** Sign the exact JSON bytes with SigV4 using credentials configured on the route. */
export const sigV4 = (
  source: CredentialSource | undefined,
  options: { readonly service?: string; readonly name?: string } = {},
) =>
  Auth.custom((input: AuthInput) => {
    return Effect.gen(function* () {
      if (!source) {
        return yield* ProviderShared.invalidRequest(
          `${options.name ?? "Bedrock Converse"} requires either route bearer auth or AWS credentials configured on the route`,
        )
      }
      const credentials = Effect.isEffect(source) ? yield* source : source
      // Validate before aws4fetch calls `Headers.set`; `accessKeyId` sits inside `Authorization`, so wrap it to catch
      // leading/trailing newlines that `Headers` would otherwise trim.
      yield* Auth.validateHeaders([
        ["authorization", `Credential=${credentials.accessKeyId}/`],
        ...(credentials.sessionToken === undefined
          ? []
          : ([["x-amz-security-token", credentials.sessionToken]] as const)),
      ])
      const headersForSigning = Headers.has(input.headers, "content-type")
        ? input.headers
        : Headers.set(input.headers, "content-type", "application/json")
      const signed = yield* signRequest({
        url: input.url,
        body: input.body,
        headers: headersForSigning,
        credentials,
        service: options.service ?? "bedrock",
        name: options.name ?? "Bedrock Converse",
      })
      return Headers.setAll(headersForSigning, signed)
    })
  })

const env = (name: string) => Config.option(Config.String(name)).pipe(Effect.map(Option.getOrUndefined))

/** The region from settings, else `credentials.region`, `AWS_REGION`, `AWS_DEFAULT_REGION`, then `us-east-1`. */
export const region = (input: {
  readonly region?: string
  readonly credentials?: { readonly region: string }
}): string | Effect.Effect<string, Config.ConfigError> => {
  const configured = input.region ?? input.credentials?.region
  if (configured !== undefined) return configured
  return Effect.gen(function* () {
    return (yield* env("AWS_REGION")) ?? (yield* env("AWS_DEFAULT_REGION")) ?? "us-east-1"
  })
}

/** The bearer token: the configured key, else `AWS_BEARER_TOKEN_BEDROCK`. `sigv4` mode ignores both. */
export const bearerToken = (
  input: { readonly apiKey?: ApiKeyInput },
  mode: "bearer" | "sigv4" | undefined,
): Effect.Effect<ApiKeyInput | undefined, Config.ConfigError> => {
  if (mode === "sigv4") return Effect.succeed(undefined)
  // A null key from JSON config falls back like an omitted one.
  if (input.apiKey !== undefined && input.apiKey !== null) return Effect.succeed(input.apiKey)
  return env("AWS_BEARER_TOKEN_BEDROCK")
}

export interface ResolveAuthInput {
  readonly apiKey?: ApiKeyInput
  readonly credentials?: Credentials
  readonly profile?: string
  readonly region?: string
}

export interface ResolveAuthOptions {
  readonly service?: string
  readonly name?: string
  /** `sigv4` ignores an ambient `AWS_BEARER_TOKEN_BEDROCK`; `bearer` is validated by the caller. */
  readonly mode?: "bearer" | "sigv4"
}

/**
 * Bearer wins over SigV4 and explicit static credentials win over the default chain, matching the AWS SDK's own
 * precedence for `AWS_BEARER_TOKEN_BEDROCK`. The region is applied to the SigV4 scope so it always matches the
 * endpoint host. The environment is read when a request is sent.
 */
export const auth = (input: ResolveAuthInput, options: ResolveAuthOptions = {}) =>
  Auth.custom((request) =>
    Effect.gen(function* () {
      const token = yield* bearerToken(input, options.mode)
      if (token !== undefined) return yield* Auth.toEffect(Auth.bearer(token))(request)
      const scope = region(input)
      const resolved = Effect.isEffect(scope) ? yield* scope : scope
      const source =
        input.credentials !== undefined
          ? { ...input.credentials, region: resolved }
          : defaultChain({ region: resolved, profile: input.profile })
      return yield* Auth.toEffect(sigV4(source, options))(request)
    }).pipe(
      Effect.mapError((error) =>
        error instanceof AIError
          ? error
          : new AIError({
              reason: new AIError.Authentication({
                message: `Failed to resolve auth config: ${error.message}`,
                cause: error,
              }),
            }),
      ),
    ),
  )

export * as BedrockAuth from "./bedrock-auth.js"
