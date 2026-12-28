import { OpenAIChat } from "../protocols/openai-chat.js"
import { OpenAIDecisions, type OptionsInput as OpenAIDecisionOptions } from "../protocols/openai-decisions.js"
import { OpenAIEmbeddings, type OptionsInput as OpenAIEmbeddingOptions } from "../protocols/openai-embeddings.js"
import { OpenAIImages } from "../protocols/openai-images.js"
import { OpenAIResponses } from "../protocols/openai-responses.js"
import { OpenAISpeech } from "../protocols/openai-speech.js"
import { OpenAITranscription } from "../protocols/openai-transcription.js"
import { Provider } from "../provider.js"
import { mergeRequestOptions, ToolDefinition, type Capabilities, type OpenString } from "../schema/index.js"
import catalog from "./catalog/openai.json" with { type: "json" }
import { statelessResponses } from "./open-responses-options.js"
import { openAIDefaultOptions, type OpenAINativeOptionsInput } from "./openai-options.js"

export type { OpenAIOptionsInput, OpenAIResponseIncludable, OpenAIServiceTier } from "./openai-options.js"
export type { OpenAIImageOptions } from "../protocols/openai-images.js"
export type { OpenAISpeechOptions } from "../protocols/openai-speech.js"
export type { OpenAITranscriptionOptions } from "../protocols/openai-transcription.js"
export type { OptionsInput as OpenAIDecisionOptions } from "../protocols/openai-decisions.js"
export type { OptionsInput as OpenAIEmbeddingOptions } from "../protocols/openai-embeddings.js"

export interface ImageGenerationOptions {
  readonly action?: OpenString<"auto" | "generate" | "edit">
  readonly background?: OpenString<"auto" | "opaque" | "transparent">
  readonly inputFidelity?: OpenString<"low" | "high">
  readonly outputCompression?: number
  readonly outputFormat?: OpenString<"png" | "jpeg" | "webp" | "gif" | "svg">
  readonly partialImages?: number
  readonly quality?: OpenString<"auto" | "low" | "medium" | "high" | "xhigh" | "max">
  readonly size?: OpenString<
    "auto" | "256x256" | "512x512" | "1024x1024" | "1536x1024" | "1024x1536" | "1792x1024" | "1024x1792"
  >
}

export const imageGeneration = (options: ImageGenerationOptions = {}) =>
  ToolDefinition.make({
    name: "image_generation",
    description: "Generate or edit an image using OpenAI's hosted image generation tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      openai: {
        type: "image_generation",
        action: options.action,
        background: options.background,
        input_fidelity: options.inputFidelity,
        output_compression: options.outputCompression,
        output_format: options.outputFormat,
        partial_images: options.partialImages,
        quality: options.quality,
        size: options.size,
      },
    },
  })

export interface WebSearchOptions {
  readonly externalWebAccess?: boolean
  readonly filters?: {
    readonly allowedDomains?: ReadonlyArray<string>
  }
  readonly searchContentTypes?: ReadonlyArray<OpenString<"text" | "image">>
  readonly searchContextSize?: OpenString<"low" | "medium" | "high">
  readonly userLocation?: {
    readonly city?: string
    readonly country?: string
    readonly region?: string
    readonly timezone?: string
  }
}

export const webSearch = (options: WebSearchOptions = {}) =>
  ToolDefinition.make({
    name: "web_search",
    description: "Search the web using OpenAI's hosted web search tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      openai: {
        type: "web_search",
        external_web_access: options.externalWebAccess,
        filters: options.filters === undefined ? undefined : { allowed_domains: options.filters.allowedDomains },
        search_content_types: options.searchContentTypes,
        search_context_size: options.searchContextSize,
        user_location:
          options.userLocation === undefined ? undefined : { type: "approximate", ...options.userLocation },
      },
    },
  })

export interface FileSearchComparisonFilter {
  readonly key: string
  readonly type: OpenString<"eq" | "ne" | "gt" | "gte" | "lt" | "lte" | "in" | "nin">
  readonly value: string | number | boolean | ReadonlyArray<string | number>
}

export interface FileSearchCompoundFilter {
  readonly type: "and" | "or"
  readonly filters: ReadonlyArray<FileSearchFilter>
}

export type FileSearchFilter = FileSearchComparisonFilter | FileSearchCompoundFilter

export interface FileSearchOptions {
  readonly vectorStoreIds: ReadonlyArray<string>
  readonly maxNumResults?: number
  readonly filters?: FileSearchFilter
  readonly rankingOptions?: {
    readonly ranker?: OpenString<"auto" | "default-2024-11-15">
    readonly scoreThreshold?: number
    readonly hybridSearch?: {
      readonly embeddingWeight: number
      readonly textWeight: number
    }
  }
}

