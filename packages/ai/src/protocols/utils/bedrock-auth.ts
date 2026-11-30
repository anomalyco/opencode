import { AwsV4Signer } from "aws4fetch"
import { Effect } from "effect"
import { Headers } from "effect/http"
import { Auth, type AuthInput } from "../../route/auth.js"
import { AIError, AuthenticationError } from "../../schema/index.js"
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
        reason: new AuthenticationError({
          message: `AWS default credential chain failed: ${ProviderShared.errorText(error)}`,
          cause: error,
        }),
      }),
  })

const signRequest = (input: {
  readonly url: string
  readonly body: string | ArrayBuffer
  readonly headers: Headers.Headers
  readonly credentials: Credentials
  readonly service: string
  readonly name: string
}) =>
  Effect.tryPromise({
    try: async () => {
      const headers = new globalThis.Headers(Object.entries(input.headers))
      if (headers.has("x-amz-content-sha256")) {
        const bytes = typeof input.body === "string" ? new TextEncoder().encode(input.body) : input.body
        const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))
        headers.set("x-amz-content-sha256", Array.from(hash, (byte) => byte.toString(16).padStart(2, "0")).join(""))
      }
      const signed = await new AwsV4Signer({
        url: input.url,
        method: "POST",
        headers,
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

/** Sign the exact payload bytes with SigV4 using credentials configured on the route. */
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
      const headersForSigning = Headers.set(input.headers, "content-type", "application/json")
      const signed = yield* signRequest({
        url: input.url,
        body: input.wireBody ? new Uint8Array(input.wireBody).buffer : input.body,
        headers: headersForSigning,
        credentials,
        service: options.service ?? "bedrock",
        name: options.name ?? "Bedrock Converse",
      })
      return Headers.setAll(headersForSigning, signed)
    })
  })

/** Bedrock route auth defaults to SigV4 and expects credentials from route configuration. */
export const auth = sigV4(undefined)

export const resolveRegion = (input: {
  readonly region?: string
  readonly credentials?: { readonly region: string }
}) =>
  input.region ?? input.credentials?.region ?? process.env.AWS_REGION ?? process.env.AWS_DEFAULT_REGION ?? "us-east-1"

export interface ResolveAuthInput {
  readonly apiKey?: string
  readonly credentials?: Credentials
  readonly profile?: string
}

export interface ResolveAuthOptions {
  readonly service?: string
  readonly name?: string
  /** `sigv4` ignores an ambient `AWS_BEARER_TOKEN_BEDROCK`; `bearer` is validated by the caller. */
  readonly mode?: "bearer" | "sigv4"
}

/**
 * Bearer wins over SigV4 and explicit static credentials win over the default
 * chain, matching the AWS SDK's own precedence for `AWS_BEARER_TOKEN_BEDROCK`.
 * The region is applied to the SigV4 scope so it always matches the endpoint host.
 */
export const resolveAuth = (input: ResolveAuthInput, region: string, options: ResolveAuthOptions = {}) => {
  const apiKey = options.mode === "sigv4" ? undefined : (input.apiKey ?? process.env.AWS_BEARER_TOKEN_BEDROCK)
  if (apiKey !== undefined) return Auth.bearer(apiKey)
  if (input.credentials !== undefined) return sigV4({ ...input.credentials, region }, options)
  return sigV4(defaultChain({ region, profile: input.profile }), options)
}

export * as BedrockAuth from "./bedrock-auth.js"
