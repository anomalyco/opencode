import { Effect } from "effect"
import { Api } from "../api.js"
import type { CompactionOperations } from "../route/client.js"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { BedrockConverse } from "../protocols/bedrock-converse.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenResponses } from "../protocols/open-responses.js"
import { BedrockAuth, type Credentials } from "../protocols/utils/bedrock-auth.js"
import { claudeVersion } from "../protocols/utils/claude-model.js"
import { readNow } from "../api-internal.js"
import { Provider } from "../provider.js"
import { Endpoint } from "../route/endpoint.js"
import {
  ProviderConfigurationError,
  ProviderID,
  mergeRequestOptions,
  type NativeOptions,
  type RequestOptions,
} from "../schema/index.js"
import { statelessResponses } from "./open-responses-options.js"
import { openAIDefaultOptions, type OpenAINativeOptionsInput } from "./openai-options.js"

export type { Credentials as BedrockCredentials } from "../protocols/utils/bedrock-auth.js"
export type OpenAIOptionsInput = OpenAINativeOptionsInput
export type MessagesOptionsInput = AnthropicMessages.NativeOptionsInput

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

export type Settings = Provider.Settings<BedrockConverse.OptionsInput> & {
  /** Bedrock API key. Falls back to `AWS_BEARER_TOKEN_BEDROCK`; bearer auth takes precedence over SigV4. */
  readonly apiKey?: string
  /** `sigv4` ignores `apiKey` fallbacks from the environment; `bearer` requires a token. */
  readonly auth?: "bearer" | "sigv4"
  /**
   * Replaces the selected API's computed URL. A bare Runtime origin appends `/openai/v1` for Chat and Responses,
   * and `/anthropic/v1` for Messages; a URL with a path supplies its own prefix. Mantle serves each model under
   * one path prefix and rejects it on the others. Responses and Chat default to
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

/**
 * Amazon Bedrock: Converse on `bedrock-runtime`, and Responses, Chat Completions and Anthropic Messages on Bedrock
 * Mantle. The region is read when the provider is made, and both the URL and SigV4 signing use it;
 * `AWS_BEARER_TOKEN_BEDROCK` is read when a request is sent.
 */
export const amazonBedrock = (input: Settings = {}) => {
  const { apiKey, auth, baseURL, credentials, profile, topP, ...settings } = input
  const mode = auth === "bearer" || auth === "sigv4" ? auth : undefined
  const { region, at } = endpoint(input)
  const converse = BedrockAuth.auth({ apiKey, credentials, profile, region }, { mode })
  const mantle = BedrockAuth.auth(
    { apiKey, credentials, profile, region },
    { service: "bedrock-mantle", name: "Bedrock Mantle", mode },
  )
  const sampling: RequestOptions | undefined = topP === undefined ? undefined : { topP }
  const openai = (modelID: string) => mergeRequestOptions(sampling, { native: openAIDefaultOptions(modelID) })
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

/** Chat Completions, Responses and Anthropic Messages on the same `bedrock-runtime` endpoint as Converse. */
export const bedrockRuntime = (input: Settings = {}) => {
  const { apiKey, auth, credentials, profile, topP, ...settings } = input
  const mode = input.auth === "bearer" || input.auth === "sigv4" ? input.auth : undefined
  const { region, at } = endpoint(input, Endpoint.trimBaseUrl)
  const root = at("Amazon Bedrock Runtime", (region) => `https://bedrock-runtime.${region}.amazonaws.com`)
  const runtimeURL = (prefix: "/openai/v1" | "/anthropic/v1") => {
    const normalize = (root: string) => {
      if (prefix === "/anthropic/v1" && /^https?:\/\/[^/?#]+\/anthropic\/?$/.test(root))
        return `${Endpoint.trimBaseUrl(root)}/v1`
      return /^https?:\/\/[^/?#]+\/?$/.test(root) ? `${Endpoint.trimBaseUrl(root)}${prefix}` : root
    }
    const base = (baseURL: Api.Connection["baseURL"]): Api.Connection["baseURL"] => {
      const apply = (baseURL: Api.BaseURL | undefined): Api.BaseURL | undefined =>
        Effect.isEffect(baseURL)
          ? baseURL.pipe(Effect.map(normalize))
          : baseURL === undefined
            ? undefined
            : normalize(baseURL)
      return typeof baseURL === "function"
        ? (modelID: string): Api.BaseURL => {
            const value = Api.baseURL(baseURL, modelID)
            if (value === undefined) throw new Error("Bedrock Runtime baseURL function returned undefined")
            return apply(value) as Api.BaseURL
          }
        : apply(baseURL)
    }
    return {
      root: Effect.isEffect(root) ? root.pipe(Effect.map(normalize)) : normalize(root),
      baseURL: base,
    }
  }
  const chat = runtimeURL("/openai/v1")
  const messages = runtimeURL("/anthropic/v1")
  const runtime = BedrockAuth.auth({ apiKey, credentials, profile, region }, { name: "Bedrock Runtime", mode })
  const messagesAuth = BedrockAuth.auth(
    { apiKey, credentials, profile, region },
    { name: "Bedrock Runtime", mode, apiKeyHeader: "x-api-key" },
  )
  const sampling: RequestOptions | undefined = topP === undefined ? undefined : { topP }
  const openai = (modelID: string) => mergeRequestOptions(sampling, { native: openAIDefaultOptions(modelID) })
  return Provider.make({
    id: "amazon-bedrock",
    apis: {
      language: [
        BedrockConverse.api.with<BedrockConverse.OptionsInput>({
          baseURL: root,
          auth: runtime,
          metadataKey: "bedrock",
          options: sampling,
        }),
        withRuntimeBaseURL(OpenAIChat.api, chat).with<OpenAINativeOptionsInput>({
          baseURL: chat.root,
          auth: runtime,
          metadataKey: "bedrock-runtime",
          compatibility: { maxTokensField: "max_tokens" },
          options: openai,
        }),
        withRuntimeBaseURL(OpenResponses.api, chat).with<OpenAINativeOptionsInput>({
          baseURL: chat.root,
          auth: runtime,
          metadataKey: "bedrock-runtime",
          options: (modelID) => mergeRequestOptions(statelessResponses, openai(modelID)),
        }),
        withRuntimeBaseURL(AnthropicMessages.api, messages).with<AnthropicMessages.NativeOptionsInput>({
          baseURL: messages.root,
          auth: messagesAuth,
          metadataKey: "bedrock-runtime",
          options: sampling,
        }),
      ],
    },
  })(settings)
}

const withRuntimeBaseURL = <
  Name extends string,
  Compact extends CompactionOperations | undefined,
  Body,
  Options extends NativeOptions,
>(
  api: Api.Http<Name, Compact, Body, Options>,
  route: {
    readonly baseURL: (baseURL: Api.Connection["baseURL"]) => Api.Connection["baseURL"]
  },
): Api.Http<Name, Compact, Body, Options> => ({
  ...api,
  with: <Next extends NativeOptions = Options>(settings: Api.LanguagePatch) =>
    withRuntimeBaseURL(api.with<Next>({ ...settings, baseURL: route.baseURL(settings.baseURL) }), route),
})

const endpoint = (input: Settings, normalizeBaseURL: (url: string) => string = (url) => url) => {
  const mode = input.auth === "bearer" || input.auth === "sigv4" ? input.auth : undefined
  // One region for the host and the signature, so a request is never signed for another region than it is sent to.
  const configured = BedrockAuth.region({ region: input.region, credentials: input.credentials })
  const region = Effect.isEffect(configured) ? readNow(configured) : configured
  const host = (name: string, url: (region: string) => string) =>
    Effect.gen(function* () {
      const fail = (message: string) =>
        Effect.fail(new ProviderConfigurationError({ provider: ProviderID.make("amazon-bedrock"), message }))
      if (mode === "sigv4" && input.apiKey !== undefined)
        return yield* fail(`${name} SigV4 auth does not accept apiKey`)
      // Only an omitted key needs the environment's token.
      if (
        mode === "bearer" &&
        input.apiKey === undefined &&
        (yield* BedrockAuth.bearerToken({}, mode).pipe(Effect.orDie)) === undefined
      )
        return yield* fail(`${name} bearer auth requires apiKey`)
      if (input.baseURL !== undefined && input.baseURL !== null) return normalizeBaseURL(input.baseURL)
      return url(region)
    })
  // Settings that need no check keep a plain URL.
  const at = (name: string, url: (region: string) => string) =>
    mode === undefined ? normalizeBaseURL(input.baseURL ?? url(region)) : host(name, url)
  return { region, at }
}

export type RuntimeConverseSettings = Provider.SettingsOf<typeof bedrockRuntime, "converse">
export type RuntimeSettings = Provider.SettingsOf<typeof bedrockRuntime, "chat-completions">
export type RuntimeResponsesSettings = Provider.SettingsOf<typeof bedrockRuntime, "responses">
export type RuntimeMessagesSettings = Provider.SettingsOf<typeof bedrockRuntime, "messages">
export type MantleSettings = Provider.SettingsOf<typeof amazonBedrock, "responses">
export type MantleMessagesSettings = Provider.SettingsOf<typeof amazonBedrock, "messages">

export const model = Provider.entrypoint(amazonBedrock)
export const converseModel = Provider.entrypoint(bedrockRuntime, { api: "converse" })
export const chatModel = Provider.entrypoint(bedrockRuntime, { api: "chat-completions" })
export const responsesModel = Provider.entrypoint(bedrockRuntime, { api: "responses" })
export const messagesModel = Provider.entrypoint(bedrockRuntime, { api: "messages" })

export * as AmazonBedrock from "./amazon-bedrock.js"
