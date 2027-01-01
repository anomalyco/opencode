#!/usr/bin/env bun
/**
 * Writes each provider's bundled models (`src/providers/catalog/<provider>.json`) from the models.dev v2 catalog
 * and syncs the byte-identical Rust copies in `packages/ai-rs/crates/opencode-ai/catalog/`.
 *
 *   bun run catalog [path-or-url]
 *   bun script/catalog.ts [path-or-url]
 *
 * A file holds a provider's models across the SDK's seven kinds (chat, image, video, speech, transcription, embedding,
 * decision; realtime has no Provider accessor and is skipped) grouped by the API they default to, one model per line.
 * A model gets at most one API per SDK kind: its `recommended_api` when the provider serves it for that kind, else the
 * first one it serves for that kind (so a model served across two kinds appears in both). Only `language` entries for
 * `chat` models carry metadata; all other entries are `{}` for API routing and model IDs. The `sdk.opencodeai`
 * entrypoint names the provider's API; APIs the provider doesn't serve at its own base URL are skipped.
 */
import path from "node:path"
import { syncCatalogs } from "../../ai-rs/script/sync-catalog.ts"

const MODEL_TYPES = ["chat", "image", "video", "speech", "transcription", "embedding", "decision"] as const
type ModelType = (typeof MODEL_TYPES)[number]
const MODEL_TYPE_SET: ReadonlySet<unknown> = new Set(MODEL_TYPES)
type ApiKind = "language" | "image" | "video" | "speech" | "transcription" | "embedding" | "decision"

type ApiRoute = readonly [name: string, baseUrl: string, kind: ApiKind]

// models.dev provider key when it differs from the `packages/ai` provider filename.
const SOURCES: Record<string, string> = {
  fireworks: "fireworks-ai",
  moonshot: "moonshotai",
  "typesafe-ai": "typesafe",
  "vercel-ai-gateway": "vercel",
}

const VERTEX_BASE = "https://${GOOGLE_VERTEX_ENDPOINT}/v1beta1/projects/${GOOGLE_VERTEX_PROJECT}/locations/${GOOGLE_VERTEX_LOCATION}"
const VERTEX_V1 = "https://${GOOGLE_VERTEX_ENDPOINT}/v1/projects/${GOOGLE_VERTEX_PROJECT}/locations/${GOOGLE_VERTEX_LOCATION}"
const CF_AI = "https://api.cloudflare.com/client/v4/accounts/${CLOUDFLARE_ACCOUNT_ID}/ai"
const AZURE_OPENAI = "https://${AZURE_RESOURCE_NAME}.openai.azure.com/openai/v1"

