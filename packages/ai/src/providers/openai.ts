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
  readonly outputFormat?: OpenString<"png" | "jpeg" | "webp">
  readonly partialImages?: number
  readonly quality?: OpenString<"auto" | "low" | "medium" | "high" | "standard" | "hd">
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
