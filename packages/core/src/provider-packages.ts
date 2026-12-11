export * as ProviderPackages from "./provider-packages.js"

import { AISDKNative } from "./aisdk-native.js"
import {
  GENERATED_PROVIDER_PACKAGES,
  type AuthKind,
  type GeneratedProviderPackage,
  type ModelKind,
} from "./provider-packages.generated.js"

export type { AuthKind, GeneratedProviderPackage, ModelKind }
export type Spec = GeneratedProviderPackage

/**
 * Legacy `@opencode/ai/providers/*` paths removed from `@opencode/ai` that existing user configs,
 * Copilot routes, and catalogs may still name. Each maps to its replacement generated entrypoint.
 */
export const aliases: Readonly<Record<string, string>> = {
  "@opencode/ai/providers/openai-compatible-responses": "@opencode/ai/providers/openai-compatible/responses",
}

/** Native `@opencode/ai/providers/*` entrypoints bundled with Core and loadable by name from config. */
export const all: ReadonlySet<string> = new Set([
  ...Object.keys(GENERATED_PROVIDER_PACKAGES),
  ...Object.keys(aliases),
])

function resolveExact(specifier: string | undefined): string | undefined {
  if (specifier === undefined) return undefined
  return Object.hasOwn(aliases, specifier) ? aliases[specifier] : specifier
}

/** Generated metadata for an exact bundled `@opencode/ai/providers/*` specifier (plus legacy aliases). */
export function get(specifier: string | undefined): GeneratedProviderPackage | undefined {
  const key = resolveExact(specifier)
  if (key === undefined || !Object.hasOwn(GENERATED_PROVIDER_PACKAGES, key)) return undefined
  return GENERATED_PROVIDER_PACKAGES[key]
}

export function has(specifier: string | undefined): boolean {
  return get(specifier) !== undefined
}

/** Lazy module loader for a bundled `@opencode/ai/providers/*` specifier (accepts old `@opencode-ai/ai/` scope). */
export function load(specifier: string): (() => Promise<unknown>) | undefined {
  return get(AISDKNative.packageName(specifier))?.load
}

// Explicit keyless allowlist matching pre-refactor `model-resolver.ts` behavior exactly so enabling a provider
// without a key never newly suppresses auth on media or other subpaths (e.g. `google/images`, `google/speech`).
// Every entry is still gated by derived `auth` (`api-key` | `auth-token`), so Bedrock/Vertex can never be keyless.
const KEYLESS_ALLOWLIST: ReadonlySet<string> = new Set([
  "@opencode/ai/providers/anthropic",
  "@opencode/ai/providers/anthropic-compatible",
  "@opencode/ai/providers/baseten",
  "@opencode/ai/providers/cerebras",
  "@opencode/ai/providers/cloudflare-ai-gateway",
  "@opencode/ai/providers/cloudflare-workers-ai",
  "@opencode/ai/providers/deepinfra",
  "@opencode/ai/providers/deepseek",
  "@opencode/ai/providers/fireworks",
  "@opencode/ai/providers/google",
  "@opencode/ai/providers/google/interactions",
  "@opencode/ai/providers/groq",
  "@opencode/ai/providers/mistral",
  "@opencode/ai/providers/openai-compatible",
  "@opencode/ai/providers/openai-compatible/decisions",
  "@opencode/ai/providers/openai-compatible/transcriptions",
  "@opencode/ai/providers/openrouter",
  "@opencode/ai/providers/togetherai",
  "@opencode/ai/providers/vercel-ai-gateway",
  "@opencode/ai/providers/xai",
])

/**
 * Whether an enabled provider without credentials gets `apiKey: false` (keyless host).
 * Derived `auth` guarantees only API-key/auth-token packages qualify; `openai`/`azure` allow all subpaths,
 * while other providers stay scoped to `KEYLESS_ALLOWLIST` for exact parity with pre-refactor behavior.
 */
