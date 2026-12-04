import type { RequestOptions } from "../schema/index.js"
import type { Options } from "../protocols/utils/open-responses-options.js"

export type OpenResponsesOptionsInput = Options & { readonly [key: string]: unknown }
export type OpenResponsesProviderOptionsInput = OpenResponsesOptionsInput

/** Responses hosts run stateless: nothing stored, reasoning carried forward encrypted. */
export const statelessResponses: RequestOptions = {
  providerOptions: { store: false, include: ["reasoning.encrypted_content"] },
}