// `packages/ai` provider -> `sdk.opencodeai` entrypoint (or `${sdk}#${protocol}` when one entrypoint covers multiple
// models.dev protocols) -> [API name, base URL the provider sends that API to, kind].
const PROVIDERS: Record<string, Record<string, ApiRoute>> = {
  alibaba: {
    "@opencode/ai/providers/alibaba/chat": [
      "chat-completions",
      "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
      "language",
    ],
    "@opencode/ai/providers/alibaba/messages": [
      "messages",
      "https://dashscope-intl.aliyuncs.com/apps/anthropic/v1",
      "language",
    ],
    "@opencode/ai/providers/alibaba/responses": [
      "responses",
      "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
      "language",
    ],
    "@opencode/ai/providers/alibaba/images": ["alibaba-images", "https://dashscope-intl.aliyuncs.com/api/v1", "image"],
    "@opencode/ai/providers/alibaba/videos": ["alibaba-video", "https://dashscope-intl.aliyuncs.com", "video"],
    "@opencode/ai/providers/alibaba/embeddings": [
      "openai-embeddings",
      "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
      "embedding",
    ],
  },
  "amazon-bedrock": {
    "@opencode/ai/providers/amazon-bedrock": [
      "converse",
      "https://bedrock-runtime.${AWS_REGION}.amazonaws.com",
      "language",
    ],
    // Mantle defaults Responses and Chat to `/v1`; models served only under `/openai/v1` require a custom `baseURL`.
    "@opencode/ai/providers/amazon-bedrock/mantle/responses": [
      "responses",
      "https://bedrock-mantle.${AWS_REGION}.api.aws/v1",
      "language",
    ],
    "@opencode/ai/providers/amazon-bedrock/mantle/chat": [
      "chat-completions",
      "https://bedrock-mantle.${AWS_REGION}.api.aws/v1",
      "language",
    ],
    "@opencode/ai/providers/amazon-bedrock/mantle/messages": [
      "messages",
      "https://bedrock-mantle.${AWS_REGION}.api.aws/anthropic/v1",
      "language",
    ],
  },
  anthropic: { "@opencode/ai/providers/anthropic": ["messages", "https://api.anthropic.com/v1", "language"] },
  azure: {
    "@opencode/ai/providers/azure/responses": ["responses", AZURE_OPENAI, "language"],
    "@opencode/ai/providers/azure/chat": ["chat-completions", AZURE_OPENAI, "language"],
    "@opencode/ai/providers/anthropic-compatible": [
      "messages",
      "https://${AZURE_RESOURCE_NAME}.services.ai.azure.com/anthropic/v1",
      "language",
    ],
    "@opencode/ai/providers/azure/images": ["openai-images", AZURE_OPENAI, "image"],
    "@opencode/ai/providers/azure/embeddings": ["openai-embeddings", AZURE_OPENAI, "embedding"],
    "@opencode/ai/providers/azure/decisions": ["openai-decisions", AZURE_OPENAI, "decision"],
  },
  baseten: {
    "@opencode/ai/providers/baseten": ["chat-completions", "https://inference.baseten.co/v1", "language"],
    "@opencode/ai/providers/baseten/decisions": ["baseten-system-one", "https://inference.baseten.co/v1", "decision"],
  },
  byteplus: {
    "@opencode/ai/providers/byteplus/videos": [
      "seedance-video",
      "https://ark.ap-southeast.bytepluses.com/api/v3",
      "video",
    ],
  },
  cerebras: {
    "@opencode/ai/providers/cerebras": ["chat-completions", "https://api.cerebras.ai/v1", "language"],
  },
  "cloudflare-ai-gateway": {
    // Native `responses`/`messages` passthrough endpoints require stripping `openai/` and `anthropic/` (and `.` -> `-`),
    // which only the package-path `model()` helper does, so only REST `chat-completions` is bundled for language.
    "@opencode/ai/providers/cloudflare-ai-gateway#chat-completions": ["chat-completions", `${CF_AI}/v1`, "language"],
    // models.dev splits `/run` into `path`; `cloudflareAIGateway` puts `/ai/run` in `baseURL` with an empty `path`.
    "@opencode/ai/providers/cloudflare-ai-gateway/decisions": ["cloudflare-run-decisions", CF_AI, "decision"],
  },
  "cloudflare-workers-ai": {
    "@opencode/ai/providers/cloudflare-workers-ai": ["chat-completions", `${CF_AI}/v1`, "language"],
    "@opencode/ai/providers/cloudflare-workers-ai/images": [
      "cloudflare-workers-ai-images",
      `${CF_AI}/run`,
      "image",
    ],
    "@opencode/ai/providers/cloudflare-workers-ai/decisions": ["cloudflare-run-decisions", `${CF_AI}/run`, "decision"],
  },
  cohere: {
    "@opencode/ai/providers/cohere": ["cohere-chat", "https://api.cohere.com/v2", "language"],
    "@opencode/ai/providers/cohere/chat": ["chat-completions", "https://api.cohere.ai/compatibility/v1", "language"],
    "@opencode/ai/providers/cohere/embeddings": [
      "openai-embeddings",
      "https://api.cohere.ai/compatibility/v1",
      "embedding",
    ],
  },
  deepinfra: {
    "@opencode/ai/providers/deepinfra": ["chat-completions", "https://api.deepinfra.com/v1/openai", "language"],
    "@opencode/ai/providers/deepinfra/images": ["openai-images", "https://api.deepinfra.com/v1/openai", "image"],
    "@opencode/ai/providers/deepinfra/embeddings": [
      "openai-embeddings",
      "https://api.deepinfra.com/v1/openai",
      "embedding",
    ],
  },
  deepseek: {
    // DeepSeek serves `/v1` (the provider's default) as an alias of `https://api.deepseek.com`.
    "@opencode/ai/providers/deepseek": ["chat-completions", "https://api.deepseek.com", "language"],
  },
  digitalocean: {
    "@opencode/ai/providers/digitalocean": ["chat-completions", "https://inference.do-ai.run/v1", "language"],
    "@opencode/ai/providers/openai-compatible/responses": ["responses", "https://inference.do-ai.run/v1", "language"],
    "@opencode/ai/providers/digitalocean/images": ["openai-images", "https://inference.do-ai.run/v1", "image"],
    "@opencode/ai/providers/digitalocean/embeddings": [
      "openai-embeddings",
      "https://inference.do-ai.run/v1",
      "embedding",
    ],
    "@opencode/ai/providers/digitalocean/decisions": ["system-one", "https://inference.do-ai.run/v1", "decision"],
  },
  elevenlabs: {
    "@opencode/ai/providers/elevenlabs#speech": ["elevenlabs-speech", "https://api.elevenlabs.io", "speech"],
    "@opencode/ai/providers/elevenlabs#transcriptions": [
      "elevenlabs-transcription",
      "https://api.elevenlabs.io",
      "transcription",
    ],
  },
  fireworks: {
    "@opencode/ai/providers/fireworks": ["chat-completions", "https://api.fireworks.ai/inference/v1", "language"],
    "@opencode/ai/providers/fireworks/embeddings": [
      "openai-embeddings",
      "https://api.fireworks.ai/inference/v1",
      "embedding",
    ],
  },
  google: {
    "@opencode/ai/providers/google": ["generate-content", "https://generativelanguage.googleapis.com/v1beta", "language"],
    "@opencode/ai/providers/google/interactions": [
      "interactions",
      "https://generativelanguage.googleapis.com/v1beta",
      "language",
    ],
    "@opencode/ai/providers/google/images": [
      "google-images",
      "https://generativelanguage.googleapis.com/v1beta",
      "image",
    ],
    "@opencode/ai/providers/google/interactions-images": [
      "interactions-images",
      "https://generativelanguage.googleapis.com/v1beta",
      "image",
    ],
    "@opencode/ai/providers/google/videos": [
      "google-interactions-video",
      "https://generativelanguage.googleapis.com/v1beta",
      "video",
    ],
    "@opencode/ai/providers/google/speech": [
      "google-speech",
      "https://generativelanguage.googleapis.com/v1beta",
      "speech",
    ],
    "@opencode/ai/providers/google/transcriptions": [
      "google-transcription",
      "https://generativelanguage.googleapis.com/v1beta",
      "transcription",
    ],
    "@opencode/ai/providers/google/embeddings": [
      "google-embed-content",
      "https://generativelanguage.googleapis.com/v1beta",
      "embedding",
    ],
    "@opencode/ai/providers/google/decisions": [
      "google-decisions",
      "https://generativelanguage.googleapis.com/v1beta",
      "decision",
    ],
  },
  "google-vertex": {
    "@opencode/ai/providers/google-vertex/gemini": ["generate-content", `${VERTEX_BASE}/publishers/google`, "language"],
    "@opencode/ai/providers/google-vertex/interactions": ["interactions", VERTEX_BASE, "language"],
    "@opencode/ai/providers/google-vertex/chat": ["chat-completions", `${VERTEX_V1}/endpoints/openapi`, "language"],
    "@opencode/ai/providers/google-vertex/responses": ["responses", `${VERTEX_V1}/endpoints/openapi`, "language"],
    "@opencode/ai/providers/google-vertex/messages": [
      "messages",
      `${VERTEX_V1}/publishers/anthropic/models`,
      "language",
    ],
    "@opencode/ai/providers/google-vertex/mistral": [
      "mistral-chat",
      `${VERTEX_V1}/publishers/mistralai/models`,
      "language",
    ],
    "@opencode/ai/providers/google-vertex/images": ["google-images", `${VERTEX_BASE}/publishers/google`, "image"],
    "@opencode/ai/providers/google-vertex/speech": ["google-speech", `${VERTEX_BASE}/publishers/google`, "speech"],
    "@opencode/ai/providers/google-vertex/transcriptions": [
      "google-transcription",
      `${VERTEX_BASE}/publishers/google`,
      "transcription",
    ],
    "@opencode/ai/providers/google-vertex/decisions": ["google-decisions", VERTEX_BASE, "decision"],
    "@opencode/ai/providers/google-vertex/embeddings#predict": [
      "google-vertex-predict-embeddings",
      `${VERTEX_BASE}/publishers/google`,
      "embedding",
    ],
    "@opencode/ai/providers/google-vertex/embeddings#embed-content": [
      "google-vertex-embed-content",
      `${VERTEX_BASE}/publishers/google`,
      "embedding",
    ],
  },
  groq: {
    "@opencode/ai/providers/groq": ["chat-completions", "https://api.groq.com/openai/v1", "language"],
  },
  meta: {
    "@opencode/ai/providers/meta/responses": ["responses", "https://api.meta.ai/v1", "language"],
    "@opencode/ai/providers/meta/chat": ["chat-completions", "https://api.meta.ai/v1", "language"],
    "@opencode/ai/providers/meta/messages": ["messages", "https://api.meta.ai/v1", "language"],
    "@opencode/ai/providers/meta/images": ["meta-images", "https://api.meta.ai/v1", "image"],
    "@opencode/ai/providers/meta/videos": ["meta-video", "https://api.meta.ai/v1", "video"],
  },
  minimax: {
    "@opencode/ai/providers/minimax/messages": ["messages", "https://api.minimax.io/anthropic/v1", "language"],
    "@opencode/ai/providers/minimax/chat": ["chat-completions", "https://api.minimax.io/v1", "language"],
    "@opencode/ai/providers/minimax/responses": ["responses", "https://api.minimax.io/v1", "language"],
    "@opencode/ai/providers/minimax/images": ["minimax-images", "https://api.minimax.io/v1", "image"],
    "@opencode/ai/providers/minimax/videos": ["minimax-video", "https://api.minimax.io", "video"],
  },
  mistral: {
    "@opencode/ai/providers/mistral": ["mistral-chat", "https://api.mistral.ai/v1", "language"],
  },
  moonshot: {
    "@opencode/ai/providers/moonshot/chat": ["chat-completions", "https://api.moonshot.ai/v1", "language"],
    "@opencode/ai/providers/moonshot/messages": ["messages", "https://api.moonshot.ai/anthropic/v1", "language"],
    "@opencode/ai/providers/moonshot/responses": ["responses", "https://api.moonshot.ai/v1", "language"],
  },
  openai: {
    "@opencode/ai/providers/openai/responses": ["responses", "https://api.openai.com/v1", "language"],
    "@opencode/ai/providers/openai/chat": ["chat-completions", "https://api.openai.com/v1", "language"],
    "@opencode/ai/providers/openai/images": ["openai-images", "https://api.openai.com/v1", "image"],
    "@opencode/ai/providers/openai/speech": ["openai-speech", "https://api.openai.com/v1", "speech"],
    "@opencode/ai/providers/openai/transcriptions": [
      "openai-transcription",
      "https://api.openai.com/v1",
      "transcription",
    ],
    "@opencode/ai/providers/openai/embeddings": ["openai-embeddings", "https://api.openai.com/v1", "embedding"],
    "@opencode/ai/providers/openai/decisions": ["openai-decisions", "https://api.openai.com/v1", "decision"],
  },
  opencode: {
    "@opencode/ai/providers/openai-compatible": [
      "chat-completions",
      "https://opencode.ai/inference/openai/v1",
      "language",
    ],
    "@opencode/ai/providers/anthropic": ["messages", "https://opencode.ai/inference/anthropic/v1", "language"],
    "@opencode/ai/providers/openai/responses": ["responses", "https://opencode.ai/inference/openai/v1", "language"],
    "@opencode/ai/providers/google": ["generate-content", "https://opencode.ai/inference/google/v1beta", "language"],
    "@opencode/ai/providers/google/interactions": [
      "interactions",
      "https://opencode.ai/inference/google/v1beta",
      "language",
    ],
    "@opencode/ai/providers/mistral": ["mistral-chat", "https://opencode.ai/inference/openai/v1", "language"],
    "@opencode/ai/providers/openai/images": ["openai-images", "https://opencode.ai/inference/openai/v1", "image"],
    "@opencode/ai/providers/google/images": ["google-images", "https://opencode.ai/inference/google/v1beta", "image"],
    "@opencode/ai/providers/google/interactions-images": [
      "interactions-images",
      "https://opencode.ai/inference/google/v1beta",
      "image",
    ],
    "@opencode/ai/providers/xai/images": ["xai-images", "https://opencode.ai/inference/xai/v1", "image"],
    "@opencode/ai/providers/openrouter/images": [
      "openrouter-images",
      "https://opencode.ai/inference/openrouter/api/v1",
      "image",
    ],
    "@opencode/ai/providers/openai-compatible/images": [
      "minimax-openai-images",
      "https://opencode.ai/inference/minimax/v1",
      "image",
    ],
    "@opencode/ai/providers/google/videos": [
      "google-interactions-video",
      "https://opencode.ai/inference/google/v1beta",
      "video",
    ],
    "@opencode/ai/providers/xai/videos": ["xai-video", "https://opencode.ai/inference/xai/v1", "video"],
    "@opencode/ai/providers/minimax/videos": ["minimax-video", "https://opencode.ai/inference/minimax", "video"],
    "@opencode/ai/providers/byteplus/videos": [
      "seedance-video",
      "https://opencode.ai/inference/byteplus/api/v3",
      "video",
    ],
    "@opencode/ai/providers/meta/videos": ["meta-video", "https://opencode.ai/inference/meta/v1", "video"],
    "@opencode/ai/providers/openrouter/videos": [
      "openrouter-video",
      "https://opencode.ai/inference/openrouter/api/v1",
      "video",
    ],
    "@opencode/ai/providers/opencode/speech": ["openai-speech", "https://opencode.ai/inference/openai/v1", "speech"],
    "@opencode/ai/providers/opencode/transcriptions": [
      "openai-transcription",
      "https://opencode.ai/inference/openai/v1",
      "transcription",
    ],
    "@opencode/ai/providers/openai/embeddings": [
      "openai-embeddings",
      "https://opencode.ai/inference/openai/v1",
      "embedding",
    ],
    "@opencode/ai/providers/openai-compatible/embeddings": [
      "openai-embeddings",
      "https://opencode.ai/inference/openai/v1",
      "embedding",
    ],
    "@opencode/ai/providers/opencode/decisions": [
      "system-one",
      "https://opencode.ai/inference/systemone/v1",
      "decision",
    ],
    "@opencode/ai/providers/openai/decisions": [
      "openai-decisions",
      "https://opencode.ai/inference/openai/v1",
      "decision",
    ],
  },
  openrouter: {
    "@opencode/ai/providers/openrouter": ["chat-completions", "https://openrouter.ai/api/v1", "language"],
    "@opencode/ai/providers/openai-compatible/responses": ["responses", "https://openrouter.ai/api/v1", "language"],
    "@opencode/ai/providers/openrouter/images": ["openai-images", "https://openrouter.ai/api/v1", "image"],
    "@opencode/ai/providers/openrouter/videos": ["openrouter-video", "https://openrouter.ai/api/v1", "video"],
    "@opencode/ai/providers/openrouter/decisions": ["system-one", "https://openrouter.ai/api/v1", "decision"],
    "@opencode/ai/providers/openrouter/embeddings": ["openai-embeddings", "https://openrouter.ai/api/v1", "embedding"],
  },
  togetherai: {
    "@opencode/ai/providers/togetherai": ["chat-completions", "https://api.together.xyz/v1", "language"],
  },
  "typesafe-ai": {
    "@opencode/ai/providers/typesafe-ai/decisions": ["system-one", "https://api.typesafe.ai/v1", "decision"],
  },
  venice: {
    "@opencode/ai/providers/venice": ["chat-completions", "https://api.venice.ai/api/v1", "language"],
    "@opencode/ai/providers/openai-compatible/responses": ["responses", "https://api.venice.ai/api/v1", "language"],
  },
  "vercel-ai-gateway": {
    "@opencode/ai/providers/vercel-ai-gateway": ["chat-completions", "https://ai-gateway.vercel.sh/v1", "language"],
    "@opencode/ai/providers/vercel-ai-gateway/messages": ["messages", "https://ai-gateway.vercel.sh/v1", "language"],
    "@opencode/ai/providers/vercel-ai-gateway/responses": ["responses", "https://ai-gateway.vercel.sh/v1", "language"],
    "@opencode/ai/providers/vercel-ai-gateway/images": ["openai-images", "https://ai-gateway.vercel.sh/v1", "image"],
    "@opencode/ai/providers/vercel-ai-gateway/decisions": [
      "openai-decisions",
      "https://ai-gateway.vercel.sh/v1",
      "decision",
    ],
    "@opencode/ai/providers/vercel-ai-gateway/embeddings": [
      "openai-embeddings",
      "https://ai-gateway.vercel.sh/v1",
      "embedding",
    ],
  },
  volcengine: {
    "@opencode/ai/providers/volcengine/videos": [
      "seedance-video",
      "https://ark.cn-beijing.volces.com/api/v3",
      "video",
    ],
  },
  xai: {
    "@opencode/ai/providers/xai": ["responses", "https://api.x.ai/v1", "language"],
    "@opencode/ai/providers/openai-compatible": ["chat-completions", "https://api.x.ai/v1", "language"],
    "@opencode/ai/providers/xai/images": ["xai-images", "https://api.x.ai/v1", "image"],
    "@opencode/ai/providers/xai/videos": ["xai-video", "https://api.x.ai/v1", "video"],
  },
  zai: {
    "@opencode/ai/providers/zai/chat": ["chat-completions", "https://api.z.ai/api/paas/v4", "language"],
    "@opencode/ai/providers/zai/images": ["zai-images", "https://api.z.ai/api/paas/v4", "image"],
  },
  "zai-coding-plan": {
    "@opencode/ai/providers/zai-coding-plan/chat": [
      "chat-completions",
      "https://api.z.ai/api/coding/paas/v4",
      "language",
    ],
    "@opencode/ai/providers/zai-coding-plan/messages": ["messages", "https://api.z.ai/api/anthropic/v1", "language"],
    "@opencode/ai/providers/zai-coding-plan/responses": ["responses", "https://api.z.ai/api/v1", "language"],
  },
}