export function usesAPIKeyAuth(specifier: string | undefined): boolean {
  const name = AISDKNative.packageName(specifier)
  if (name === undefined) return false
  const spec = get(name)
  if (!spec || (spec.auth !== "api-key" && spec.auth !== "auth-token")) return false
  if (spec.provider === "openai" || spec.provider === "azure") return true
  return KEYLESS_ALLOWLIST.has(name)
}

/** Which credential setting key receives an OAuth token for a normalized `@opencode/ai` specifier. */
export function oauthTokenKey(specifier: string): "authToken" | "accessToken" | "apiKey" {
  // Preserve pre-refactor behavior for the legacy hyphenated path until a separate fix updates it.
  if (specifier === "@opencode/ai/providers/google-vertex-messages") return "apiKey"
  const auth = get(specifier)?.auth
  if (auth === "auth-token") return "authToken"
  if (auth === "access-token") return "accessToken"
  return "apiKey"
}

/**
 * Whether a bundled `@opencode/ai` package serves the given catalog model type (`chat`, `image`, `decision`, ...).
 * Reads `kind` declared by `@opencode/ai`'s `Model.kind` (`language` mapped to `chat`), never the package path spelling.
 */
export function serves(specifier: string | undefined, type: string): boolean {
  return get(AISDKNative.packageName(specifier))?.kind === type
}

// Packages whose URL must be built from provider settings instead of taking models.dev's template `base_url`.
// Passing a catalog `base_url` would override setting-derived endpoints (or Express Mode / deployment URLs).
const BUILDS_OWN_URL: ReadonlySet<string> = new Set([
  // Bedrock Converse builds `bedrock-runtime.<region>.amazonaws.com` from `region` (Mantle keeps per-model catalog URLs).
  "@opencode/ai/providers/amazon-bedrock",
  // Azure builds its resource/Foundry/deployment URLs from `resourceName`, `apiVersion`, and `useDeploymentBasedUrls`.
  "@opencode/ai/providers/azure/chat",
  "@opencode/ai/providers/azure/images",
  "@opencode/ai/providers/azure/messages",
  "@opencode/ai/providers/azure/responses",
  // Cloudflare AI Gateway and Workers AI build account/gateway URLs from `accountId` and `gatewayId`.
  "@opencode/ai/providers/cloudflare-ai-gateway",
  "@opencode/ai/providers/cloudflare-ai-gateway/decisions",
  "@opencode/ai/providers/cloudflare-workers-ai",
  "@opencode/ai/providers/cloudflare-workers-ai/decisions",
  "@opencode/ai/providers/cloudflare-workers-ai/images",
  // Google Vertex builds project/location, tuned-endpoint, and Express Mode URLs from `project`, `location`, and auth mode.
  "@opencode/ai/providers/google-vertex/gemini",
  "@opencode/ai/providers/google-vertex/images",
  "@opencode/ai/providers/google-vertex/interactions-images",
  "@opencode/ai/providers/google-vertex/messages",
  // AI SDK packages whose own SDK reads deployment/region URLs from provider config and env.
  ...AISDKNative.SAP_AI_CORE_PACKAGES.map(AISDKNative.aisdk),
  AISDKNative.aisdk("watsonx-ai-provider"),
])

/** Whether models.dev must drop its template `base_url` so the package builds its own URL from provider settings. */
export function buildsOwnURL(specifier: string): boolean {
  return BUILDS_OWN_URL.has(specifier)
}

/**
 * Whether models.dev should pass `{ provider: providerID }` into model settings so generic compatible
 * packages report the real host ID. Uses `@opencode/ai`'s declared `idFromSettings` (scoped to the two
 * root chat/messages entrypoints to preserve exact snapshot parity until subpath injection lands).
 */
export function injectsProviderID(specifier: string | undefined): boolean {
  const spec = get(specifier)
  return Boolean(spec?.idFromSettings && (spec.api === "chat-completions" || spec.api === "messages"))
}