export const fileSearch = (options: FileSearchOptions) =>
  ToolDefinition.make({
    name: "file_search",
    description: "Search files in OpenAI vector stores using OpenAI's hosted file search tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      openai: {
        type: "file_search",
        vector_store_ids: options.vectorStoreIds,
        max_num_results: options.maxNumResults,
        filters: options.filters,
        ranking_options:
          options.rankingOptions === undefined
            ? undefined
            : {
                ranker: options.rankingOptions.ranker,
                score_threshold: options.rankingOptions.scoreThreshold,
                hybrid_search:
                  options.rankingOptions.hybridSearch === undefined
                    ? undefined
                    : {
                        embedding_weight: options.rankingOptions.hybridSearch.embeddingWeight,
                        text_weight: options.rankingOptions.hybridSearch.textWeight,
                      },
              },
      },
    },
  })

export interface CodeInterpreterAutoContainer {
  readonly type: "auto"
  readonly fileIds?: ReadonlyArray<string>
  readonly memoryLimit?: OpenString<"1g" | "4g" | "16g" | "64g">
}

export interface CodeInterpreterOptions {
  readonly container?: string | CodeInterpreterAutoContainer
}

export const codeInterpreter = (options: CodeInterpreterOptions = {}) =>
  ToolDefinition.make({
    name: "code_interpreter",
    description: "Run Python code in a container using OpenAI's hosted code interpreter tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      openai: {
        type: "code_interpreter",
        container:
          options.container === undefined
            ? { type: "auto" }
            : typeof options.container === "string"
              ? options.container
              : {
                  type: "auto",
                  file_ids: options.container.fileIds,
                  memory_limit: options.container.memoryLimit,
                },
      },
    },
  })

/**
 * OpenAI's hosted `video_read` tool. OpenAI reads the metadata, frames and audio of videos referenced in user
 * messages: a video `Media.ref("openai", fileID, "video/mp4")` whose `fileID` is a Files API upload with
 * `purpose: "user_data"`. Responses only.
 */
export const videoRead = () =>
  ToolDefinition.make({
    name: "video_read",
    description: "Read metadata, frames and audio from referenced videos using OpenAI's hosted video_read tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: { openai: { type: "video_read", execution: "server" } },
  })

type CatalogEntry = { readonly capabilities?: Capabilities }
const catalogCapabilities = (modelID: string) =>
  (
    (catalog.responses as Record<string, CatalogEntry>)[modelID] ??
    (catalog["chat-completions"] as Record<string, CatalogEntry>)[modelID]
  )?.capabilities

const options = (modelID: string) => ({ native: openAIDefaultOptions(modelID, catalogCapabilities(modelID)) })

/** `organization` and `project` become OpenAI's headers; `queryParams` goes on every request. */
export const openai = ({
  organization,
  project,
  queryParams,
  headers,
  ...settings
}: Provider.Settings<OpenAINativeOptionsInput> & {
  readonly organization?: string
  readonly project?: string
  readonly queryParams?: Readonly<Record<string, string>>
} = {}) => {
  const scoped = {
    ...(organization === undefined ? {} : { "OpenAI-Organization": organization }),
    ...(project === undefined ? {} : { "OpenAI-Project": project }),
    ...headers,
  }
  return Provider.make({
    id: "openai",
    baseURL: "https://api.openai.com/v1",
    auth: Provider.apiKey("OPENAI_API_KEY"),
    catalog,
    apis: {
      language: [
        OpenAIResponses.api.with<OpenAINativeOptionsInput>({
          query: queryParams,
          options: (modelID) => mergeRequestOptions(statelessResponses, options(modelID)),
        }),
        OpenAIChat.api.with<OpenAINativeOptionsInput>({
          query: queryParams,
          options,
          capabilities: { cache: { affinity: true } },
        }),
      ],
      // The ChatGPT backend (ChatGPT sign-in) rejects multipart image edits with "Unsupported content type".
      image: (settings.baseURL?.startsWith("https://chatgpt.com/")
        ? OpenAIImages.variant({ imageInput: "json-edits" })
        : OpenAIImages.api
      ).with({ query: queryParams }),
      speech: OpenAISpeech.api.with({ query: queryParams }),
      transcription: OpenAITranscription.api.with({ query: queryParams }),
      decision: OpenAIDecisions.api.with<OpenAIDecisionOptions>({ query: queryParams }),
      embedding: OpenAIEmbeddings.api.with<OpenAIEmbeddingOptions>({ query: queryParams }),
    },
  })({ ...settings, headers: Object.keys(scoped).length === 0 ? undefined : scoped })
}

export type Settings = Provider.SettingsOf<typeof openai>

export const model = Provider.entrypoint(openai)

export * as OpenAI from "./openai.js"