type Json = Record<string, unknown>

type ParsedApi = {
  sdk?: string
  baseUrl?: string
  capabilities: ParsedCapabilities
  compatibility: { reasoningField?: unknown; maxTokensField?: unknown }
}

type ParsedCapabilities = {
  tools?: Json
  reasoning?: Json
  cache?: false | { implicit?: true | Json; explicit?: true | Json }
  effortUpdates?: unknown
  promptCacheKey?: unknown
  structuredOutput?: unknown
  temperature?: unknown
  topP?: unknown
  topK?: unknown
  systemUpdates?: unknown
  store?: unknown
  streamUsage?: unknown
  serviceTier?: unknown
}

type ParsedModel = {
  id: string
  type: ModelType
  recommendedApi?: string
  apis: ReadonlyArray<{ protocol: string; entry: ParsedApi }>
  capabilities: ParsedCapabilities
  limit?: Json
  cost?: unknown
  modalities?: unknown
}

function isRecord(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

function parseCapabilities(raw: unknown): ParsedCapabilities {
  if (!isRecord(raw)) return {}
  const cache = raw.cache
  return {
    tools: isRecord(raw.tools) ? raw.tools : undefined,
    reasoning: isRecord(raw.reasoning) ? raw.reasoning : undefined,
    cache:
      cache === false
        ? false
        : isRecord(cache)
          ? {
              implicit: cache.implicit === true ? true : isRecord(cache.implicit) ? cache.implicit : undefined,
              explicit: cache.explicit === true ? true : isRecord(cache.explicit) ? cache.explicit : undefined,
            }
          : undefined,
    effortUpdates: raw.effort_updates,
    promptCacheKey: raw.prompt_cache_key,
    structuredOutput: raw.structured_output,
    temperature: raw.temperature,
    topP: raw.top_p,
    topK: raw.top_k,
    systemUpdates: raw.system_updates,
    store: raw.store,
    streamUsage: raw.stream_usage,
    serviceTier: raw.service_tier,
  }
}

function parseModel(raw: unknown): { ok: true; model: ParsedModel } | { ok: false; reason: string } | undefined {
  if (!isRecord(raw) || typeof raw.id !== "string" || raw.id.length === 0) {
    return { ok: false, reason: "expected object with string id" }
  }
  if (!MODEL_TYPE_SET.has(raw.type)) return undefined
  if (raw.api !== undefined && !isRecord(raw.api)) {
    return { ok: false, reason: "expected api object" }
  }
  const apis = Object.entries(raw.api ?? {}).flatMap(([protocol, entry]) => {
    if (!isRecord(entry)) return []
    const compatibility = isRecord(entry.compatibility) ? entry.compatibility : undefined
    return [
      {
        protocol,
        entry: {
          sdk: isRecord(entry.sdk) && typeof entry.sdk.opencodeai === "string" ? entry.sdk.opencodeai : undefined,
          baseUrl: typeof entry.base_url === "string" ? entry.base_url : undefined,
          capabilities: parseCapabilities(entry.capabilities),
          compatibility: {
            reasoningField: compatibility?.reasoning_field,
            maxTokensField: compatibility?.max_tokens_field,
          },
        },
      },
    ]
  })
  return {
    ok: true,
    model: {
      id: raw.id,
      type: raw.type as ModelType,
      recommendedApi: typeof raw.recommended_api === "string" ? raw.recommended_api : undefined,
      apis,
      capabilities: parseCapabilities(raw.capabilities),
      limit: isRecord(raw.limit) ? raw.limit : undefined,
      cost: raw.cost,
      modalities: raw.modalities,
    },
  }
}

async function loadCatalog(source: string): Promise<Json> {
  const data: unknown = source.startsWith("https://")
    ? await fetch(source).then(async (response) => {
        if (!response.ok) throw new Error(`${source} returned ${response.status} ${response.statusText}`)
        return response.json()
      })
    : await Bun.file(source).json()
  if (!isRecord(data)) throw new Error(`Expected JSON object from ${source}`)
  return data
}

const source = process.argv[2] ?? "https://models.dev/experimental/v2.0/api.json"
const catalog = await loadCatalog(source)

for (const [provider, entrypoints] of Object.entries(PROVIDERS)) {
  const sourceKey = SOURCES[provider] ?? provider
  const providerData = catalog[sourceKey]
  if (!isRecord(providerData) || !isRecord(providerData.models)) {
    throw new Error(`Missing provider "${sourceKey}" models in ${source}`)
  }

  const models = Object.entries(providerData.models)
    .flatMap(([key, raw]) => {
      const parsed = parseModel(raw)
      if (!parsed) return []
      if (!parsed.ok) {
        console.warn(`Skipping invalid models.dev entry ${provider}/${key}: ${parsed.reason}`)
        return []
      }
      return [parsed.model]
    })
    .sort((a, b) => a.id.localeCompare(b.id))

  const groups = new Map<string, string[]>()
  for (const model of models) {
    const served = model.apis.flatMap(({ protocol, entry }) => {
      const api = entry.sdk ? (entrypoints[`${entry.sdk}#${protocol}`] ?? entrypoints[entry.sdk]) : undefined
      return api && api[1] === entry.baseUrl ? [{ protocol, entry, name: api[0], kind: api[2] }] : []
    })
    const byKind = new Map<ApiKind, typeof served>()
    for (const item of served) byKind.set(item.kind, [...(byKind.get(item.kind) ?? []), item])
    for (const [kind, items] of byKind) {
      const api = items.find((item) => item.protocol === model.recommendedApi) ?? items[0]
      if (!api) continue
      const entry = kind === "language" && model.type === "chat" ? (definition(model, api.entry, api.name) ?? {}) : {}
      const line = `${JSON.stringify(model.id)}:${JSON.stringify(entry)}`
      groups.set(api.name, [...(groups.get(api.name) ?? []), line])
    }
  }
  if (groups.size === 0) throw new Error(`Generated empty catalog for "${provider}" from ${source}`)
  const body = [...groups].map(([api, lines]) => `${JSON.stringify(api)}:{\n${lines.join(",\n")}\n}`).join(",\n")
  await Bun.write(path.join(import.meta.dir, `../src/providers/catalog/${provider}.json`), `{\n${body}\n}\n`)
}

await syncCatalogs({ providers: Object.keys(PROVIDERS) })

function definition(model: ParsedModel, api: ParsedApi, name: string) {
  return defined({
    capabilities: capabilities(model.capabilities, api.capabilities, name),
    compatibility: defined(api.compatibility),
    limits: defined({ context: model.limit?.context, input: model.limit?.input, output: model.limit?.output }),
    cost: camel(model.cost),
    modalities: model.modalities,
  })
}

// models.dev states the mid-conversation flags and `prompt_cache_key` false when untested, so only a yes is kept:
// unset leaves the protocol's own detection.
function capabilities(model: ParsedCapabilities, api: ParsedCapabilities, name: string) {
  const yes = (value: unknown) => (value === true ? true : undefined)
  const updates = api.tools?.updates ?? model.tools?.updates
  return defined({
    tools: defined({
      ...model.tools,
      ...api.tools,
      updates: Array.isArray(updates) && updates.length > 0 ? updates : undefined,
      // Only Responses lowers async tools so far, so another API's flag (Anthropic Messages') stays out.
      async: name === "responses" ? yes(api.tools?.async ?? model.tools?.async) : undefined,
    }),
    reasoning: defined({
      ...model.reasoning,
      updates: yes(api.effortUpdates ?? model.effortUpdates),
    }),
    cache:
      model.cache === undefined || model.cache === false
        ? model.cache
        : defined({
            implicit:
              model.cache.implicit === true
                ? true
                : model.cache.implicit &&
                  (defined({ ttl: model.cache.implicit.ttl, minTokens: model.cache.implicit.min_tokens }) ?? true),
            explicit:
              model.cache.explicit === true
                ? true
                : model.cache.explicit &&
                  (defined({
                    ttl: model.cache.explicit.ttl,
                    maxBreakpoints: model.cache.explicit.max_breakpoints,
                    targets: model.cache.explicit.targets,
                    minTokens: model.cache.explicit.min_tokens,
                  }) ??
                    true),
            affinity: yes(model.promptCacheKey),
          }),
    structuredOutput: model.structuredOutput,
    temperature: model.temperature,
    topP: model.topP,
    topK: model.topK,
    systemUpdates: yes(api.systemUpdates ?? model.systemUpdates),
    store: model.store,
    streamUsage: model.streamUsage,
    serviceTier: model.serviceTier,
  })
}

// models.dev's cost as it is, with keys in camelCase like every other field. Cache lifetimes ("5m") and condition values
// are data, and have no underscores to convert.
function camel(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(camel)
  if (!isRecord(value)) return value
  return Object.fromEntries(
    Object.entries(value).map(([key, item]) => [
      key.replace(/_([a-z])/g, (_, char) => char.toUpperCase()),
      camel(item),
    ]),
  )
}

function defined(record: Json) {
  const entries = Object.entries(record).filter(([, value]) => value !== undefined)
  return entries.length === 0 ? undefined : Object.fromEntries(entries)
}
