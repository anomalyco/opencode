export * as ThinkingSignature from "./thinking-signature.js"

import { LanguageModel } from "@opencode/ai/effect"
import { makeGlobalNode } from "@opencode/util/effect/app-node"
import { Context, Layer } from "effect"
import type { SessionRunnerModel } from "./runner/model.js"

export interface Interface {
  /** Applies learned reasoning compatibility for a route unless the model's compatibility already decides. */
  readonly apply: (resolved: SessionRunnerModel.Resolved) => SessionRunnerModel.Resolved
  /** Records that this route rejected a thinking block sent back with an empty signature. */
  readonly reject: (resolved: SessionRunnerModel.Resolved) => void
  /** Records that this route rejected an assistant message sent back without a reasoning field. */
  readonly requireReasoning: (resolved: SessionRunnerModel.Resolved) => void
}

export class Service extends Context.Service<Service, Interface>()("@opencode/ThinkingSignature") {}

// Per route, not per Session or Location: every Session on the route shares what one of them learned.
const key = (resolved: SessionRunnerModel.Resolved) => {
  const baseURL = resolved.model.api.baseURL
  return `${resolved.ref.providerID}/${resolved.ref.id}/${typeof baseURL === "string" ? baseURL : ""}`
}

const layer = Layer.sync(Service, () => {
  const rejected = new Set<string>()
  const reasoningRequired = new Set<string>()
  return Service.of({
    apply: (resolved) => {
      const route = key(resolved)
      const requireSignature =
        resolved.model.compatibility?.requireSignature === undefined && rejected.has(route) ? true : undefined
      const requireReasoning =
        resolved.model.compatibility?.requireReasoning === undefined && reasoningRequired.has(route) ? true : undefined
      if (requireSignature === undefined && requireReasoning === undefined) return resolved
      return {
        ...resolved,
        model: LanguageModel.update(resolved.model, {
          compatibility: {
            ...resolved.model.compatibility,
            ...(requireSignature !== undefined ? { requireSignature } : {}),
            ...(requireReasoning !== undefined ? { requireReasoning } : {}),
          },
        }),
      }
    },
    reject: (resolved) => {
      rejected.add(key(resolved))
    },
    requireReasoning: (resolved) => {
      reasoningRequired.add(key(resolved))
    },
  })
})

export const node = makeGlobalNode({ service: Service, layer, deps: [] })
