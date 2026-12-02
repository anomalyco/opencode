// What a model knows about where and how it is served: its diagnostic id, provider metadata namespace, endpoint
// and auth, plus the route's tool, effort and schema handling. Read these through here instead of `model.route`, so
// the model's shape can change without touching every caller.
import type { Auth } from "./route/auth.js"
import type { CompactionOperations } from "./route/client.js"
import type { LLMRequest } from "./schema/messages.js"
import { LanguageModel, type ProviderOptions } from "./schema/options.js"

/** Identifies the route in errors and diagnostics, such as `openai-responses`. Works for language and media models. */
export const diagnosticID = (model: { readonly route: { readonly id: string } }) => model.route.id

/**
 * The `providerMetadata` namespace the model reads and writes. Defaults to the provider ID unless a protocol names
 * its own fallback.
 */
export const metadataKey = (model: LanguageModel, fallback: string = model.provider) =>
  model.route.providerMetadataKey ?? fallback

export const endpoint = (model: LanguageModel) => model.route.endpoint

export const baseURL = (model: LanguageModel) => model.route.endpoint.baseURL

export const withBaseURL = <Options extends ProviderOptions, Compact extends CompactionOperations | undefined>(
  model: LanguageModel<Options, Compact>,
  baseURL: string,
) => LanguageModel.update(model, { route: model.route.with({ endpoint: { baseURL } }) })

export const withAuth = <Options extends ProviderOptions, Compact extends CompactionOperations | undefined>(
  model: LanguageModel<Options, Compact>,
  auth: Auth.Definition,
) => LanguageModel.update(model, { route: model.route.with({ auth }) })

/** What the protocol can send in place of a `Message.tools(...)` marker. */
export const toolUpdates = (model: LanguageModel) => model.route.toolUpdates

/** Whether the protocol keeps reasoning effort frozen and sends `Message.effort(...)` markers instead. */
export const supportsEffortUpdates = (request: LLMRequest) =>
  request.model.route.supportsEffortUpdates?.(request) ?? false

/** The protocol's default tool schema rules, below the model's own `compatibility.sanitizer`. */
export const sanitizer = (model: LanguageModel) => model.route.sanitizer

export * as ModelHost from "./model-host.js"
