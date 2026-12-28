import { AnthropicMessages } from "../protocols/anthropic-messages.js"
import { Provider } from "../provider.js"
import { ToolDefinition, type OpenString } from "../schema/index.js"
import catalog from "./catalog/anthropic.json" with { type: "json" }

export type AnthropicOptionsInput = AnthropicMessages.OptionsInput
export type AnthropicNativeOptionsInput = AnthropicMessages.NativeOptionsInput
export type AnthropicThinkingInput = AnthropicMessages.ThinkingInput

export type AllowedCaller = OpenString<
  "direct" | "code_execution_20250825" | "code_execution_20260120" | "code_execution_20260521"
>

export interface WebSearchOptions {
  readonly type?: OpenString<"web_search_20250305" | "web_search_20260209" | "web_search_20260318">
  readonly maxUses?: number
  readonly allowedDomains?: ReadonlyArray<string>
  readonly blockedDomains?: ReadonlyArray<string>
  readonly userLocation?: {
    readonly city?: string
    readonly region?: string
    readonly country?: string
    readonly timezone?: string
  }
  readonly allowedCallers?: ReadonlyArray<AllowedCaller>
  readonly responseInclusion?: OpenString<"full" | "excluded">
}

export const webSearch = (options: WebSearchOptions = {}) =>
  ToolDefinition.make({
    name: "web_search",
    description: "Search the web with Anthropic's hosted search tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      anthropic: {
        type: options.type ?? "web_search_20260318",
        name: "web_search",
        ...(options.maxUses === undefined ? {} : { max_uses: options.maxUses }),
        ...(options.allowedDomains === undefined ? {} : { allowed_domains: options.allowedDomains }),
        ...(options.blockedDomains === undefined ? {} : { blocked_domains: options.blockedDomains }),
        ...(options.userLocation === undefined
          ? {}
          : { user_location: { type: "approximate", ...options.userLocation } }),
        ...(options.allowedCallers === undefined ? {} : { allowed_callers: options.allowedCallers }),
        ...(options.responseInclusion === undefined ? {} : { response_inclusion: options.responseInclusion }),
      },
    },
  })

export interface WebFetchOptions {
  readonly type?: OpenString<"web_fetch_20250910" | "web_fetch_20260209" | "web_fetch_20260309" | "web_fetch_20260318">
  readonly maxUses?: number
  readonly allowedDomains?: ReadonlyArray<string>
  readonly blockedDomains?: ReadonlyArray<string>
  readonly citations?: { readonly enabled?: boolean }
  readonly maxContentTokens?: number
  readonly useCache?: boolean
  readonly responseInclusion?: OpenString<"full" | "excluded">
  readonly allowedCallers?: ReadonlyArray<AllowedCaller>
}

export const webFetch = (options: WebFetchOptions = {}) =>
  ToolDefinition.make({
    name: "web_fetch",
    description: "Fetch web page content with Anthropic's hosted fetch tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      anthropic: {
        type: options.type ?? "web_fetch_20260318",
        name: "web_fetch",
        ...(options.maxUses === undefined ? {} : { max_uses: options.maxUses }),
        ...(options.allowedDomains === undefined ? {} : { allowed_domains: options.allowedDomains }),
        ...(options.blockedDomains === undefined ? {} : { blocked_domains: options.blockedDomains }),
        ...(options.citations === undefined ? {} : { citations: options.citations }),
        ...(options.maxContentTokens === undefined ? {} : { max_content_tokens: options.maxContentTokens }),
        ...(options.useCache === undefined ? {} : { use_cache: options.useCache }),
        ...(options.responseInclusion === undefined ? {} : { response_inclusion: options.responseInclusion }),
        ...(options.allowedCallers === undefined ? {} : { allowed_callers: options.allowedCallers }),
      },
    },
  })

export interface CodeExecutionOptions {
  readonly type?: OpenString<
    "code_execution_20250522" | "code_execution_20250825" | "code_execution_20260120" | "code_execution_20260521"
  >
  readonly allowedCallers?: ReadonlyArray<AllowedCaller>
}

export const codeExecution = (options: CodeExecutionOptions = {}) =>
  ToolDefinition.make({
    name: "code_execution",
    description: "Run code with Anthropic's hosted code execution tool.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    native: {
      anthropic: {
        type: options.type ?? "code_execution_20260521",
        name: "code_execution",
        ...(options.allowedCallers === undefined ? {} : { allowed_callers: options.allowedCallers }),
      },
    },
  })

/** Anthropic, authenticated by an `x-api-key` (`ANTHROPIC_API_KEY`) or a bearer `authToken`. */
export const anthropic = (
  settings: Provider.Settings<AnthropicMessages.NativeOptionsInput> & Provider.AuthTokenSettings = {},
) =>
  Provider.make({
    id: "anthropic",
    name: "Anthropic",
    baseURL: AnthropicMessages.DEFAULT_BASE_URL,
    auth: Provider.apiKey("ANTHROPIC_API_KEY", { header: "x-api-key", authToken: true }),
    catalog,
    apis: { language: AnthropicMessages.api.with<AnthropicMessages.NativeOptionsInput>({}) },
  })(settings)

export type Settings = Provider.SettingsOf<typeof anthropic>

export const model = Provider.entrypoint(anthropic)

export * as Anthropic from "./anthropic.js"
