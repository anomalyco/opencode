export * as ConfigProviderOptionsV1 from "./provider-options.js"

import { isRecord } from "@opencode/util/record"

type Options = Readonly<Record<string, unknown>>

// Switches v1 read and never sent: the AI SDK's `strictJsonSchema` call option, and `disabled`, which removed a variant.
const READ_KEYS = ["disabled", "strictJsonSchema"]

export interface ProviderResult {
  readonly settings: Record<string, unknown>
  readonly headers?: Record<string, string>
  readonly body?: Record<string, unknown>
}

// V1 passed provider options to the AI SDK provider's constructor, never the request. `includeUsage`, `name` and
// `supportsStructuredOutputs` configured `@ai-sdk/openai-compatible` there.
const CONSTRUCTOR_KEYS = ["includeUsage", "name", "supportsStructuredOutputs", ...READ_KEYS]

export function provider(options: Options): ProviderResult {
  const headers = options.headers
  const body = options.body
  const settings = Object.fromEntries(
    Object.entries(options).filter(([key]) => key !== "headers" && key !== "body" && !CONSTRUCTOR_KEYS.includes(key)),
  )
  const headerOverlay = isRecord(headers)
    ? Object.fromEntries(
        Object.entries(headers).filter((entry): entry is [string, string] => typeof entry[1] === "string"),
      )
    : undefined
  const bodyOverlay = isRecord(body) ? { ...body } : undefined
  return {
    settings,
    headers: headerOverlay,
    body: bodyOverlay,
  }
}

export function model(options: Options) {
  return Object.fromEntries(Object.entries(options).filter(([key]) => !READ_KEYS.includes(key)))
}

// Model options read before the request is built; v1's `@ai-sdk/openai-compatible` sent every other one verbatim
// in the request body.
const COMPATIBLE_KEYS = new Set([
  "apiKey",
  "baseURL",
  "headers",
  "body",
  "extraBody",
  "timeout",
  "chunkTimeout",
  "headerTimeout",
  "reasoningEffort",
  "textVerbosity",
  "user",
])

export function compatibleModel(options: Options) {
  const entries = Object.entries(options).filter(([key]) => !READ_KEYS.includes(key))
  const body = Object.fromEntries(entries.filter(([key]) => !COMPATIBLE_KEYS.has(key)))
  return {
    settings: Object.fromEntries(entries.filter(([key]) => COMPATIBLE_KEYS.has(key))),
    body: Object.keys(body).length ? body : undefined,
  }
}
