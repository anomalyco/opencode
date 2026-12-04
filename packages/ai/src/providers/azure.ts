import { Effect } from "effect"
import { Api } from "../api.js"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { OpenAIResponses } from "../protocols/openai-responses.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { Auth } from "../route/auth.js"
import { Endpoint } from "../route/endpoint.js"
import { mergeRequestOptions, ProviderConfigurationError, ProviderID } from "../schema/index.js"
import { statelessResponses } from "./open-responses-options.js"
import { openAIDefaultOptions, type OpenAIProviderOptionsInput } from "./openai-options.js"

const RESPONSES_WEBSOCKET_ROTATE_AFTER_MS = 55 * 60 * 1000

// Azure needs the customer's resource URL; supply either `resourceName`
// (helper builds the URL) or `baseURL` directly.
type AzureURL = AtLeastOne<{ readonly resourceName: string; readonly baseURL: string }>

type AtLeastOne<T> = { [K in keyof T]: Required<Pick<T, K>> & Partial<Omit<T, K>> }[keyof T]

export type Settings<Options = OpenAIProviderOptionsInput> = ProviderPackage.Settings &
  Options &
  AzureURL & {
    readonly apiKey?: string | false
    readonly apiVersion?: string
    readonly queryParams?: Readonly<Record<string, string>>
    readonly useDeploymentBasedUrls?: boolean
  }

export type MessagesSettings = Settings<AnthropicMessages.ProviderOptionsInput>

const responses = Api.http({
  name: "responses",
  kind: "language",
  protocol: OpenAIResponses.protocol,
  path: OpenAIResponses.PATH,
  compact: { endpoint: OpenAIResponses.api.compact.endpoint },
  transport: OpenAIResponses.channelTransport({
    id: "azure-openai-responses",
    name: "Azure OpenAI Responses",
    rotateAfterMs: RESPONSES_WEBSOCKET_ROTATE_AFTER_MS,
    enabled: (value) => {
      const url = new URL(value)
      return (
        url.protocol === "https:" &&
        url.hostname.endsWith(".openai.azure.com") &&
        url.pathname.endsWith("/openai/v1/responses") &&
        url.searchParams.get("api-version") === "v1"
      )
    },
    url: (value) => {
      const url = new URL(value)
      url.searchParams.delete("api-version")
      return url.toString()
    },
  }),
})

const options = (modelID: string) => ({ providerOptions: openAIDefaultOptions(modelID) })

/**
 * Azure OpenAI on `resourceName` (or a `baseURL`): Responses, Chat, images and embeddings on the resource's
 * `openai.azure.com` host, and Claude on Foundry's Anthropic Messages under its `services.ai.azure.com` host, which
 * takes the resource key as `x-api-key` and rejects `api-key`.
 */
export const azure = ({
  resourceName,
  apiVersion,
  queryParams,
  useDeploymentBasedUrls,
  baseURL,
  ...settings
}: Partial<Settings<Readonly<Record<string, unknown>>>> = {}) => {
  const invalid = Effect.fail(
    new ProviderConfigurationError({
      provider: ProviderID.make("azure"),
      message: "Azure requires resourceName or baseURL",
    }),
  )
  const root =
    baseURL !== undefined
      ? Endpoint.trimBaseUrl(baseURL)
      : resourceName !== undefined
        ? `https://${resourceName.trim()}.openai.azure.com/openai`
        : undefined
  const query = { "api-version": apiVersion ?? "v1", ...queryParams }
  const proxy =
    baseURL !== undefined && !(URL.canParse(baseURL) && new URL(baseURL).hostname.endsWith(".openai.azure.com"))
  // Deployment-based URLs serve each model under `/deployments/<model>`.
  const openai = useDeploymentBasedUrls
    ? { baseURL: root === undefined ? invalid : (modelID: string) => `${root}/deployments/${modelID}`, query }
    : proxy
      ? { baseURL: root ?? invalid, query: queryParams }
      : { baseURL: root === undefined ? invalid : `${root}/v1`, query }
  const key = (header: string) =>
    Auth.remove("authorization").andThen(
      Auth.fromAuthentication(Provider.apiKey("AZURE_OPENAI_API_KEY", { header }), settings.apiKey),
    )
  return Provider.make({
    id: "azure",
    auth: key("api-key"),
    apis: {
      language: [
        responses.with<OpenAIProviderOptionsInput>({
          ...openai,
          options: (modelID) => mergeRequestOptions(statelessResponses, options(modelID)),
        }),
        OpenAIChat.api.with<OpenAIProviderOptionsInput>({
          ...openai,
          options,
          capabilities: { cache: { affinity: true } },
        }),
        AnthropicMessages.api.with<AnthropicMessages.ProviderOptionsInput>({
          baseURL:
            baseURL !== undefined
              ? Endpoint.trimBaseUrl(baseURL)
              : resourceName !== undefined
                ? `https://${resourceName.trim()}.services.ai.azure.com/anthropic/v1`
                : invalid,
          query: queryParams,
          auth: key("x-api-key"),
          cachePolicy: "none",
        }),
      ],
      image: OpenAIImages.api.with(openai),
      embedding: OpenAIEmbeddings.api.with(openai),
    },
  })(settings)
}

export const model: ProviderPackage.Model<Settings, OpenAIProviderOptionsInput, typeof responses.compact> =
  Provider.entrypoint(azure)

export * as Azure from "./azure.js"
