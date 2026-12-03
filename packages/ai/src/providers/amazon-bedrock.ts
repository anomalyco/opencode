import { Effect, Schema } from "effect"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { BedrockConverse } from "../protocols/bedrock-converse.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { BedrockAuth, type Credentials } from "../protocols/utils/bedrock-auth.js"
import { claudeVersion } from "../protocols/utils/claude-model.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { ProviderConfigurationError, ProviderID, mergeRequestOptions, type RequestOptions } from "../schema/index.js"
import { statelessResponses } from "./open-responses-options.js"
import { openAIDefaultOptions, type OpenAIProviderOptionsInput } from "./openai-options.js"

export type { Credentials as BedrockCredentials } from "../protocols/utils/bedrock-auth.js"
export type OpenAIOptionsInput = OpenAIProviderOptionsInput
export type MessagesOptionsInput = AnthropicMessages.ProviderOptionsInput

export type Settings<Options = BedrockConverse.OptionsInput> = ProviderPackage.Settings &
  Options & {
    /** Bedrock API key. Falls back to `AWS_BEARER_TOKEN_BEDROCK`; bearer auth takes precedence over SigV4. */
    readonly apiKey?: string
    /** `sigv4` ignores `apiKey` fallbacks from the environment; `bearer` requires a token. */
    readonly auth?: "bearer" | "sigv4"
    /**
     * Replaces the selected API's computed URL: `https://bedrock-runtime.<region>.amazonaws.com` for Converse.
     * Mantle serves each model under one path prefix and rejects it on the others. Responses and Chat default to
     * `https://bedrock-mantle.<region>.api.aws/v1`, which serves open-weight models such as `openai.gpt-oss-120b`.
     * Others, including GPT models such as `openai.gpt-5.4`, need `.../openai/v1`; each AWS model card lists the
     * base URL under Programmatic Access. Messages defaults to `.../anthropic/v1`.
     */
    readonly baseURL?: string
    /** Static SigV4 credentials. When omitted the AWS default credential chain resolves them per request. */
    readonly credentials?: Credentials
    /** Shared config profile for the default credential chain. */
    readonly profile?: string
    /** AWS region. Falls back to `credentials.region`, `AWS_REGION`, `AWS_DEFAULT_REGION`, then `us-east-1`. */
    readonly region?: string
    readonly topP?: number
  }

export type MantleSettings = Settings<OpenAIProviderOptionsInput>
export type MantleMessagesSettings = Settings<AnthropicMessages.ProviderOptionsInput>

const BedrockSettings = Schema.Struct({
  apiKey: Schema.optional(Schema.String),
  auth: Schema.optional(Schema.String),
  baseURL: Schema.optional(Schema.String),
  credentials: Schema.optional(
    Schema.Struct({
      region: Schema.String,
      accessKeyId: Schema.String,
      secretAccessKey: Schema.String,
      sessionToken: Schema.optional(Schema.String),
    }),
  ),
  profile: Schema.optional(Schema.String),
  region: Schema.optional(Schema.String),
  topP: Schema.optional(Schema.Number),
})

const mantleMessages = {
  ...AnthropicMessages.api,
  path: AnthropicMessages.PATH,
  protocol: {
    ...AnthropicMessages.protocol,
    // Mantle rejects mid-conversation `output_config` on Opus 5.0; support starts at 5.1+.
    supportsEffortUpdates: (
      request: Parameters<NonNullable<typeof AnthropicMessages.protocol.supportsEffortUpdates>>[0],
    ) => {
      if (!(AnthropicMessages.protocol.supportsEffortUpdates?.(request) ?? false)) return false
      if (request.model.capabilities?.reasoning?.updates !== undefined) return true
      const version = claudeVersion(request.model.id)
      return version !== undefined && (version.major > 5 || (version.major === 5 && version.minor >= 1))
    },
  },
}

/**
 * Amazon Bedrock: Converse on `bedrock-runtime`, and Responses, Chat Completions and Anthropic Messages on Bedrock
 * Mantle. The region and `AWS_BEARER_TOKEN_BEDROCK` are read when a request is sent.
 */
export const amazonBedrock = (input: Partial<Settings<Readonly<Record<string, unknown>>>> = {}) => {
  const { apiKey, auth, baseURL, credentials, profile, region, topP, ...settings } = input
  const decoded = Schema.decodeUnknownExit(BedrockSettings)({
    apiKey,
    auth,
    baseURL,
    credentials,
    profile,
    region,
    topP,
  })
  const mode = auth === "bearer" || auth === "sigv4" ? auth : undefined
  const host = (name: string, url: (region: string) => string) =>
    Effect.gen(function* () {
      const fail = (message: string) =>
        Effect.fail(new ProviderConfigurationError({ provider: ProviderID.make("amazon-bedrock"), message }))
      if (decoded._tag === "Failure") return yield* fail(`Invalid ${name} settings: ${String(decoded.cause)}`)
      if (mode === "sigv4" && apiKey !== undefined) return yield* fail(`${name} SigV4 auth does not accept apiKey`)
      if (mode === "bearer" && (yield* BedrockAuth.bearerToken({ apiKey }, mode).pipe(Effect.orDie)) === undefined)
        return yield* fail(`${name} bearer auth requires apiKey`)
      if (baseURL !== undefined) return baseURL
      const scope = BedrockAuth.region({ region, credentials })
      return url(typeof scope === "string" ? scope : yield* scope.pipe(Effect.orDie))
    })
  // Settings that need no check and name their region keep a plain URL.
  const plain = decoded._tag === "Success" && mode === undefined && (region ?? credentials?.region) !== undefined
  const at = (name: string, url: (region: string) => string) =>
    plain ? (baseURL ?? url(region ?? credentials!.region)) : host(name, url)
  const converse = BedrockAuth.auth({ apiKey, credentials, profile, region }, { mode })
  const mantle = BedrockAuth.auth(
    { apiKey, credentials, profile, region },
    { service: "bedrock-mantle", name: "Bedrock Mantle", mode },
  )
  const sampling: RequestOptions | undefined = topP === undefined ? undefined : { topP }
  const openai = (modelID: string) => mergeRequestOptions(sampling, { providerOptions: openAIDefaultOptions(modelID) })
  const mantleURL = (path: string) =>
    at("Amazon Bedrock Mantle", (region) => `https://bedrock-mantle.${region}.api.aws${path}`)
  return Provider.make({
    id: "amazon-bedrock",
    apis: {
      language: [
        BedrockConverse.api.with<BedrockConverse.OptionsInput>({
          baseURL: at("Amazon Bedrock", (region) => `https://bedrock-runtime.${region}.amazonaws.com`),
          auth: converse,
          metadataKey: "bedrock",
          options: sampling,
        }),
        OpenResponses.api.with<OpenAIProviderOptionsInput>({
          baseURL: mantleURL("/v1"),
          auth: mantle,
          metadataKey: "mantle",
          options: (modelID) => mergeRequestOptions(statelessResponses, openai(modelID)),
        }),
        OpenAIChat.api.with<OpenAIProviderOptionsInput>({
          baseURL: mantleURL("/v1"),
          auth: mantle,
          metadataKey: "mantle",
          options: openai,
        }),
        mantleMessages.with<AnthropicMessages.ProviderOptionsInput>({
          baseURL: mantleURL("/anthropic/v1"),
          auth: mantle,
          metadataKey: "mantle",
          options: sampling,
        }),
      ],
    },
  })(settings)
}

export const model: ProviderPackage.Model<Settings, BedrockConverse.OptionsInput> = Provider.entrypoint(amazonBedrock)

export * as AmazonBedrock from "./amazon-bedrock.js"
