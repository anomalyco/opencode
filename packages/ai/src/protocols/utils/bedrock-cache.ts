import type { CacheTTL, CacheHint, LLMRequest } from "../../schema/index.js"
import { MAX_BREAKPOINTS, newBreakpoints, take } from "./cache.js"

// Bedrock cache markers are positional: emit a `cachePoint` block immediately
// after the content the caller wants treated as a cacheable prefix. Bedrock
// accepts an optional `ttl` such as "5m" or "1h" on cachePoint.
export type CachePointBlock = { readonly cachePoint: { readonly type: "default"; readonly ttl?: CacheTTL } }

const LEGACY_CLAUDE = ["anthropic.claude-instant", "anthropic.claude-v1", "anthropic.claude-v2", "anthropic.claude-3-"]

// These legacy Claude releases support explicit caching, but only for five minutes.
const CLAUDE_5M = [
  "anthropic.claude-3-5-sonnet-20241022-v2:0",
  "anthropic.claude-3-5-haiku-20241022-v1:0",
  "anthropic.claude-3-7-sonnet-20250219-v1:0",
  "anthropic.claude-sonnet-4-20250514-v1:0",
  "anthropic.claude-opus-4-20250514-v1:0",
  "anthropic.claude-opus-4-1-20250805-v1:0",
]

// Callers share the four-breakpoint budget across system, messages, and tools.
export const BEDROCK_BREAKPOINT_CAP = MAX_BREAKPOINTS

// Substring matching also handles regional prefixes and model-bearing ARNs.
const isShort = (modelID: string) => CLAUDE_5M.some((id) => modelID.includes(id))

/**
 * Whether a model ID names a Claude release Bedrock caches. Assume modern Claude releases retain caching support;
 * older generations need an explicit exception. Other model families use implicit caching where available.
 */
export const supported = (modelID: string) =>
  modelID.includes("anthropic.claude-") && (isShort(modelID) || !LEGACY_CLAUDE.some((id) => modelID.includes(id)))

export const breakpoints = (model: LLMRequest["model"]) => {
  const cache = model.capabilities?.cache
  const declared = cache === false || typeof cache?.explicit !== "object" ? undefined : cache.explicit.targets
  return {
    ...newBreakpoints(BEDROCK_BREAKPOINT_CAP),
    // Declared markers on tools, Anthropic's layout, opt opaque IDs such as application inference profile ARNs in.
    supported: declared?.includes("tools") === true || supported(model.id),
    ttl1h: !isShort(model.id),
  }
}
export type Breakpoints = ReturnType<typeof breakpoints>

export const block = (breakpoints: Breakpoints, cache: CacheHint | undefined): CachePointBlock | undefined => {
  if (!breakpoints.supported || cache === undefined) return undefined
  if (!take(breakpoints)) return undefined
  // Older Claude releases cache for five minutes only, so a one-hour request falls back to the default.
  const ttl = cache.ttl === "1h" && !breakpoints.ttl1h ? undefined : cache.ttl
  return { cachePoint: { type: "default", ...(ttl === undefined ? {} : { ttl }) } }
}

export * as BedrockCache from "./bedrock-cache.js"
