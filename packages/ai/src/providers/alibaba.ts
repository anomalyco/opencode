import { Effect } from "effect"
import { AlibabaChat } from "../protocols/alibaba-chat.js"
import { AlibabaImages } from "../protocols/alibaba-images.js"
import { AlibabaMessages } from "../protocols/alibaba-messages.js"
import { AlibabaResponses } from "../protocols/alibaba-responses.js"
import { OpenAIEmbeddings } from "../protocols/openai-embeddings.js"
import type { ProviderPackage } from "../provider-package.js"
import { Provider } from "../provider.js"
import { ProviderConfigurationError, ProviderID, ToolDefinition } from "../schema/index.js"

export type Region =
  | "ap-southeast-1"
  | "cn-beijing"
  | "cn-hongkong"
  | "us-east-1"
  | "eu-central-1"
  | "ap-northeast-1"
  | (string & {})
export type ChatOptionsInput = AlibabaChat.OptionsInput
export type MessagesOptionsInput = AlibabaMessages.OptionsInput
export type ResponsesOptionsInput = AlibabaResponses.OptionsInput
export type { AlibabaImageOptions } from "../protocols/alibaba-images.js"

type Location = AtLeastOne<{
  readonly region: Region
  /** Overrides the selected API's complete base URL, including its version prefix. */
  readonly baseURL: string
}> & { readonly workspaceID?: string }

type AtLeastOne<T> = { [K in keyof T]: Required<Pick<T, K>> & Partial<Omit<T, K>> }[keyof T]

export type Settings<Options = ChatOptionsInput> = Location &
  ProviderPackage.Settings &
  Options & {
    readonly apiKey?: string | false
  }

const hosts = new Map<string, string>([
  ["ap-southeast-1", "dashscope-intl.aliyuncs.com"],
  ["cn-beijing", "dashscope.aliyuncs.com"],
  ["cn-hongkong", "cn-hongkong.dashscope.aliyuncs.com"],
  ["us-east-1", "dashscope-us.aliyuncs.com"],
])

/**
 * Alibaba Model Studio in `region`; `workspaceID` selects a dedicated workspace host. `baseURL` replaces every
 * API's complete base URL.
 */
export const alibaba = ({
  region,
  workspaceID,
  baseURL,
  ...settings
}: Partial<Settings<Readonly<Record<string, unknown>>>> = {}) => {
  const host =
    region === undefined
      ? undefined
      : workspaceID === undefined
        ? hosts.get(region)
        : `${workspaceID}.${region}.maas.aliyuncs.com`
  const invalid = (message: string) =>
    Effect.fail(new ProviderConfigurationError({ provider: ProviderID.make("alibaba"), message }))
  const at = (path: string) => {
    // Like `baseURL ?? computed`, where a null baseURL skips the region checks.
    if (baseURL !== undefined) return baseURL ?? `https://${host}${path}`
    if (region === undefined) return invalid("Alibaba requires region or baseURL")
    if (host === undefined) return invalid(`Alibaba region ${region} requires workspaceID or baseURL`)
    return `https://${host}${path}`
  }
  return Provider.make({
    id: "alibaba",
    baseURL: at("/compatible-mode/v1"),
    auth: Provider.apiKey(["DASHSCOPE_API_KEY", "ALIBABA_API_KEY"]),
    apis: {
      language: [
        AlibabaChat.api.with<ChatOptionsInput>({ compatibility: AlibabaChat.compatibility }),
        AlibabaMessages.api.with<MessagesOptionsInput>({
          baseURL: at("/apps/anthropic/v1"),
          compatibility: { requireSignature: false },
        }),
        AlibabaResponses.api.with<ResponsesOptionsInput>({}),
      ],
      image: AlibabaImages.api.with({ baseURL: at("/api/v1") }),
      embedding: OpenAIEmbeddings.api,
    },
  })(settings)
}

export const model: ProviderPackage.Model<Settings, ChatOptionsInput> = Provider.entrypoint(alibaba)

export const webSearch = () => hostedTool("web_search", "Search the web with Alibaba's hosted search tool.")
export const webExtractor = () => hostedTool("web_extractor", "Extract web page content with Alibaba's hosted tool.")
export const codeInterpreter = () => hostedTool("code_interpreter", "Execute code with Alibaba's hosted interpreter.")

function hostedTool(type: "web_search" | "web_extractor" | "code_interpreter", description: string) {
  return ToolDefinition.make({
    name: type,
    description,
    inputSchema: { type: "object", properties: {} },
    native: { alibaba: { type } },
  })
}

export * as Alibaba from "./alibaba.js"
