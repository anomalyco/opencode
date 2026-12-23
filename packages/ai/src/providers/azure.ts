import { configurationError } from "../provider-error.js"
import { Effect } from "effect"
import { Api } from "../api.js"
import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIDecisions } from "../protocols/openai-decisions.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { OpenAIResponses } from "../protocols/openai-responses.js"
import { Provider } from "../provider.js"
import { Auth } from "../route/auth.js"
import { Endpoint } from "../route/endpoint.js"
import { mergeRequestOptions } from "../schema/index.js"
import { statelessResponses } from "./open-responses-options.js"
import type { OpenAIDecisionOptions } from "./openai.js"
import { openAIDefaultOptions, type OpenAINativeOptionsInput } from "./openai-options.js"

const RESPONSES_WEBSOCKET_ROTATE_AFTER_MS = 55 * 60 * 1000

type AtLeastOne<T> = { [K in keyof T]: Required<Pick<T, K>> & Partial<Omit<T, K>> }[keyof T]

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
    // Azure's Responses WebSocket `previous_response_id` with `store: false` freezes the prompt cache prefix
    // before the first reasoning item, re-writing subsequent history on every step. Sending full input over the
    // reused WebSocket keeps persistent connection reuse while preserving prompt cache chaining.
    continuation: (request) => (request.store === false ? undefined : request),
  }),
})

const options = (modelID: string) => ({ native: openAIDefaultOptions(modelID) })

/**
 * Azure OpenAI on `resourceName` (or a `baseURL`): Responses, Chat, decisions, images and embeddings on the resource's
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
}: Provider.Settings<OpenAINativeOptionsInput> &
  // The customer's resource URL: `resourceName` builds it, or `baseURL` gives it.
  AtLeastOne<{ readonly resourceName: string; readonly baseURL: string }> & {
    readonly apiVersion?: string
    readonly queryParams?: Readonly<Record<string, string>>
    readonly useDeploymentBasedUrls?: boolean
  }) => {
  const invalid = Effect.fail(configurationError("azure", "Azure requires resourceName or baseURL"))
  const root =
    baseURL !== undefined
      ? Endpoint.trimBaseUrl(baseURL)
      : resourceName !== undefined
        ? `https://${resourceName.trim()}.openai.azure.com/openai`
        : undefined
  const query = { "api-version": apiVersion ?? "v1", ...queryParams }
  const proxy =
    baseURL !== undefined && !(URL.canParse(baseURL) && new URL(baseURL).hostname.endsWith(".openai.azure.com"))
  const key = (header: string) => {
    const format = Provider.apiKey("AZURE_OPENAI_API_KEY", { header })
    const send = (credential: Auth.Credential) =>
      Auth.remove("authorization").andThen(Auth.fromApiKey(format, credential))
    // Without a key, the caller's `authorization` header, such as a Microsoft Entra ID token, is the credential.
    if (settings.apiKey === false) return Auth.withKey(Auth.none, send)
    return Auth.remove("authorization").andThen(Auth.fromAuthentication(format, settings.apiKey))
  }
  // Deployment-based URLs serve each model under `/deployments/<model>`.
  const openai = {
    ...(useDeploymentBasedUrls
      ? { baseURL: root === undefined ? invalid : (modelID: string) => `${root}/deployments/${modelID}`, query }
      : proxy
        ? { baseURL: root ?? invalid, query: queryParams }
        : { baseURL: root === undefined ? invalid : `${root}/v1`, query }),
    auth: key("api-key"),
  }
  return Provider.make({
    id: "azure",
    apis: {
      language: [
        responses.with<OpenAINativeOptionsInput>({
          ...openai,
          options: (modelID) => mergeRequestOptions(statelessResponses, options(modelID)),
        }),
        OpenAIChat.api.with<OpenAINativeOptionsInput>({
          ...openai,
          options,
          capabilities: { cache: { affinity: true } },
        }),
        AnthropicMessages.api.with<AnthropicMessages.NativeOptionsInput>({
          baseURL:
            baseURL !== undefined
              ? Endpoint.trimBaseUrl(baseURL)
              : resourceName !== undefined
                ? `https://${resourceName.trim()}.services.ai.azure.com/anthropic/v1`
                : invalid,
          query: queryParams,
          auth: key("x-api-key"),
        }),
      ],
      image: OpenAIImages.api.with(openai),
      decision: OpenAIDecisions.api.with<OpenAIDecisionOptions>(openai),
      embedding: OpenAIEmbeddings.api.with(openai),
    },
  })(settings)
}

export type Settings = Provider.SettingsOf<typeof azure>
export type MessagesSettings = Provider.SettingsOf<typeof azure, "messages">

export const model = Provider.entrypoint(azure)

export * as Azure from "./azure.js"
