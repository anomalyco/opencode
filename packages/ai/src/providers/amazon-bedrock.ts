import { Effect } from "effect"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { BedrockConverse } from "../protocols/bedrock-converse.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { BedrockAuth, type Credentials } from "../protocols/utils/bedrock-auth.js"
import { claudeVersion } from "../protocols/utils/claude-model.js"
import { readNow } from "../api-internal.js"
import { Provider } from "../provider.js"
import { Auth } from "../route/auth.js"
import type { ApiKeyInput } from "../secret.js"
import { ProviderID, mergeRequestOptions, type RequestOptions, AIError } from "../schema/index.js"
import catalog from "./catalog/amazon-bedrock.json" with { type: "json" }
import { statelessResponses } from "./open-responses-options.js"
import { openAIDefaultOptions, type OpenAINativeOptionsInput } from "./openai-options.js"

export type { Credentials as BedrockCredentials } from "../protocols/utils/bedrock-auth.js"
export type OpenAIOptionsInput = OpenAINativeOptionsInput
export type MessagesOptionsInput = AnthropicMessages.NativeOptionsInput

const mantleMessages = {
  ...AnthropicMessages.api,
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
 * Mantle. The region is read when the provider is made, and both the URL and SigV4 signing use it;
 * `AWS_BEARER_TOKEN_BEDROCK` is read when a request is sent.
 */
export const amazonBedrock = (
  input: Provider.Settings<BedrockConverse.OptionsInput> & {
    /**
     * Bedrock API key. Falls back to `AWS_BEARER_TOKEN_BEDROCK`; bearer auth takes precedence over SigV4. `false`
     * sends no credential, leaving `authorization` to the caller's headers (for example a gateway's bearer token).
     */
    readonly apiKey?: ApiKeyInput | false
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
  } = {},
) => {
  const { apiKey: rawApiKey, auth, baseURL, credentials, profile, region: _, topP, ...settings } = input
  const keyless = rawApiKey === false
  const apiKey = keyless ? undefined : (rawApiKey ?? undefined)
  const mode = auth === "bearer" || auth === "sigv4" ? auth : undefined
  // One region for the host and the signature, so a request is never signed for another region than it is sent to.
  const configured = BedrockAuth.region({ region: input.region, credentials })
  const region = Effect.isEffect(configured) ? readNow(configured) : configured
  const host = (name: string, url: (region: string) => string) =>
    Effect.gen(function* () {
      const fail = (message: string) =>
        Effect.fail(
          new AIError({
            reason: new AIError.ProviderConfiguration({ provider: ProviderID.make("amazon-bedrock"), message }),
          }),
        )
      if (keyless) return yield* fail(`${name} auth cannot be combined with apiKey: false`)
      if (mode === "sigv4" && apiKey !== undefined) return yield* fail(`${name} SigV4 auth does not accept apiKey`)
      // Only an omitted key needs the environment's token.
      if (
        mode === "bearer" &&
        apiKey === undefined &&
        (yield* BedrockAuth.bearerToken({}, mode).pipe(Effect.catch((error) => fail(error.message)))) === undefined
      )
        return yield* fail(`${name} bearer auth requires apiKey`)
      if (baseURL !== undefined && baseURL !== null) return baseURL
      return url(region)
    })
  // Settings that need no check keep a plain URL.
  const at = (name: string, url: (region: string) => string) =>
    mode === undefined ? (baseURL ?? url(region)) : host(name, url)
  const converse = keyless ? Auth.none : BedrockAuth.auth({ apiKey, credentials, profile, region }, { mode })
  const mantle = keyless
    ? Auth.none
    : BedrockAuth.auth(
        { apiKey, credentials, profile, region },
        { service: "bedrock-mantle", name: "Bedrock Mantle", mode },
      )
  const sampling: RequestOptions | undefined = topP === undefined ? undefined : { topP }
  const openai = (modelID: string) => mergeRequestOptions(sampling, { native: openAIDefaultOptions(modelID) })
  const mantleURL = (path: string) =>
    at("Amazon Bedrock Mantle", (region) => `https://bedrock-mantle.${region}.api.aws${path}`)
  return Provider.make({
    id: "amazon-bedrock",
    catalog,
    apis: {
      language: [
        BedrockConverse.api.with<BedrockConverse.OptionsInput>({
          baseURL: at("Amazon Bedrock", (region) => `https://bedrock-runtime.${region}.amazonaws.com`),
          auth: converse,
          metadataKey: "bedrock",
          options: sampling,
        }),
        OpenResponses.api.with<OpenAINativeOptionsInput>({
          baseURL: mantleURL("/v1"),
          auth: mantle,
          metadataKey: "mantle",
          options: (modelID) => mergeRequestOptions(statelessResponses, openai(modelID)),
        }),
        OpenAIChat.api.with<OpenAINativeOptionsInput>({
          baseURL: mantleURL("/v1"),
          auth: mantle,
          metadataKey: "mantle",
          options: openai,
        }),
        mantleMessages.with<AnthropicMessages.NativeOptionsInput>({
          baseURL: mantleURL("/anthropic/v1"),
          auth: mantle,
          metadataKey: "mantle",
          options: sampling,
        }),
      ],
    },
  })(settings)
}

export type Settings = Provider.SettingsOf<typeof amazonBedrock>
export type MantleSettings = Provider.SettingsOf<typeof amazonBedrock, "responses">
export type MantleMessagesSettings = Provider.SettingsOf<typeof amazonBedrock, "messages">

export const model = Provider.entrypoint(amazonBedrock)

export * as AmazonBedrock from "./amazon-bedrock.js"
